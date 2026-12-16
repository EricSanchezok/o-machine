// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dual-tier observability: 1ns lock-free in-memory `RuntimeMetrics` registers and
//! asynchronous time-series, diagnostic trace, and billing `Telemetry` persistence.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;
pub use proto::telemetry::{
    MetricsPoint, MetricsSnapshot, TelemetryEntry, TraceRecord, Usage, UsageRecord, UsageSummary,
};

use crate::error::Result;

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
    active_signal_sessions: AtomicU64,
    custom_signals_emitted_total: AtomicU64,
    signal_rate_limited_total: AtomicU64,
    signal_hop_rejected_total: AtomicU64,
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
    hook_calls_total: AtomicU64,
    hook_errors_total: AtomicU64,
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
            active_signal_sessions: self.active_signal_sessions.load(Ordering::Relaxed),
            custom_signals_emitted_total: self.custom_signals_emitted_total.load(Ordering::Relaxed),
            signal_rate_limited_total: self.signal_rate_limited_total.load(Ordering::Relaxed),
            signal_hop_rejected_total: self.signal_hop_rejected_total.load(Ordering::Relaxed),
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
            hook_calls_total: self.hook_calls_total.load(Ordering::Relaxed),
            hook_errors_total: self.hook_errors_total.load(Ordering::Relaxed),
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
    pub(crate) fn inc_active_signal_sessions(&self) {
        self.active_signal_sessions.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn dec_active_signal_sessions(&self) {
        let mut cur = self.active_signal_sessions.load(Ordering::Relaxed);
        while cur > 0 {
            match self.active_signal_sessions.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    #[inline]
    pub(crate) fn inc_custom_signals_emitted(&self) {
        self.custom_signals_emitted_total
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_signal_rate_limited(&self) {
        self.signal_rate_limited_total
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn inc_signal_hop_rejected(&self) {
        self.signal_hop_rejected_total
            .fetch_add(1, Ordering::Relaxed);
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

    #[inline]
    pub(crate) fn record_hook_outcome(&self, is_error: bool) {
        self.hook_calls_total.fetch_add(1, Ordering::Relaxed);
        if is_error {
            self.hook_errors_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[inline]
fn usize_to_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Row counts deleted across the three telemetry streams by [`Telemetry::prune_before`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryPruneReport {
    /// Number of `metrics` samples permanently pruned.
    pub metrics_removed: u64,
    /// Number of `usage` records permanently pruned.
    pub usage_removed: u64,
    /// Number of `traces` records permanently pruned.
    pub traces_removed: u64,
}

impl TelemetryPruneReport {
    /// Total records removed across all three telemetry streams.
    #[inline]
    #[must_use]
    pub const fn total_removed(&self) -> u64 {
        self.metrics_removed
            .saturating_add(self.usage_removed)
            .saturating_add(self.traces_removed)
    }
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

    /// Permanently prunes telemetry records strictly older than `cutoff_ms` (`created_at < cutoff_ms`).
    async fn prune_before(&self, cutoff_ms: i64) -> Result<TelemetryPruneReport>;

    /// Flushes any buffered in-memory telemetry records to durable storage before graceful shutdown.
    async fn flush(&self) -> Result<()>;
}
