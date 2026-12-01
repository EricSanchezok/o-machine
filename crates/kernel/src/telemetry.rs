// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-blocking resource accounting (`Usage`) and operational diagnostics (`Telemetry`).

use proto::Value;
use serde::{Deserialize, Serialize};

/// Fine-grained token, cost, and latency accounting for a single `Oracle` inference attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Concrete model identifier that served the inference attempt.
    pub model: String,
    /// Concrete vendor/provider identifier (e.g. `"anthropic"`, `"google"`, `"openai"`).
    pub vendor: String,
    /// Uncached prompt/input tokens billed.
    pub input_tokens: u64,
    /// Prompt tokens served from provider KV cache.
    pub cached_read_tokens: u64,
    /// Prompt tokens written into provider KV cache.
    pub cached_write_tokens: u64,
    /// Visible completion/output tokens generated.
    pub output_tokens: u64,
    /// Internal reasoning tokens billed.
    pub reasoning_tokens: u64,
    /// Computed or provider-reported cost in USD, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// End-to-end inference attempt wall-clock duration in milliseconds.
    pub latency_ms: u64,
}

/// Discriminated telemetry record written synchronously to the non-blocking sink.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TelemetryEntry {
    /// Structured model billing and token consumption record.
    Usage { caller: String, usage: Usage },
    /// Operational diagnostic event (failovers, disconnects, budget trips, latency spikes).
    Trace { kind: String, payload: Value },
}

/// Non-blocking observability sink (enqueues in memory on the hot path; flushes asynchronously).
pub trait Telemetry: Send + Sync {
    /// Enqueues a telemetry record without blocking the caller on disk or network I/O.
    fn record(&self, entry: TelemetryEntry);
}

/// Zero-overhead telemetry sink that discards all entries.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopTelemetry;

impl Telemetry for NoopTelemetry {
    #[inline]
    fn record(&self, _entry: TelemetryEntry) {}
}
