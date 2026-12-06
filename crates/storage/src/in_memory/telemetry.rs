// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM [`Telemetry`] maintaining three independent timestamp-sorted streams (`metrics`,
//! `usage`, `traces`) for `O(log N)` window queries and `NaN`-safe cost aggregation.

use std::fmt;
use std::sync::RwLock;

use async_trait::async_trait;
use kernel::telemetry::{
    MetricsPoint, Telemetry, TelemetryEntry, TelemetryPruneReport, TraceRecord, UsageRecord,
    UsageSummary,
};

use super::{read_lock, write_lock};

#[derive(Default)]
struct TelemetryState {
    metrics: Vec<MetricsPoint>,
    usage: Vec<UsageRecord>,
    traces: Vec<TraceRecord>,
}

/// Pure-RAM, concurrency-safe implementation of [`Telemetry`].
#[derive(Default)]
pub struct InMemoryTelemetry {
    state: RwLock<TelemetryState>,
}

impl InMemoryTelemetry {
    /// Creates an empty [`InMemoryTelemetry`] sink.
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for InMemoryTelemetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = read_lock(&self.state);
        f.debug_struct("InMemoryTelemetry")
            .field("metrics", &state.metrics.len())
            .field("usage", &state.usage.len())
            .field("traces", &state.traces.len())
            .finish()
    }
}

fn insert_sorted_by_ts<T, F>(items: &mut Vec<T>, item: T, ts: F)
where
    F: Fn(&T) -> i64,
{
    let item_ts = ts(&item);
    if items.last().is_none_or(|last| ts(last) <= item_ts) {
        items.push(item);
        return;
    }
    let idx = items.partition_point(|existing| ts(existing) <= item_ts);
    items.insert(idx, item);
}

#[async_trait]
impl Telemetry for InMemoryTelemetry {
    fn record(&self, entry: TelemetryEntry) {
        let mut state = write_lock(&self.state);
        match entry {
            TelemetryEntry::Metrics {
                snapshot,
                created_at,
            } => insert_sorted_by_ts(
                &mut state.metrics,
                MetricsPoint {
                    created_at,
                    snapshot,
                },
                |point| point.created_at,
            ),
            TelemetryEntry::Usage {
                caller,
                usage,
                created_at,
            } => insert_sorted_by_ts(
                &mut state.usage,
                UsageRecord {
                    created_at,
                    caller,
                    usage,
                },
                |record| record.created_at,
            ),
            TelemetryEntry::Trace {
                kind,
                payload,
                created_at,
            } => insert_sorted_by_ts(
                &mut state.traces,
                TraceRecord {
                    created_at,
                    kind,
                    payload,
                },
                |record| record.created_at,
            ),
        }
    }

    async fn query_metrics(
        &self,
        start_ms: i64,
        end_ms: i64,
        limit: usize,
    ) -> kernel::Result<Vec<MetricsPoint>> {
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        let state = read_lock(&self.state);
        let start = state
            .metrics
            .partition_point(|point| point.created_at < start_ms);
        Ok(state.metrics[start..]
            .iter()
            .take_while(|point| point.created_at <= end_ms)
            .take(limit)
            .cloned()
            .collect())
    }

    async fn query_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<UsageRecord>> {
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        let state = read_lock(&self.state);
        let start = state
            .usage
            .partition_point(|record| record.created_at < start_ms);
        Ok(state.usage[start..]
            .iter()
            .take_while(|record| record.created_at <= end_ms)
            .filter(|record| caller_prefix.is_none_or(|pfx| record.caller.starts_with(pfx)))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn summarize_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
    ) -> kernel::Result<UsageSummary> {
        if start_ms > end_ms {
            return Ok(UsageSummary::default());
        }
        let state = read_lock(&self.state);
        let start = state
            .usage
            .partition_point(|record| record.created_at < start_ms);
        let mut summary = UsageSummary::default();
        for record in state.usage[start..]
            .iter()
            .take_while(|record| record.created_at <= end_ms)
            .filter(|record| caller_prefix.is_none_or(|pfx| record.caller.starts_with(pfx)))
        {
            summary.accumulate(&record.usage);
        }
        Ok(summary)
    }

    async fn query_traces(
        &self,
        start_ms: i64,
        end_ms: i64,
        kind_prefix: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<TraceRecord>> {
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        let state = read_lock(&self.state);
        let start = state
            .traces
            .partition_point(|record| record.created_at < start_ms);
        Ok(state.traces[start..]
            .iter()
            .take_while(|record| record.created_at <= end_ms)
            .filter(|record| kind_prefix.is_none_or(|pfx| record.kind.starts_with(pfx)))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn prune_before(&self, cutoff_ms: i64) -> kernel::Result<TelemetryPruneReport> {
        let mut state = write_lock(&self.state);
        let m_cut = state
            .metrics
            .partition_point(|point| point.created_at < cutoff_ms);
        state.metrics.drain(..m_cut);
        let u_cut = state
            .usage
            .partition_point(|record| record.created_at < cutoff_ms);
        state.usage.drain(..u_cut);
        let t_cut = state
            .traces
            .partition_point(|record| record.created_at < cutoff_ms);
        state.traces.drain(..t_cut);
        Ok(TelemetryPruneReport {
            metrics_removed: u64::try_from(m_cut).unwrap_or(u64::MAX),
            usage_removed: u64::try_from(u_cut).unwrap_or(u64::MAX),
            traces_removed: u64::try_from(t_cut).unwrap_or(u64::MAX),
        })
    }

    async fn flush(&self) -> kernel::Result<()> {
        Ok(())
    }
}
