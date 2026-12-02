// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Adaptive `dispatch` (inline vs background), `SubTask` `steer`, UTF-8 blob offloading,
//! crash recovery, and step-budget guardrails.

use std::sync::Arc;
use std::time::Duration;

use kernel::engine::{InterruptKind, Priority, TokenPolicy};
use kernel::store::{EventStore, StateStore, Timeline};
use kernel::worker::{Job, JobKind, JobOutcome, WorkerConfig, WorkerPool};
use kernel::{CancelToken, KernelConfig};
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Source};
use proto::wire::ControlRequest;
use proto::{JobId, SourceId, Value};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, send_text_frame, text_turn,
};

fn seed_utf8_subtask_oracle(h: &TestHarness, subtask_release: &Arc<Notify>) {
    h.oracle.push_step(
        "worker",
        ScriptedStep::Gated {
            release: Arc::clone(subtask_release),
            turn: call_turn("sub_c1", "huge_utf8_dump", json!({ "service": "gw" })),
        },
    );
    let blobs_ref = Arc::clone(&h.blobs);
    h.oracle.push_step(
        "worker",
        ScriptedStep::Dynamic(Box::new(move |ctx| {
            let steered = ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("focus_marker"))))
            });
            let bid = blobs_ref
                .all_ids()
                .first()
                .map_or_else(String::new, |b| b.as_str().to_owned());
            call_turn(
                "sub_c2",
                "read_blob",
                json!({ "id": bid, "offset": 5, "limit": 64, "steered": steered }),
            )
        })),
    );
    h.oracle.push_step(
        "worker",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let slice_ok = ctx.items.iter().any(|item| {
                matches!(item, EventKind::CapabilityResult { call_id, is_error: false, parts }
                    if call_id == "sub_c2" && parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("微内核"))))
            });
            text_turn(&format!("subtask_done slice_ok={slice_ok}"))
        })),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_capability_returns_inline_without_background_wakeup() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    h.kernel
        .capabilities
        .register_local(Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "fast_ping".to_owned(),
                description: "Fast synchronous check".to_owned(),
                params_schema: json!({"type": "object"}),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            output: "pong_inline_ok".to_owned(),
        }));

    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: Vec::new(),
            turn: call_turn(
                "c_fast",
                "dispatch",
                json!({ "kind": { "type": "capability", "name": "fast_ping", "args": {} } }),
            ),
            output_tokens: 15,
        },
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let saw_inline = ctx.items.iter().any(|item| {
                matches!(item, EventKind::CapabilityResult { parts, is_error: false, .. }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text == "pong_inline_ok")))
            });
            text_turn(&format!("inline_verified={saw_inline}"))
        })),
    );

    send_text_frame(&h, &cli_session, "idem-fast", "run fast check").await?;

    let committed = h.kernel.step().await?;
    assert!(matches!(
        committed,
        Some(ref ev) if !ev.interrupted && ev.kind == EventKind::Assistant(text_turn("inline_verified=true"))
    ));
    assert_eq!(h.kernel.inbox.len(), 0);
    assert_eq!(
        h.events
            .range(Timeline::Main { source_id: None }, 1, 10, 10)
            .await?
            .len(),
        4
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_subtask_absorbs_steer_and_offloads_multibyte_utf8() -> TestResult {
    let mut cfg = KernelConfig {
        inline_dispatch_wait: Duration::from_millis(35),
        ..KernelConfig::default()
    };
    cfg.worker.max_inline_result_bytes = 512;
    let h = TestHarness::with_config(cfg);

    h.kernel
        .capabilities
        .register_local(Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "huge_utf8_dump".to_owned(),
                description: "Emits oversized multibyte UTF-8 text".to_owned(),
                params_schema: json!({"type": "object"}),
                scope: None,
                locks: vec!["log:{service}".to_owned()],
                interrupt_policy: InterruptPolicy::Cancel,
            },
            output: "🚀微内核高并发边界测试🎯".repeat(80),
        }));

    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    let subtask_release = Arc::new(Notify::new());
    seed_utf8_subtask_oracle(&h, &subtask_release);

    for turn in [
        call_turn(
            "c_bg",
            "dispatch",
            json!({ "kind": { "type": "sub_task", "goal": "analyze huge utf8 logs" } }),
        ),
        call_turn(
            "c_steer",
            "steer",
            json!({ "job_id": "job_000001", "instruction": "check focus_marker" }),
        ),
        text_turn("Running in background."),
    ] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn,
                output_tokens: 12,
            },
        );
    }

    send_text_frame(&h, &cli_session, "idem-bg", "analyze logs").await?;
    h.kernel.step().await?;
    assert_eq!(h.kernel.workers.active_jobs().len(), 1);
    subtask_release.notify_waiters();

    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let ok = ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("subtask_done slice_ok=true"))))
            });
            text_turn(&format!("final_report={ok}"))
        })),
    );

    let followup = h.kernel.step().await?;
    assert!(matches!(
        followup,
        Some(ref ev) if ev.kind == EventKind::Assistant(text_turn("final_report=true"))
    ));

    let stored_blobs = h.blobs.all_ids();
    assert_eq!(stored_blobs.len(), 1);
    assert!(!h.blobs.is_pinned(&stored_blobs[0]));

    let job_events_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-cli",
            ControlRequest {
                op: "job.events".to_owned(),
                payload: json!({ "job_id": "job_000001" }),
            },
        )
        .await?;
    assert_eq!(
        job_events_resp.payload["events"]
            .as_array()
            .map_or(0, Vec::len),
        7
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_recovery_converges_stale_jobs_and_budget_guardrails_trip() -> TestResult {
    let cfg = KernelConfig {
        worker: WorkerConfig {
            subtask_max_steps: 2,
            ..WorkerConfig::default()
        },
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);

    let stale_job = Job {
        id: JobId::new("job_crashed_99")?,
        kind: JobKind::SubTask {
            goal: "nightly backup".to_owned(),
            model: None,
        },
        source: Some(Source::new(SourceId::new("cli:mac")?, "cli")),
        target: None,
        summary: "nightly backup".to_owned(),
    };
    h.state
        .set(
            &format!("{}job_crashed_99", WorkerPool::RUNNING_JOB_PREFIX),
            serde_json::to_value(&stale_job)?,
        )
        .await?;

    let recovered = h.kernel.recover().await?;
    assert_eq!(recovered, vec![stale_job]);
    assert_eq!(
        h.state.scan(WorkerPool::RUNNING_JOB_PREFIX, 10).await?,
        Vec::<(String, Value)>::new()
    );

    let shutdown = CancelToken::new();
    let recovery_batch = h.kernel.inbox.pop_batch(&shutdown).await?;
    assert_eq!(recovery_batch[0].priority, Priority::High);
    assert!(matches!(
        &recovery_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Failed { error }
        } if job.id.as_str() == "job_crashed_99" && error.contains("restart")
    ));

    h.kernel
        .capabilities
        .register_local(Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "noop_tool".to_owned(),
                description: "No-op".to_owned(),
                params_schema: json!({"type": "object"}),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            output: "tick".to_owned(),
        }));
    for idx in 0..3 {
        h.oracle.push_step(
            "worker",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn: call_turn(&format!("loop_{idx}"), "noop_tool", json!({})),
                output_tokens: 10,
            },
        );
    }

    let dispatched = h
        .kernel
        .workers
        .dispatch(
            JobKind::SubTask {
                goal: "infinite loop".to_owned(),
                model: None,
            },
            None,
            None,
        )
        .await?;

    let guardrail_batch = h.kernel.inbox.pop_batch(&shutdown).await?;
    assert_eq!(guardrail_batch[0].priority, Priority::High);
    assert!(matches!(
        &guardrail_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Failed { error }
        } if job.id == dispatched.id && error.contains("exceeded max_steps (2)")
    ));

    let kernel_run = Arc::clone(&h.kernel);
    let run_handle = tokio::spawn(async move { kernel_run.run().await });
    tokio::task::yield_now().await;
    h.kernel.shutdown();
    assert_eq!(run_handle.await?, Ok(()));
    Ok(())
}
