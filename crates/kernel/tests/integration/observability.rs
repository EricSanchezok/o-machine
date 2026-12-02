// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foundational observability & Layer 1 infra tests: `Kernel::generate` metering, truncated tool-call
//! guards, CAS `StateStore`, TOCTOU-safe ephemeral blob GC, `Telemetry::flush`, and `trace.list`.

use std::sync::Arc;
use std::time::Duration;

use kernel::engine::TokenPolicy;
use kernel::oracle::{FinishReason, GenerateRequest};
use kernel::store::BlobStore;
use kernel::{CancelToken, KernelConfig, KernelError, OracleErrorKind, StoreErrorKind};
use proto::event::{AssistantTurn, BlobData, Part, Source};
use proto::wire::ControlRequest;
use proto::{Bytes, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, call_turn, send_text_frame, text_turn};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cas_state_store_round_trips_and_rejects_corrupt_json() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());

    let p1 = TokenPolicy::data_only(SourceId::new("admin:console")?);
    let p2 = TokenPolicy::full(SourceId::new("admin:console")?);
    assert!(
        h.kernel
            .state
            .compare_and_set_typed("kernel:auth:admin", None, &p1)
            .await?
    );
    assert!(
        !h.kernel
            .state
            .compare_and_set_typed("kernel:auth:admin", None, &p2)
            .await?
    );
    assert!(
        h.kernel
            .state
            .compare_and_set_typed("kernel:auth:admin", Some(&p1), &p2)
            .await?
    );
    assert_eq!(
        h.kernel
            .state
            .get_typed::<TokenPolicy>("kernel:auth:admin")
            .await?,
        Some(p2)
    );

    h.kernel
        .state
        .set("kernel:auth:corrupt", json!("not-an-object"))
        .await?;
    assert!(matches!(
        h.kernel
            .state
            .get_typed::<TokenPolicy>("kernel:auth:corrupt")
            .await,
        Err(KernelError::Store {
            kind: StoreErrorKind::Serialization,
            ..
        })
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_shot_generate_meters_usage_and_traces_errors() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cancel = CancelToken::new();

    // Empty `items` must fail fast at the microkernel boundary before touching Oracle.
    let empty_req = GenerateRequest {
        caller: "kernel:compactor",
        model: "fast",
        system: Vec::new(),
        items: Vec::new(),
        temperature: None,
        max_tokens: None,
        reasoning_effort: None,
        extra: None,
    };
    assert!(matches!(
        h.kernel.generate(empty_req, &cancel).await,
        Err(KernelError::InvalidArgument(_))
    ));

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
    let text = h
        .kernel
        .generate_text(
            GenerateRequest::prompt("kernel:compactor", "fast", "Summarize.", "raw events"),
            &cancel,
        )
        .await?;
    assert_eq!(text, "dense summary");
    assert_eq!(h.kernel.metrics.snapshot().reasoning_tokens_total, 10);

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
    assert!(matches!(err_res, Err(ref e) if e.is_context_overflow()));

    let traces = h
        .kernel
        .telemetry
        .query_traces(0, i64::MAX, Some("oracle."), 10)
        .await?;
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].kind, "oracle.infer_error");
    assert_eq!(traces[0].payload["code"], json!("oracle_context_overflow"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn truncated_tool_calls_are_rejected_and_ephemeral_blob_gc_honors_dedup_grace_window()
-> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let admin = SourceId::new("cli:admin")?;
    h.kernel
        .gateway
        .set_bootstrap_token("tok-admin", TokenPolicy::full(admin.clone()));

    // Simulate Anthropic/OpenAI hitting `max_tokens` mid-way through a tool call.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Outcome {
            turn: call_turn("c_trunc", "dispatch", json!({"partial": true})),
            output_tokens: 4_096,
            finish_reason: FinishReason::MaxTokens,
        },
    );
    let cli_src = Source::new(admin, "cli");
    let (cli_session, _rx) = h.kernel.gateway.connect_data("tok-admin", cli_src)?;
    send_text_frame(&h, &cli_session, "m_trunc", "do big call").await?;

    let step_err = h.kernel.step().await;
    assert!(matches!(
        step_err,
        Err(KernelError::Oracle {
            kind: OracleErrorKind::InvalidRequest,
            ..
        })
    ));
    // Partial token spend MUST still be metered even when truncated tool calls are rejected!
    assert_eq!(h.kernel.metrics.snapshot().output_tokens_total, 4_096);

    let trace_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "trace.list".to_owned(),
                payload: json!({ "kind_prefix": "oracle.truncated_tool_call" }),
            },
        )
        .await?;
    assert_eq!(
        trace_resp.payload["traces"].as_array().map_or(0, Vec::len),
        1
    );

    // Ephemeral blob TTL & containerd-style dedup grace-window verification:
    let stale_blob = h
        .blobs
        .put(BlobData::new(
            "image/png",
            None,
            Bytes::from_static(b"stale"),
        ))
        .await?;
    let dedup_blob = h
        .blobs
        .put(BlobData::new(
            "image/png",
            None,
            Bytes::from_static(b"reused"),
        ))
        .await?;

    // Advance 71 hours, then re-upload `reused` (dedup hit refreshes its grace timestamp!).
    h.clock.advance_ms(71 * 3_600_000);
    let reuploaded = h
        .blobs
        .put(BlobData::new(
            "image/png",
            None,
            Bytes::from_static(b"reused"),
        ))
        .await?;
    assert_eq!(reuploaded, dedup_blob);

    // Advance 2 more hours (total 73h since T0, but only 2h since `reused` was re-uploaded).
    h.clock.advance_ms(2 * 3_600_000);
    assert_eq!(h.kernel.sweep_expired_blobs().await?, 1);
    assert!(matches!(
        h.blobs.head(&stale_blob).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert_eq!(h.blobs.head(&dedup_blob).await?.size_bytes, 6);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sampler_backpressure_shutdown_flush_and_control_series_queries() -> TestResult {
    let cfg = KernelConfig {
        session_stream_capacity: 2,
        metrics_sample_interval: Duration::from_millis(15),
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);

    let cli_id = SourceId::new("cli:slow")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _stalled_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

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
    assert_eq!(h.telemetry.flush_count(), 1);

    let live = h.kernel.metrics.snapshot();
    assert!(live.dropped_stream_frames_total >= 4);
    assert_eq!(live.foreground_context_tokens, 215);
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
    assert!(series_resp.payload["points"].as_array().map_or(0, Vec::len) >= 2);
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
