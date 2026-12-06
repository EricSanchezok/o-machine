// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`Telemetry`].

use std::sync::Arc;

use kernel::telemetry::{MetricsSnapshot, Telemetry, TelemetryEntry, Usage};
use serde_json::json;

use crate::TestResult;

pub(crate) async fn run(telemetry: Arc<dyn Telemetry>) -> TestResult {
    verify_sorted_window_and_prefix_queries(&telemetry).await?;
    verify_usage_summary_and_flush(&telemetry).await?;
    verify_prune_before(&telemetry).await?;
    Ok(())
}

fn usage(input: u64, cached: u64, output: u64, cost: Option<f64>) -> Usage {
    Usage {
        model: "m1".to_owned(),
        vendor: "v1".to_owned(),
        input_tokens: input,
        cached_read_tokens: cached,
        cached_write_tokens: 0,
        output_tokens: output,
        reasoning_tokens: 4,
        cost_usd: cost,
        ttft_ms: Some(12),
        latency_ms: 80,
    }
}

async fn verify_sorted_window_and_prefix_queries(telemetry: &Arc<dyn Telemetry>) -> TestResult {
    // Record out-of-order timestamps across all three streams.
    telemetry.record(TelemetryEntry::Metrics {
        snapshot: MetricsSnapshot {
            active_bots: 3,
            ..MetricsSnapshot::default()
        },
        created_at: 300,
    });
    telemetry.record(TelemetryEntry::Metrics {
        snapshot: MetricsSnapshot {
            active_bots: 1,
            ..MetricsSnapshot::default()
        },
        created_at: 100,
    });
    telemetry.record(TelemetryEntry::Metrics {
        snapshot: MetricsSnapshot {
            active_bots: 2,
            ..MetricsSnapshot::default()
        },
        created_at: 200,
    });

    telemetry.record(TelemetryEntry::Trace {
        kind: "capability.timeout".to_owned(),
        payload: json!({ "call": 2 }),
        created_at: 250,
    });
    telemetry.record(TelemetryEntry::Trace {
        kind: "oracle.failover".to_owned(),
        payload: json!({ "call": 1 }),
        created_at: 150,
    });
    telemetry.record(TelemetryEntry::Trace {
        kind: "oracle.retry".to_owned(),
        payload: json!({ "call": 3 }),
        created_at: 350,
    });

    // Queries return strictly ascending order within inclusive [start_ms, end_ms].
    let metrics = telemetry.query_metrics(100, 300, 2).await?;
    assert_eq!(
        metrics
            .iter()
            .map(|p| (p.created_at, p.snapshot.active_bots))
            .collect::<Vec<_>>(),
        vec![(100, 1), (200, 2)]
    );
    assert!(
        telemetry.query_metrics(300, 100, 10).await?.is_empty(),
        "expected empty metrics for inverted time window"
    );
    assert!(
        telemetry.query_metrics(100, 300, 0).await?.is_empty(),
        "expected empty metrics for limit 0"
    );

    let oracle_traces = telemetry
        .query_traces(100, 400, Some("oracle."), 10)
        .await?;
    assert_eq!(
        oracle_traces
            .iter()
            .map(|t| (t.created_at, t.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![(150, "oracle.failover"), (350, "oracle.retry")]
    );
    Ok(())
}

async fn verify_usage_summary_and_flush(telemetry: &Arc<dyn Telemetry>) -> TestResult {
    telemetry.record(TelemetryEntry::Usage {
        caller: "bot:b1".to_owned(),
        usage: usage(50, 20, 10, Some(f64::NAN)),
        created_at: 500,
    });
    telemetry.record(TelemetryEntry::Usage {
        caller: "foreground".to_owned(),
        usage: usage(100, 40, 30, Some(0.25)),
        created_at: 200,
    });
    telemetry.record(TelemetryEntry::Usage {
        caller: "bot:b2".to_owned(),
        usage: usage(25, 5, 15, Some(-5.0)),
        created_at: 400,
    });
    telemetry.record(TelemetryEntry::Usage {
        caller: "bot:b1".to_owned(),
        usage: usage(10, 0, 5, Some(0.75)),
        created_at: 600,
    });

    let bot_records = telemetry.query_usage(300, 600, Some("bot:"), 10).await?;
    assert_eq!(
        bot_records.iter().map(|r| r.created_at).collect::<Vec<_>>(),
        vec![400, 500, 600]
    );

    let bot_sum = telemetry.summarize_usage(300, 600, Some("bot:")).await?;
    assert_eq!(bot_sum.calls, 3);
    assert_eq!(bot_sum.input_tokens, 85);
    assert_eq!(bot_sum.cached_read_tokens, 25);
    assert_eq!(bot_sum.output_tokens, 30);
    assert_eq!(bot_sum.reasoning_tokens, 12);
    assert!((bot_sum.cost_usd - 0.75).abs() < 1e-9);

    let inverted = telemetry.summarize_usage(600, 300, None).await?;
    assert_eq!(inverted.calls, 0);

    telemetry.flush().await?;
    Ok(())
}

async fn verify_prune_before(telemetry: &Arc<dyn Telemetry>) -> TestResult {
    // Earlier steps populated:
    // - metrics at 100, 200, 300
    // - traces at 150, 250, 350
    // - usage at 200, 400, 500, 600
    // Record one more buffered metric at 50 without flushing first to verify `prune_before`
    // flushes dirty records before deleting.
    telemetry.record(TelemetryEntry::Metrics {
        snapshot: MetricsSnapshot::default(),
        created_at: 50,
    });

    // Strict `< cutoff_ms`: cutoff = 250 removes metrics(50,100,200), usage(200), traces(150),
    // while preserving exact-boundary trace(250) and all newer rows.
    let report = telemetry.prune_before(250).await?;
    assert_eq!(report.metrics_removed, 3);
    assert_eq!(report.usage_removed, 1);
    assert_eq!(report.traces_removed, 1);
    assert_eq!(report.total_removed(), 5);

    let remaining_metrics = telemetry.query_metrics(0, 1000, 10).await?;
    assert_eq!(
        remaining_metrics
            .iter()
            .map(|p| p.created_at)
            .collect::<Vec<_>>(),
        vec![300]
    );
    let remaining_traces = telemetry.query_traces(0, 1000, None, 10).await?;
    assert_eq!(
        remaining_traces
            .iter()
            .map(|t| t.created_at)
            .collect::<Vec<_>>(),
        vec![250, 350]
    );
    let remaining_usage = telemetry.query_usage(0, 1000, None, 10).await?;
    assert_eq!(
        remaining_usage
            .iter()
            .map(|u| u.created_at)
            .collect::<Vec<_>>(),
        vec![400, 500, 600]
    );

    // Repeating prune at the same cutoff is an idempotent zero-row no-op.
    let second = telemetry.prune_before(250).await?;
    assert_eq!(second.total_removed(), 0);
    Ok(())
}
