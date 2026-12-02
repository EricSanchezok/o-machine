// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified `run_turn` verification: `Priority::High` step-boundary queueing, `Priority::Urgent`
//! mid-tool and mid-stream `PreemptStep`, `ClientFrame::Cancel` whole-turn `AbortTurn`,
//! `StuckDetector` warn-then-abort, and `ContextOverflow` self-healing.

use std::sync::Arc;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::store::{EventStore, Timeline};
use kernel::{KernelError, OracleErrorKind};
use proto::Value;
use proto::capability::{CapabilityCall, CapabilityExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Priority};
use proto::wire::ClientFrame;
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, TestHarness, call_turn, concat_parts_text, send_priority_frame, send_text_frame,
    text_turn,
};

struct GatedCapability {
    spec: CapabilitySpec,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl Capability for GatedCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        self.started.notify_waiters();
        if ctx
            .cancel
            .run_until_cancelled(self.release.notified())
            .await
            .is_none()
        {
            return Err(KernelError::Cancelled);
        }
        Ok(vec![Part::text("tool-finished")])
    }
}

struct FailingCapability {
    spec: CapabilitySpec,
}

#[async_trait]
impl Capability for FailingCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        Err(KernelError::InvalidArgument("missing file".to_owned()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn high_priority_bursts_queue_until_step_boundary_without_interrupting_tool() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "diag".to_owned(),
            exposure: CapabilityExposure::Foreground,
            claim: None,
            instructions: None,
        },
        vec![Arc::new(GatedCapability {
            spec: CapabilitySpec {
                name: "probe".to_owned(),
                description: "probe".to_owned(),
                params_schema: json!({"type": "object"}),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        })],
    )?;

    let (session, _rx) = h.connect_channel("cli:u", "cli", "tok-u")?;
    send_text_frame(&h, &session, "m1", "check server").await?;

    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("p1", "diag__probe", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("all checked")));

    let h_step = Arc::clone(&h);
    let step_task = tokio::spawn(async move { h_step.kernel.step().await });

    started.notified().await;
    // Two human High-priority follow-ups arrive while `diag__probe` is running; tool MUST NOT abort!
    send_text_frame(&h, &session, "m2", "also check disk").await?;
    send_text_frame(&h, &session, "m3", "and memory").await?;
    release.notify_waiters();

    let final_ev = step_task.await??.ok_or("expected completed turn")?;
    assert!(!final_ev.interrupted);

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    // Exact causal order on Timeline::Foreground:
    // [User(m1), Assistant(p1), CapabilityResult(p1="tool-finished"), User(m2), User(m3), Assistant("all checked")]
    assert_eq!(fg_events.len(), 6);
    assert!(matches!(
        &fg_events[2].kind,
        EventKind::CapabilityResult { call_id, is_error: false, .. } if call_id == "p1"
    ));
    assert!(matches!(&fg_events[3].kind, EventKind::User { .. }));
    assert!(matches!(&fg_events[4].kind, EventKind::User { .. }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn urgent_barge_in_preempts_mid_tool_and_mid_stream_with_clean_pairing() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let tool_started = Arc::new(Notify::new());
    let tool_release = Arc::new(Notify::new());
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "slow".to_owned(),
            exposure: CapabilityExposure::Foreground,
            claim: None,
            instructions: None,
        },
        vec![Arc::new(GatedCapability {
            spec: CapabilitySpec {
                name: "scan".to_owned(),
                description: "scan".to_owned(),
                params_schema: json!({"type": "object"}),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            started: Arc::clone(&tool_started),
            release: tool_release,
        })],
    )?;

    let (session, _rx) = h.connect_channel("voice:mic", "voice", "tok-v")?;
    send_text_frame(&h, &session, "v1", "run deep scan").await?;

    let stream_started = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("sc_1", "slow__scan", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&stream_started),
            reasoning_prefix: Some("thinking...".to_owned()),
            text_prefix: Some("Starting alternate".to_owned()),
            uncommitted_calls: vec![CapabilityCall {
                call_id: "uncommitted_1".to_owned(),
                name: "slow__scan".to_owned(),
                args: json!({}),
            }],
            output_tokens: 15,
        },
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("pivoted cleanly")),
    );

    let h_step = Arc::clone(&h);
    let step_task = tokio::spawn(async move { h_step.kernel.step().await });

    // 1. Preempt mid-tool with Priority::Urgent -> cancels `slow__scan`, pairs cancelled result, continues!
    tool_started.notified().await;
    send_priority_frame(
        &h,
        &session,
        "v2",
        "stop scan, do quick summary",
        Priority::Urgent,
    )
    .await?;

    // 2. Preempt mid-stream with Priority::Urgent -> drops uncommitted_calls, saves partial text, continues!
    stream_started.notified().await;
    send_priority_frame(&h, &session, "v3", "actually just say hi", Priority::Urgent).await?;

    let done = step_task.await??.ok_or("expected final event")?;
    assert!(!done.interrupted);
    assert_eq!(h.kernel.metrics().snapshot().preempted_steps_total, 2);

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    assert!(fg_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "sc_1"
    )));
    assert!(
        fg_events.iter().any(|ev| ev.interrupted
            && matches!(&ev.kind, EventKind::Assistant(t) if t.calls.is_empty()))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_cancel_aborts_turn_and_stuck_detector_plus_overflow_heal_work() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot.stuck_warn_threshold = 2;
    cfg.bot.stuck_abort_threshold = 3;
    let h = Arc::new(TestHarness::with_config(cfg));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "fs".to_owned(),
            exposure: CapabilityExposure::Foreground,
            claim: None,
            instructions: None,
        },
        vec![Arc::new(FailingCapability {
            spec: CapabilitySpec {
                name: "read".to_owned(),
                description: "read".to_owned(),
                params_schema: json!({"type": "object"}),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
        })],
    )?;

    let (session, _rx) = h.connect_channel("cli:c", "cli", "tok-c")?;

    // 1. ClientFrame::Cancel purges queued input and aborts active turn immediately.
    let started = Arc::new(Notify::new());
    send_text_frame(&h, &session, "c1", "long thought").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&started),
            reasoning_prefix: None,
            text_prefix: Some("working...".to_owned()),
            uncommitted_calls: Vec::new(),
            output_tokens: 5,
        },
    );
    let h_cancel = Arc::clone(&h);
    let cancel_turn = tokio::spawn(async move { h_cancel.kernel.step().await });
    started.notified().await;
    h.kernel
        .gateway()
        .handle_client_frame(&session, ClientFrame::Cancel)
        .await?;
    let aborted = cancel_turn
        .await??
        .ok_or("expected partial aborted event")?;
    assert!(aborted.interrupted);

    // 2. ContextOverflow trims oldest history group and retries seamlessly.
    send_text_frame(&h, &session, "c2", "recover from overflow").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt exceeded limit",
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("trimmed ok")));
    h.kernel.step().await?;

    // 3. StuckDetector warns at 2 identical failing calls and aborts at 3.
    send_text_frame(&h, &session, "c3", "loop").await?;
    for cid in ["l1", "l2", "l3"] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::turn(call_turn(cid, "fs__read", json!({"p": "x"}))),
        );
    }
    let err = h
        .kernel
        .step()
        .await
        .err()
        .ok_or("expected stuck guardrail abort")?;
    assert_eq!(err.code(), "guardrail_exceeded");

    let reqs = h.oracle.recorded_requests();
    let warned_req = reqs.last().ok_or("missing last req")?;
    assert!(warned_req.items.iter().any(|i| match i {
        EventKind::User { parts } => concat_parts_text(parts).contains("[kernel guardrail]"),
        _ => false,
    }));
    Ok(())
}
