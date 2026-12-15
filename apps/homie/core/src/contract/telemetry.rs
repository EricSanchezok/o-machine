// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 9 (`telemetry`) pure serializable contracts for live OMS metrics, token/cost usage
//! charts, and recent inference call tables.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Supported time windows for querying OMS billing and metrics curves.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryWindow {
    /// Last 24 hours.
    #[default]
    Day,
    /// Last 7 days.
    Week,
    /// Last 30 days.
    Month,
}

impl TelemetryWindow {
    /// Duration of this window in milliseconds.
    #[inline]
    #[must_use]
    pub const fn duration_ms(self) -> i64 {
        match self {
            Self::Day => 24 * 60 * 60 * 1_000,
            Self::Week => 7 * 24 * 60 * 60 * 1_000,
            Self::Month => 30 * 24 * 60 * 60 * 1_000,
        }
    }
}

/// Request payload for [`super::CMD_TELEMETRY_OVERVIEW`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOverviewInput {
    /// Selected reporting window (`day`, `week`, or `month`).
    pub window: TelemetryWindow,
}

/// Point-in-time live kernel gauges from Control Plane `"status"`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryStatusGauges {
    /// Latest ground-truth foreground context tokens.
    #[ts(type = "number")]
    pub foreground_context_tokens: u64,
    /// Configured `max_context_tokens` of the active foreground model (`0` before first turn).
    #[ts(type = "number")]
    pub foreground_context_limit: u64,
    /// Whether the Foreground single-core turn is currently busy.
    pub foreground_busy: bool,
    /// Currently running specialist Bots.
    #[ts(type = "number")]
    pub active_bots: u64,
    /// Currently connected extension sessions.
    #[ts(type = "number")]
    pub active_extension_sessions: u64,
    /// Cumulative inference calls since server boot.
    #[ts(type = "number")]
    pub infer_calls_total: u64,
    /// Cumulative inference errors since server boot.
    #[ts(type = "number")]
    pub infer_errors_total: u64,
    /// Cumulative capability calls since server boot.
    #[ts(type = "number")]
    pub capability_calls_total: u64,
    /// Server host platform target (e.g. `"linux-x86_64"`), if reported.
    pub platform: Option<String>,
}

/// Aggregated token & USD cost totals across the queried [`TelemetryWindow`].
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryUsageTotals {
    /// Total inference calls in the window.
    #[ts(type = "number")]
    pub calls: u64,
    /// Uncached input tokens.
    #[ts(type = "number")]
    pub input_tokens: u64,
    /// Prompt tokens served from KV cache.
    #[ts(type = "number")]
    pub cached_read_tokens: u64,
    /// Prompt tokens written into KV cache.
    #[ts(type = "number")]
    pub cached_write_tokens: u64,
    /// Visible output completion tokens.
    #[ts(type = "number")]
    pub output_tokens: u64,
    /// Internal reasoning tokens.
    #[ts(type = "number")]
    pub reasoning_tokens: u64,
    /// Total finite USD cost.
    pub cost_usd: f64,
}

/// Single recent inference call record rendered in the Overview table and time-bucketed charts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryUsageItem {
    /// Creation timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub created_at: i64,
    /// Caller attribution tag (`"foreground"`, `"bot:..."`, `"ext:..."`).
    pub caller: String,
    /// Upstream provider/vendor identifier.
    pub vendor: String,
    /// Concrete upstream model identifier.
    pub model: String,
    /// Uncached prompt tokens.
    #[ts(type = "number")]
    pub input_tokens: u64,
    /// KV-cache read tokens.
    #[ts(type = "number")]
    pub cached_read_tokens: u64,
    /// Visible completion tokens.
    #[ts(type = "number")]
    pub output_tokens: u64,
    /// Internal reasoning tokens.
    #[ts(type = "number")]
    pub reasoning_tokens: u64,
    /// Estimated USD cost, when known.
    pub cost_usd: Option<f64>,
    /// Time to first streamed delta in milliseconds, when reported.
    #[ts(type = "number | null")]
    pub ttft_ms: Option<u64>,
    /// End-to-end inference duration in milliseconds.
    #[ts(type = "number")]
    pub latency_ms: u64,
}

/// One sampled metrics point along the multi-day runtime curve (`metrics.series`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySeriesPoint {
    /// Sample timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub created_at: i64,
    /// Active specialist Bots at sample time.
    #[ts(type = "number")]
    pub active_bots: u64,
    /// Active extension sessions at sample time.
    #[ts(type = "number")]
    pub active_extensions: u64,
    /// Foreground context footprint at sample time.
    #[ts(type = "number")]
    pub context_tokens: u64,
    /// Cumulative inference calls at sample time.
    #[ts(type = "number")]
    pub infer_calls_total: u64,
}

/// Combined live OMS telemetry snapshot powering Panel's Overview dashboard.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOverview {
    /// Reporting window queried.
    pub window: TelemetryWindow,
    /// Live server gauges from `"status"`.
    pub status: TelemetryStatusGauges,
    /// Aggregated token & billing totals for `window`.
    pub summary: TelemetryUsageTotals,
    /// Recent per-call inference records (newest first, bounded).
    pub recent_usage: Vec<TelemetryUsageItem>,
    /// Sampled time-series metrics points for `window`.
    pub series: Vec<TelemetrySeriesPoint>,
}

/// Bounded diagnostic error report forwarded from a `WebView` surface into Homie's rolling log file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ClientErrorReportInput {
    /// Originating `WebView` window label (`panel` | `pet` | `pet-tray` | `pet-bubble`).
    pub surface: String,
    /// Error category (`error_boundary` | `window_error` | `unhandled_rejection`).
    pub kind: String,
    /// Concise error message (truncated safely by the desktop host).
    pub message: String,
    /// Optional top stack frame or component context (truncated safely by the desktop host).
    pub detail: Option<String>,
}
