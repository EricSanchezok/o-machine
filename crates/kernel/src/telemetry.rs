// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dual-tier observability: 1ns lock-free in-memory `RuntimeMetrics` registers and
//! asynchronous time-series, diagnostic trace, and billing `Telemetry` persistence.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;
use proto::Value;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Fine-grained token, cost, and latency accounting for a single `Oracle` inference attempt.
///
/// # Disjoint Token Partition Invariant (No Double-Counting)
/// Every `Oracle` adapter MUST normalize into strictly disjoint buckets:
/// - Prompt partition: `input_tokens` (uncached only) + `cached_read_tokens` + `cached_write_tokens`
/// - Output partition: `output_tokens` (visible completion/tool tokens only) + `reasoning_tokens`
// Source: OpenTelemetry Semantic Conventions for GenAI — https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-metrics/
// Derived: separating `ttft_ms` (prefill/queue latency) from `latency_ms` (end-to-end operation duration)
// and partitioning cached/reasoning token buckets without double-counting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Concrete model identifier that served the inference attempt.
    pub model: String,
    /// Concrete vendor/provider identifier (e.g. `"anthropic"`, `"google"`, `"openai"`).
    pub vendor: String,
    /// Strictly uncached prompt/input tokens billed (excluding `cached_read_tokens` and `cached_write_tokens`).
    pub input_tokens: u64,
    /// Prompt tokens served from provider KV cache.
    pub cached_read_tokens: u64,
    /// Prompt tokens newly written into provider KV cache.
    pub cached_write_tokens: u64,
    /// Strictly visible completion + tool-call tokens generated (excluding `reasoning_tokens`).
    pub output_tokens: u64,
    /// Internal thinking/reasoning tokens billed at output rates.
    pub reasoning_tokens: u64,
    /// Computed or provider-reported cost in USD, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Time to first streamed delta (`TTFT`) in milliseconds, if streaming produced a delta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    /// End-to-end inference attempt duration in milliseconds (measured via monotonic `Instant`).
    pub latency_ms: u64,
}

impl Usage {
    /// Total prompt tokens processed (`input_tokens + cached_read_tokens + cached_write_tokens`).
    #[inline]
    pub fn total_input_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cached_read_tokens)
            .saturating_add(self.cached_write_tokens)
    }

    /// Total completion tokens billed (`output_tokens + reasoning_tokens`).
    #[inline]
    pub fn total_output_tokens(&self) -> u64 {
        self.output_tokens.saturating_add(self.reasoning_tokens)
    }

    /// Total ground-truth context footprint (`total_input_tokens() + total_output_tokens()`).
    #[inline]
    pub fn total_context_tokens(&self) -> u64 {
        self.total_input_tokens()
            .saturating_add(self.total_output_tokens())
    }

    /// Returns a finite, non-negative USD cost suitable for aggregation (`NaN` / negative / `Inf` -> `0.0`).
    #[inline]
    pub fn sanitized_cost_usd(&self) -> f64 {
        self.cost_usd
            .filter(|c| c.is_finite() && *c >= 0.0)
            .unwrap_or(0.0)
    }
}

/// Serializable point-in-time snapshot of all kernel subsystem gauges and monotonic counters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MetricsSnapshot {
    /// Latest ground-truth foreground context tokens reported by `Oracle` `Usage`.
    pub foreground_context_tokens: u64,
    /// Configured `max_context_tokens` of the active foreground model (`0` before first turn).
    pub foreground_context_limit: u64,
    /// `true` while the Foreground single-core turn is actively executing.
    pub foreground_busy: bool,
    /// Current number of messages waiting across all priority tiers in Foreground's `PriorityInbox`.
    pub foreground_inbox_depth: u64,
    /// Cumulative steps preempted via `Priority::Urgent` or `AbortTurn` across the kernel.
    pub preempted_steps_total: u64,
    /// Currently running specialist Bots in `BotPool`.
    pub active_bots: u64,
    /// Currently held `Resource` mutual-exclusion leases in `CapabilityRegistry`.
    pub active_leases: u64,
    /// Cumulative Bot runs completed cleanly (`Running -> Idle`) since boot.
    pub completed_bot_runs_total: u64,
    /// Cumulative Bot runs terminated with `Failed` since boot.
    pub failed_bot_runs_total: u64,
    /// Cumulative Bot runs aborted/stopped (`Cancelled` / `Closed` while running) since boot.
    pub cancelled_bot_runs_total: u64,
    /// Currently connected Data Plane client sessions.
    pub active_data_sessions: u64,
    /// Currently connected Extension Plane sessions (local extensions and remote device nodes).
    pub active_extension_sessions: u64,
    /// Cumulative transient `DataServerFrame::Stream` frames dropped due to slow client buffers.
    pub dropped_stream_frames_total: u64,
    /// Cumulative `Oracle` inference calls completed since boot.
    pub infer_calls_total: u64,
    /// Cumulative `Oracle` inference provider errors since boot.
    pub infer_errors_total: u64,
    /// Cumulative uncached input tokens billed since boot.
    pub input_tokens_total: u64,
    /// Cumulative KV-cache read tokens served since boot.
    pub cached_read_tokens_total: u64,
    /// Cumulative KV-cache write tokens billed since boot.
    pub cached_write_tokens_total: u64,
    /// Cumulative visible completion output tokens generated since boot.
    pub output_tokens_total: u64,
    /// Cumulative internal reasoning tokens billed since boot.
    pub reasoning_tokens_total: u64,
    /// Cumulative capability invocations attempted since boot.
    pub capability_calls_total: u64,
    /// Cumulative non-cancelled capability invocation failures since boot.
    pub capability_errors_total: u64,
}

/// Lock-free in-memory atomic register bank updated in `O(1)` on hot paths.
#[derive(Debug, Default)]
pub struct RuntimeMetrics {
    foreground_context_tokens: AtomicU64,
    foreground_context_limit: AtomicU64,
    foreground_busy: AtomicBool,
    foreground_inbox_depth: AtomicU64,
    preempted_steps_total: AtomicU64,
    active_bots: AtomicU64,
    active_leases: AtomicU64,
    completed_bot_runs_total: AtomicU64,
    failed_bot_runs_total: AtomicU64,
    cancelled_bot_runs_total: AtomicU64,
    active_data_sessions: AtomicU64,
    active_extension_sessions: AtomicU64,
    dropped_stream_frames_total: AtomicU64,
    infer_calls_total: AtomicU64,
    infer_errors_total: AtomicU64,
    input_tokens_total: AtomicU64,
    cached_read_tokens_total: AtomicU64,
    cached_write_tokens_total: AtomicU64,
    output_tokens_total: AtomicU64,
    reasoning_tokens_total: AtomicU64,
    capability_calls_total: AtomicU64,
    capability_errors_total: AtomicU64,
}

impl RuntimeMetrics {
    /// Creates a zero-initialized [`RuntimeMetrics`] register bank.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads an instantaneous [`MetricsSnapshot`] using lock-free atomic loads.
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            foreground_context_tokens: self.foreground_context_tokens.load(Ordering::Relaxed),
            foreground_context_limit: self.foreground_context_limit.load(Ordering::Relaxed),
            foreground_busy: self.foreground_busy.load(Ordering::Relaxed),
            foreground_inbox_depth: self.foreground_inbox_depth.load(Ordering::Relaxed),
            preempted_steps_total: self.preempted_steps_total.load(Ordering::Relaxed),
            active_bots: self.active_bots.load(Ordering::Relaxed),
            active_leases: self.active_leases.load(Ordering::Relaxed),
            completed_bot_runs_total: self.completed_bot_runs_total.load(Ordering::Relaxed),
            failed_bot_runs_total: self.failed_bot_runs_total.load(Ordering::Relaxed),
            cancelled_bot_runs_total: self.cancelled_bot_runs_total.load(Ordering::Relaxed),
            active_data_sessions: self.active_data_sessions.load(Ordering::Relaxed),
            active_extension_sessions: self.active_extension_sessions.load(Ordering::Relaxed),
            dropped_stream_frames_total: self.dropped_stream_frames_total.load(Ordering::Relaxed),
            infer_calls_total: self.infer_calls_total.load(Ordering::Relaxed),
            infer_errors_total: self.infer_errors_total.load(Ordering::Relaxed),
            input_tokens_total: self.input_tokens_total.load(Ordering::Relaxed),
            cached_read_tokens_total: self.cached_read_tokens_total.load(Ordering::Relaxed),
            cached_write_tokens_total: self.cached_write_tokens_total.load(Ordering::Relaxed),
            output_tokens_total: self.output_tokens_total.load(Ordering::Relaxed),
            reasoning_tokens_total: self.reasoning_tokens_total.load(Ordering::Relaxed),
            capability_calls_total: self.capability_calls_total.load(Ordering::Relaxed),
            capability_errors_total: self.capability_errors_total.load(Ordering::Relaxed),
        }
    }

    #[inline]
    pub(crate) fn set_foreground_context(&self, used_tokens: u64, limit_tokens: u64) {
        self.foreground_context_tokens
            .store(used_tokens, Ordering::Relaxed);
        self.foreground_context_limit
            .store(limit_tokens, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn set_foreground_busy(&self, busy: bool) {
        self.foreground_busy.store(busy, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn set_foreground_inbox_depth(&self, count: usize) {
        self.foreground_inbox_depth
            .store(usize_to_u64(count), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_preempted_steps(&self) {
        self.preempted_steps_total.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn set_active_bots(&self, count: usize) {
        self.active_bots
            .store(usize_to_u64(count), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn set_active_leases(&self, count: usize) {
        self.active_leases
            .store(usize_to_u64(count), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_completed_bot_runs(&self) {
        self.completed_bot_runs_total
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_failed_bot_runs(&self) {
        self.failed_bot_runs_total.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_cancelled_bot_runs(&self) {
        self.cancelled_bot_runs_total
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn set_active_data_sessions(&self, count: usize) {
        self.active_data_sessions
            .store(usize_to_u64(count), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn set_active_extension_sessions(&self, count: usize) {
        self.active_extension_sessions
            .store(usize_to_u64(count), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_dropped_stream_frames(&self) {
        self.dropped_stream_frames_total
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_infer_usage(&self, usage: &Usage) {
        self.infer_calls_total.fetch_add(1, Ordering::Relaxed);
        self.input_tokens_total
            .fetch_add(usage.input_tokens, Ordering::Relaxed);
        self.cached_read_tokens_total
            .fetch_add(usage.cached_read_tokens, Ordering::Relaxed);
        self.cached_write_tokens_total
            .fetch_add(usage.cached_write_tokens, Ordering::Relaxed);
        self.output_tokens_total
            .fetch_add(usage.output_tokens, Ordering::Relaxed);
        self.reasoning_tokens_total
            .fetch_add(usage.reasoning_tokens, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_infer_errors(&self) {
        self.infer_errors_total.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_capability_outcome(&self, is_error: bool) {
        self.capability_calls_total.fetch_add(1, Ordering::Relaxed);
        if is_error {
            self.capability_errors_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[inline]
fn usize_to_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Timestamped metrics point returned when querying multi-day status curves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsPoint {
    /// Sample timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Sampled system gauges and counters.
    pub snapshot: MetricsSnapshot,
}

/// Persisted per-call billing and token consumption record returned by [`Telemetry::query_usage`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    /// Inference completion timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Attribution tag of the caller (e.g. `"foreground"`, `"bot:bot_1"`, `"kernel:foreground_compactor"`).
    pub caller: String,
    /// Fine-grained token, cost, and latency metrics for this single inference attempt.
    pub usage: Usage,
}

/// Persisted diagnostic trace event returned by [`Telemetry::query_traces`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceRecord {
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Dot-namespaced diagnostic event kind (e.g. `"oracle.infer_error"`, `"capability.timeout"`).
    pub kind: String,
    /// Structured diagnostic JSON payload.
    pub payload: Value,
}

/// Aggregated billing and token consumption summary over a time window or `Bot` lifetime.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    /// Total inference calls matching the summary scope.
    pub calls: u64,
    /// Sum of uncached input tokens.
    pub input_tokens: u64,
    /// Sum of KV-cache read tokens.
    pub cached_read_tokens: u64,
    /// Sum of KV-cache write tokens.
    pub cached_write_tokens: u64,
    /// Sum of visible output completion tokens.
    pub output_tokens: u64,
    /// Sum of internal reasoning tokens.
    pub reasoning_tokens: u64,
    /// Sum of sanitized finite USD costs.
    pub cost_usd: f64,
}

impl UsageSummary {
    /// Accumulates a single [`Usage`] entry using saturating integer addition and `NaN`-safe cost addition.
    #[inline]
    pub fn accumulate(&mut self, usage: &Usage) {
        self.calls = self.calls.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.cached_read_tokens = self
            .cached_read_tokens
            .saturating_add(usage.cached_read_tokens);
        self.cached_write_tokens = self
            .cached_write_tokens
            .saturating_add(usage.cached_write_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(usage.reasoning_tokens);
        self.cost_usd += usage.sanitized_cost_usd();
    }
}

/// Discriminated telemetry record carrying its exact creation timestamp in Unix epoch milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TelemetryEntry {
    /// Structured model billing and token consumption record.
    Usage {
        caller: String,
        usage: Usage,
        created_at: i64,
    },
    /// Periodic point-in-time `RuntimeMetrics` sample for historical status curves.
    Metrics {
        snapshot: MetricsSnapshot,
        created_at: i64,
    },
    /// Discrete operational diagnostic event (failovers, disconnects, compactions, guardrail trips).
    Trace {
        kind: String,
        payload: Value,
        created_at: i64,
    },
}

/// Non-blocking hot-path observability sink paired with cold-path historical series & trace queries.
#[async_trait]
pub trait Telemetry: Send + Sync {
    /// Enqueues a telemetry record synchronously in memory without blocking the caller on I/O.
    fn record(&self, entry: TelemetryEntry);

    /// Queries up to `limit` sampled [`MetricsPoint`]s within `[start_ms, end_ms]` in ascending time order.
    async fn query_metrics(
        &self,
        start_ms: i64,
        end_ms: i64,
        limit: usize,
    ) -> Result<Vec<MetricsPoint>>;

    /// Queries up to `limit` per-call [`UsageRecord`]s within `[start_ms, end_ms]`
    /// (optionally filtered by `caller_prefix`) in ascending time order.
    async fn query_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<UsageRecord>>;

    /// Aggregates [`Usage`] totals within `[start_ms, end_ms]` (optionally filtered by `caller_prefix`).
    async fn summarize_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
    ) -> Result<UsageSummary>;

    /// Queries up to `limit` diagnostic [`TraceRecord`]s within `[start_ms, end_ms]`
    /// (optionally filtered by `kind_prefix`) in ascending time order.
    async fn query_traces(
        &self,
        start_ms: i64,
        end_ms: i64,
        kind_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TraceRecord>>;

    /// Flushes any buffered in-memory telemetry records to durable storage before graceful shutdown.
    async fn flush(&self) -> Result<()>;
}
