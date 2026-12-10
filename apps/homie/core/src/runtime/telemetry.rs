// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 9 (`telemetry`) runtime operations querying live OMS status gauges, usage billing
//! summaries, recent inference records, and multi-day metrics curves.

use std::time::{SystemTime, UNIX_EPOCH};

use proto::telemetry::{MetricsPoint, UsageRecord, UsageSummary};

use crate::contract::{
    TelemetryOverview, TelemetryOverviewInput, TelemetrySeriesPoint, TelemetryStatusGauges,
    TelemetryUsageItem, TelemetryUsageTotals,
};
use crate::error::Result;
use crate::runtime::HomieRuntime;

const RECENT_USAGE_LIMIT: usize = 60;
const METRICS_SERIES_LIMIT: usize = 120;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn map_usage_summary(summary: &UsageSummary) -> TelemetryUsageTotals {
    TelemetryUsageTotals {
        calls: summary.calls,
        input_tokens: summary.input_tokens,
        cached_read_tokens: summary.cached_read_tokens,
        cached_write_tokens: summary.cached_write_tokens,
        output_tokens: summary.output_tokens,
        reasoning_tokens: summary.reasoning_tokens,
        cost_usd: if summary.cost_usd.is_finite() && summary.cost_usd >= 0.0 {
            summary.cost_usd
        } else {
            0.0
        },
    }
}

fn map_usage_item(record: UsageRecord) -> TelemetryUsageItem {
    let cost_usd = record.usage.cost_usd.filter(|c| c.is_finite() && *c >= 0.0);
    TelemetryUsageItem {
        created_at: record.created_at,
        caller: record.caller,
        vendor: record.usage.vendor,
        model: record.usage.model,
        input_tokens: record.usage.input_tokens,
        cached_read_tokens: record.usage.cached_read_tokens,
        output_tokens: record.usage.output_tokens,
        reasoning_tokens: record.usage.reasoning_tokens,
        cost_usd,
        ttft_ms: record.usage.ttft_ms,
        latency_ms: record.usage.latency_ms,
    }
}

fn map_series_point(point: &MetricsPoint) -> TelemetrySeriesPoint {
    TelemetrySeriesPoint {
        created_at: point.created_at,
        active_bots: point.snapshot.active_bots,
        active_extensions: point.snapshot.active_extension_sessions,
        context_tokens: point.snapshot.foreground_context_tokens,
        infer_calls_total: point.snapshot.infer_calls_total,
    }
}

impl HomieRuntime {
    /// Fetches a combined live OMS telemetry overview (`status`, `usage.summary`, `usage.list`,
    /// `metrics.series`) concurrently over the active paired machine session.
    pub async fn telemetry_overview(
        &self,
        input: TelemetryOverviewInput,
    ) -> Result<TelemetryOverview> {
        let session = self.active_session()?;
        let now_ms = now_epoch_ms();
        let start_ms = Some(now_ms.saturating_sub(input.window.duration_ms()));
        let end_ms = Some(now_ms);

        let telemetry = session.client.telemetry();
        let (status_res, summary_res, usage_res, series_res) = tokio::join!(
            session.client.status(),
            telemetry.usage_summary(start_ms, end_ms, None),
            telemetry.usage_list(start_ms, end_ms, None, Some(RECENT_USAGE_LIMIT)),
            telemetry.metrics_series(start_ms, end_ms, Some(METRICS_SERIES_LIMIT)),
        );

        let status_snap = status_res?;
        let summary = summary_res
            .map(|s| map_usage_summary(&s))
            .unwrap_or_default();
        let mut recent_usage: Vec<TelemetryUsageItem> = usage_res
            .unwrap_or_default()
            .into_iter()
            .map(map_usage_item)
            .collect();
        recent_usage.sort_by_key(|item| std::cmp::Reverse(item.created_at));

        let mut series: Vec<TelemetrySeriesPoint> = series_res
            .unwrap_or_default()
            .iter()
            .map(map_series_point)
            .collect();
        series.sort_by_key(|point| point.created_at);

        let m = status_snap.metrics;
        Ok(TelemetryOverview {
            window: input.window,
            status: TelemetryStatusGauges {
                foreground_context_tokens: m.foreground_context_tokens,
                foreground_context_limit: m.foreground_context_limit,
                foreground_busy: m.foreground_busy,
                active_bots: m.active_bots,
                active_extension_sessions: m.active_extension_sessions,
                infer_calls_total: m.infer_calls_total,
                infer_errors_total: m.infer_errors_total,
                capability_calls_total: m.capability_calls_total,
                platform: status_snap.platform,
            },
            summary,
            recent_usage,
            series,
        })
    }
}
