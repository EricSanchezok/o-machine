// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foundational observability & infra tests: `Kernel::generate` single-shot metering,
//! typed `StateStore`, `RuntimeMetrics` periodic sampler, stream backpressure, and curve queries.

use std::sync::Arc;
use std::time::Duration;

use kernel::engine::TokenPolicy;
use kernel::oracle::GenerateRequest;
use kernel::{CancelToken, KernelConfig, KernelError, OracleErrorKind, StoreErrorKind};
use proto::SourceId;
use proto::event::{AssistantTurn, Part, Source};
use proto::wire::ControlRequest;
use serde_json::json;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, send_text_frame, text_turn};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_shot_generate_and_typed_state_store_meter_and_round_trip() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());

    let policy = TokenPolicy::full(SourceId::new("admin:console")?);
    h.kernel
        .state
        .set_typed("kernel:auth:admin", &policy)
        .await?;
    let loaded: Option<TokenPolicy> = h.kernel.state.get_typed("kernel:auth:admin").await?;
    assert_eq!(loaded, Some(policy));
    assert_eq!(
        h.kernel
            .state
            .get_typed::<TokenPolicy>("kernel:missing")
            .await?,
        None
    );

    h.oracle.push_step(
        "fast",
        ScriptedStep::Immediate {
            text_chunks: vec!["dense ".to_owned(), "summary".to_owned()],
            turn: AssistantTurn {
                parts: vec![Part::text("dense "), Part::text("summary")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            output_tokens: 19,
        },
    );

    let cancel = CancelToken::new();
    let text = h
        .kernel
        .generate_text(
            GenerateRequest::prompt("kernel:compactor", "fast", "Summarize.", "raw events"),
            &cancel,
        )
        .await?;
    assert_eq!(text, "dense summary");

    let snap = h.kernel.metrics.snapshot();
    assert_eq!(snap.infer_calls_total, 1);
    assert_eq!(snap.output_tokens_total, 19);

    h.oracle.push_step(
        "fast",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt exceeded 200k window",
        )),
    );
    let err_res = h
        .kernel
        .generate(
            GenerateRequest::prompt("kernel:compactor", "fast", "", "again"),
            &cancel,
        )
        .await;
    assert!(matches!(
        err_res,
        Err(ref e) if e.is_context_overflow() && !e.is_retryable() && e.code() == "oracle_context_overflow"
    ));
    assert_eq!(h.kernel.metrics.snapshot().infer_errors_total, 1);

    h.kernel
        .state
        .set("kernel:auth:corrupt", json!("not-an-object"))
        .await?;
    let bad_state = h
        .kernel
        .state
        .get_typed::<TokenPolicy>("kernel:auth:corrupt")
        .await;
    assert!(matches!(
        bad_state,
        Err(KernelError::Store {
            kind: StoreErrorKind::Serialization,
            ..
        })
    ));

    let usage_sum = h
        .kernel
        .telemetry
        .summarize_usage(0, i64::MAX, Some("kernel:compactor"))
        .await?;
    assert_eq!(usage_sum.calls, 1);
    assert_eq!(usage_sum.output_tokens, 19);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_clock_time_travel_slices_multi_day_metrics_and_usage_windows() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let day1 = h.clock.now_ms();
    h.kernel.sample_metrics();

    let cancel = CancelToken::new();
    h.oracle.push_step(
        "fast",
        ScriptedStep::Immediate {
            text_chunks: vec!["day1".to_owned()],
            turn: text_turn("day1"),
            output_tokens: 10,
        },
    );
    h.kernel
        .generate_text(
            GenerateRequest::prompt("kernel:compactor", "fast", "", "d1"),
            &cancel,
        )
        .await?;

    // Advance virtual clock by 48 hours instantly without sleeping.
    let day3 = h.clock.advance_ms(48 * 3_600_000);
    h.kernel.sample_metrics();
    h.oracle.push_step(
        "fast",
        ScriptedStep::Immediate {
            text_chunks: vec!["day3".to_owned()],
            turn: text_turn("day3"),
            output_tokens: 33,
        },
    );
    h.kernel
        .generate_text(
            GenerateRequest::prompt("kernel:compactor", "fast", "", "d3"),
            &cancel,
        )
        .await?;

    let recent_points = h
        .kernel
        .telemetry
        .query_metrics(day3 - 1_000, day3 + 1_000, 10)
        .await?;
    assert_eq!(recent_points.len(), 1);
    assert_eq!(recent_points[0].created_at, day3);

    let day1_usage = h
        .kernel
        .telemetry
        .summarize_usage(day1, day1 + 1_000, Some("kernel:compactor"))
        .await?;
    assert_eq!(day1_usage.output_tokens, 10);

    let day3_usage = h
        .kernel
        .telemetry
        .summarize_usage(day3, day3 + 1_000, Some("kernel:compactor"))
        .await?;
    assert_eq!(day3_usage.output_tokens, 33);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sampler_backpressure_and_control_series_queries() -> TestResult {
    let cfg = KernelConfig {
        session_buffer_capacity: 2,
        metrics_sample_interval: Duration::from_millis(15),
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);

    let cli_id = SourceId::new("cli:slow")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _stalled_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;
    assert_eq!(h.kernel.metrics.snapshot().active_data_sessions, 1);

    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: vec![
                "c1".to_owned(),
                "c2".to_owned(),
                "c3".to_owned(),
                "c4".to_owned(),
                "c5".to_owned(),
                "c6".to_owned(),
            ],
            turn: text_turn("done"),
            output_tokens: 25,
        },
    );

    let kernel_bg = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { kernel_bg.run().await });

    send_text_frame(&h, &cli_session, "m_slow", "stream fast").await?;
    tokio::time::sleep(Duration::from_millis(55)).await;
    h.kernel.shutdown();
    assert_eq!(run_task.await?, Ok(()));

    let live = h.kernel.metrics.snapshot();
    assert!(live.dropped_stream_frames_total >= 4);
    assert_eq!(live.foreground_context_tokens, 205);
    assert_eq!(live.foreground_context_limit, 200_000);
    assert!(!live.foreground_busy);

    let series_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-cli",
            ControlRequest {
                op: "metrics.series".to_owned(),
                payload: json!({ "limit": 50 }),
            },
        )
        .await?;
    assert!(series_resp.ok);
    let sampled_count = series_resp.payload["points"].as_array().map_or(0, Vec::len);
    assert!(sampled_count >= 2);

    let usage_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-cli",
            ControlRequest {
                op: "usage.summary".to_owned(),
                payload: json!({ "caller_prefix": "foreground" }),
            },
        )
        .await?;
    assert_eq!(usage_resp.payload["summary"]["calls"], json!(1));
    assert_eq!(usage_resp.payload["summary"]["output_tokens"], json!(25));

    drop(cli_session);
    assert_eq!(h.kernel.metrics.snapshot().active_data_sessions, 0);
    Ok(())
}
