// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable token accounting, billing, time-series metrics, and diagnostic trace contracts.

use serde::{Deserialize, Serialize};

use crate::Value;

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
    /// Currently connected non-exclusive Signal Bus sessions (`WS /v1/signal`).
    #[serde(default)]
    pub active_signal_sessions: u64,
    /// Cumulative custom signals successfully emitted via `"signal.emit"` since boot.
    #[serde(default)]
    pub custom_signals_emitted_total: u64,
    /// Cumulative `"signal.emit"` calls rejected by `signal_max_emits_per_minute` since boot.
    #[serde(default)]
    pub signal_rate_limited_total: u64,
    /// Cumulative `"signal.emit"` calls rejected by `signal_max_hops` since boot.
    #[serde(default)]
    pub signal_hop_rejected_total: u64,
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
    /// Cumulative boundary hook invocations attempted since boot.
    #[serde(default)]
    pub hook_calls_total: u64,
    /// Cumulative non-cancelled boundary hook failures (errors and timeouts) since boot.
    #[serde(default)]
    pub hook_errors_total: u64,
}

/// Timestamped metrics point returned when querying multi-day status curves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsPoint {
    /// Sample timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Sampled system gauges and counters.
    pub snapshot: MetricsSnapshot,
}

/// Persisted per-call billing and token consumption record returned by usage queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    /// Inference completion timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Attribution tag of the caller (e.g. `"foreground"`, `"bot:bot_1"`, `"ext:memory"`).
    pub caller: String,
    /// Fine-grained token, cost, and latency metrics for this single inference attempt.
    pub usage: Usage,
}

/// Persisted diagnostic trace event returned by trace queries.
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
        /// Attribution tag of the caller.
        caller: String,
        /// Per-attempt usage metrics.
        usage: Usage,
        /// Creation timestamp in Unix epoch milliseconds.
        created_at: i64,
    },
    /// Periodic point-in-time `RuntimeMetrics` sample for historical status curves.
    Metrics {
        /// Sampled metrics snapshot.
        snapshot: MetricsSnapshot,
        /// Creation timestamp in Unix epoch milliseconds.
        created_at: i64,
    },
    /// Discrete operational diagnostic event (failovers, disconnects, compactions, guardrail trips).
    Trace {
        /// Dot-namespaced diagnostic event kind.
        kind: String,
        /// Structured JSON payload.
        payload: Value,
        /// Creation timestamp in Unix epoch milliseconds.
        created_at: i64,
    },
}
