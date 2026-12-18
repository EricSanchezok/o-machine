// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified `run_turn` verification: `Priority::High` step-boundary queueing, `Priority::Urgent`
//! mid-tool and mid-stream `PreemptStep`, `DataClientFrame::Cancel` whole-turn `AbortTurn`,
//! `StuckDetector` warn-then-abort, and `ContextOverflow` self-healing.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext, RunBudget};
use kernel::store::{BotStatus, EventStore, Timeline};
use kernel::{KernelError, OracleErrorKind};
use proto::Value;
use proto::capability::{AgentExposure, CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Priority};
use proto::wire::DataClientFrame;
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

    async fn invoke(
        &self,
        _args: Value,
        ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        self.started.notify_one();
        if ctx
            .cancel
            .run_until_cancelled(self.release.notified())
            .await
            .is_none()
        {
            return Err(KernelError::Cancelled);
        }
        Ok(kernel::capability::CapabilityOutput::text("tool-finished"))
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

    async fn invoke(
        &self,
        _args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        Err(KernelError::InvalidArgument("missing file".to_owned()))
    }
}

#[tokio::test]
async fn high_priority_bursts_queue_until_step_boundary_without_interrupting_tool() -> TestResult {
    // Exercises single-lane `PriorityInbox` step-boundary folding (`max_concurrent_trajectories = 1`).
    let mut cfg = TestHarness::default_config();
    cfg.foreground_concurrency.max_concurrent_trajectories = 1;
    let h = Arc::new(TestHarness::with_config(cfg));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "diag".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(GatedCapability {
            spec: CapabilitySpec {
                name: "probe".to_owned(),
                description: "probe".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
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
    tokio::time::timeout(Duration::from_secs(2), async {
        while !h.kernel.foreground_inbox().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    release.notify_one();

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
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(GatedCapability {
            spec: CapabilitySpec {
                name: "scan".to_owned(),
                description: "scan".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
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
            uncommitted_calls: vec![CapabilityCall::new(
                "uncommitted_1",
                "slow__scan",
                json!({}),
            )],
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
    cfg.stuck_warn_threshold = 2;
    cfg.stuck_abort_threshold = 3;
    let h = Arc::new(TestHarness::with_config(cfg));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "fs".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(FailingCapability {
            spec: CapabilitySpec {
                name: "read".to_owned(),
                description: "read".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
        })],
    )?;

    let (session, _rx) = h.connect_channel("cli:c", "cli", "tok-c")?;

    // 1. DataClientFrame::Cancel purges queued input and aborts active turn immediately.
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
        .handle_data_frame(&session, DataClientFrame::Cancel)
        .await?;
    let aborted = cancel_turn
        .await??
        .ok_or("expected partial aborted event")?;
    assert!(aborted.interrupted);

    // 2. ContextOverflow triggers Stage-1 same-model emergency compaction and retries seamlessly.
    send_text_frame(&h, &session, "c2", "recover from overflow").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt exceeded limit",
        )),
    );
    h.oracle.push_step(
        "generate:foreground",
        ScriptedStep::turn(text_turn("Archived earlier aborted thought.")),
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
        EventKind::User { parts } => concat_parts_text(parts).contains("<system_reminder>"),
        _ => false,
    }));
    Ok(())
}

struct HeartbeatingTool {
    spec: CapabilitySpec,
}

#[async_trait]
impl Capability for HeartbeatingTool {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: Value,
        ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        loop {
            ctx.heartbeat.touch();
            if ctx
                .cancel
                .run_until_cancelled(tokio::time::sleep(Duration::from_millis(10)))
                .await
                .is_none()
            {
                return Err(KernelError::Cancelled);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
#[allow(clippy::too_many_lines)]
async fn max_duration_enforces_during_heartbeating_tool_and_aborted_step_records_usage()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot.default_budget = RunBudget {
        max_duration_ms: Some(45),
        max_tokens: None,
        max_cost_usd: None,
    };
    cfg.capability_idle_timeout = Duration::from_secs(30);
    let h = TestHarness::with_config(cfg);

    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "hb".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Long heartbeating jobs".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(HeartbeatingTool {
                spec: CapabilitySpec {
                    name: "forever".to_owned(),
                    description: "heartbeats forever".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
            }),
            Arc::new(HeartbeatingTool {
                spec: CapabilitySpec {
                    name: "forever_detach".to_owned(),
                    description: "detachable tool that heartbeats until hard-cancelled".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Detach,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
            }),
        ],
    )?;

    // 1. `max_duration_ms` hard-cancels both `Cancel` and `Detach` heartbeating tools, preserves
    //    1:1 call_id pairing, and records usage!
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(proto::event::AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("hb_1", "hb__forever", json!({})),
                CapabilityCall::new("hb_det", "hb__forever_detach", json!({})),
            ],
        }),
    );
    let bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("budget-bot", "Duration test")
                .with_parts(vec![Part::text("Run until budget expires")]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let rec = h.kernel.bots().get(&bot.id).await?.ok_or("missing bot")?;
    assert_eq!(rec.status, BotStatus::Failed);
    assert!(
        rec.status_note
            .as_deref()
            .is_some_and(|n| n.contains("max_duration_ms"))
    );
    assert_eq!(rec.total_usage.calls, 1);

    let bot_events = h
        .events
        .list_since(Timeline::Bot(bot.id.as_str()), 0, 16)
        .await?;
    assert!(bot_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "hb_1"
    )));
    assert!(bot_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "hb_det"
    )));

    // 2. Preempted/stopped Bot step STILL records partial `Usage` into `BotRecord::total_usage`!
    let mut cfg2 = TestHarness::default_config();
    cfg2.bot.default_budget = RunBudget::default();
    let h2 = TestHarness::with_config(cfg2);
    let started = Arc::new(Notify::new());
    h2.oracle.push_step(
        "bot",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&started),
            reasoning_prefix: None,
            text_prefix: Some("partial work".to_owned()),
            uncommitted_calls: Vec::new(),
            output_tokens: 17,
        },
    );
    let bot2 = h2
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("stop-usage", "Stop usage test")
                .with_parts(vec![Part::text("Start slow inference")]),
        )
        .await?;
    started.notified().await;
    assert!(h2.kernel.bots().stop(&bot2.id).await?);
    h2.wait_until_bots_idle().await;

    let rec2 = h2
        .kernel
        .bots()
        .get(&bot2.id)
        .await?
        .ok_or("missing bot2")?;
    assert_eq!(rec2.status, BotStatus::Cancelled);
    assert_eq!(rec2.total_usage.calls, 1);
    assert_eq!(rec2.total_usage.output_tokens, 17);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_arrivals_preserve_messages_and_enforce_token_budget() -> TestResult {
    // 1. Within budget: Step 1 drains a late arrival and continues; BOTH steps record usage!
    let mut cfg = TestHarness::default_config();
    cfg.bot.default_budget = RunBudget {
        max_duration_ms: None,
        max_tokens: Some(1_000),
        max_cost_usd: None,
    };
    let h = TestHarness::with_config(cfg);

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&started)),
            release: Arc::clone(&release),
            turn: text_turn("step 1 answer"),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("step 2 answer")));
    let bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("late-ok", "Late arrival ok")
                .with_parts(vec![Part::text("First task")]),
        )
        .await?;
    started.notified().await;
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::foreground(),
            &bot.id,
            vec![Part::text("Follow-up task")],
            Priority::Normal,
            None,
        )
        .await?;
    release.notify_one();
    h.wait_until_bots_idle().await;
    let rec = h.kernel.bots().get(&bot.id).await?.ok_or("missing bot")?;
    assert_eq!(rec.status, BotStatus::Idle);
    assert_eq!(rec.total_usage.calls, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_arrivals_over_token_budget_preserve_mail_before_guardrail_halt() -> TestResult {
    // Over `max_tokens`: late arrival is STILL committed to `Timeline::Bot` (zero lost mail),
    // then `GuardrailExceeded` halts the run before starting Step 2!
    let mut cfg2 = TestHarness::default_config();
    cfg2.bot.default_budget = RunBudget {
        max_duration_ms: None,
        max_tokens: Some(100),
        max_cost_usd: None,
    };
    let h2 = TestHarness::with_config(cfg2);
    let started2 = Arc::new(Notify::new());
    let release2 = Arc::new(Notify::new());
    h2.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&started2)),
            release: Arc::clone(&release2),
            turn: text_turn("step 1 over 100 tokens"),
        },
    );
    let bot2 = h2
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("late-breach", "Late arrival breach")
                .with_parts(vec![Part::text("Initial task")]),
        )
        .await?;
    started2.notified().await;
    h2.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::foreground(),
            &bot2.id,
            vec![Part::text("Late follow-up preserved")],
            Priority::Normal,
            None,
        )
        .await?;
    release2.notify_one();
    h2.wait_until_bots_idle().await;

    let rec2 = h2
        .kernel
        .bots()
        .get(&bot2.id)
        .await?
        .ok_or("missing bot2")?;
    assert_eq!(rec2.status, BotStatus::Failed);
    assert!(
        rec2.status_note
            .as_deref()
            .is_some_and(|n| n.contains("max_tokens"))
    );
    assert_eq!(rec2.total_usage.calls, 1);
    let events2 = h2
        .events
        .list_since(Timeline::Bot(bot2.id.as_str()), 0, 16)
        .await?;
    assert!(events2.iter().any(|ev| match &ev.kind {
        EventKind::User { parts } => concat_parts_text(parts).contains("Late follow-up preserved"),
        _ => false,
    }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn truncated_tool_call_and_exhausted_transient_abort_cleanly_without_double_retry()
-> TestResult {
    let h = TestHarness::new();
    let (session, _rx) = h.connect_channel("cli:recovery", "cli", "tok-recovery")?;

    // 1. MaxTokens while emitting a capability call must surface OutputTruncated (Terminal)
    //    without executing the tool or retrying.
    send_text_frame(&h, &session, "r1", "emit truncated call").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WithFinishReason {
            turn: call_turn("trunc1", "fs__read", json!({"partial": true})),
            finish_reason: kernel::oracle::FinishReason::MaxTokens,
        },
    );
    let err = h
        .kernel
        .step()
        .await
        .err()
        .ok_or("expected OutputTruncated error")?;
    assert!(matches!(
        err,
        KernelError::Oracle {
            kind: OracleErrorKind::OutputTruncated,
            ..
        }
    ));
    assert_eq!(h.oracle.recorded_requests().len(), 1);

    // 2. Transient Oracle error already exhausted by OracleRouter must NOT be double-retried by
    //    kernel::runtime::recovery (strict layer ownership).
    send_text_frame(&h, &session, "r2", "exhausted transient").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::RateLimited {
                retry_after_ms: Some(1_000),
            },
            "HTTP 429 exhausted",
        )),
    );
    let err2 = h
        .kernel
        .step()
        .await
        .err()
        .ok_or("expected RateLimited error")?;
    assert!(matches!(
        err2,
        KernelError::Oracle {
            kind: OracleErrorKind::RateLimited {
                retry_after_ms: Some(1_000),
            },
            ..
        }
    ));
    assert_eq!(h.oracle.recorded_requests().len(), 2);
    Ok(())
}

struct SequenceCapability {
    spec: CapabilitySpec,
    outputs: std::sync::Mutex<std::collections::VecDeque<String>>,
}

#[async_trait]
impl Capability for SequenceCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        let next = self
            .outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or_default();
        Ok(kernel::capability::CapabilityOutput::ok(vec![Part::text(
            next,
        )]))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stuck_detector_allows_incremental_polling_and_aborts_hung_volatile_polls() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.stuck_warn_threshold = 2;
    cfg.stuck_abort_threshold = 3;
    let h = TestHarness::with_config(cfg);

    let streaming_outputs = (1..=5)
        .map(|i| {
            let state = if i < 5 { "running" } else { "exited" };
            format!(
                "proc_id=p_1 state={state} owner=foreground elapsed_ms={} silent_for_ms=50 stdin_open=false\n--- output ---\nstep-{i}-log",
                i * 1_000
            )
        })
        .collect();
    let hung_outputs = (1..=3)
        .map(|i| {
            format!(
                "proc_id=p_2 state=running owner=foreground elapsed_ms={} silent_for_ms={} stdin_open=false",
                i * 5_000,
                i * 5_000
            )
        })
        .collect();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "poll".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(SequenceCapability {
                spec: CapabilitySpec {
                    name: "stream".to_owned(),
                    description: "returns incremental build logs".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
                outputs: std::sync::Mutex::new(streaming_outputs),
            }),
            Arc::new(SequenceCapability {
                spec: CapabilitySpec {
                    name: "hung".to_owned(),
                    description: "returns silent running status with ticking elapsed_ms".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
                outputs: std::sync::Mutex::new(hung_outputs),
            }),
        ],
    )?;

    let (session, _rx) = h.connect_channel("cli:poll", "cli", "tok-poll")?;

    // 1. Five identical calls returning fresh incremental output complete cleanly without warning.
    send_text_frame(&h, &session, "p1", "wait for build").await?;
    for i in 1..=5 {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::turn(call_turn(
                &format!("s{i}"),
                "poll__stream",
                json!({"id": "p_1", "wait_ms": 1000}),
            )),
        );
    }
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("build finished")),
    );
    let done = h.kernel.step().await?;
    assert!(done.is_some());

    // 2. Three identical calls to a hung process with only ticking elapsed_ms/silent_for_ms abort.
    send_text_frame(&h, &session, "p2", "wait for hung proc").await?;
    for i in 1..=3 {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::turn(call_turn(
                &format!("h{i}"),
                "poll__hung",
                json!({"id": "p_2", "wait_ms": 5000}),
            )),
        );
    }
    let err = h
        .kernel
        .step()
        .await
        .err()
        .ok_or("expected stuck guardrail abort on hung process")?;
    assert_eq!(err.code(), "guardrail_exceeded");
    Ok(())
}
