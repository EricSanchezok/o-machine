// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-duplex `Urgent` preemption, partial `Usage` preservation, empty-prefix skip,
//! same-source coalescing, and cross-source stream/sync isolation.

use std::sync::Arc;
use std::time::Duration;

use kernel::engine::TokenPolicy;
use kernel::store::{EventStore, Timeline};
use kernel::telemetry::TelemetryEntry;
use kernel::worker::JobKind;
use kernel::{KernelConfig, KernelError, OracleErrorKind};
use proto::SourceId;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, Source};
use proto::wire::{ClientFrame, ServerFrame, StreamFrame};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, drain_channel, send_text_frame, text_turn};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_preemption_records_partial_usage_and_isolates_cross_source_streams() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let feishu_id = SourceId::new("feishu:work")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    let feishu_src = Source::new(feishu_id.clone(), "im");

    h.kernel
        .gateway
        .set_bootstrap_token("tok-cli", TokenPolicy::data_only(cli_id));
    h.kernel
        .gateway
        .set_bootstrap_token("tok-feishu", TokenPolicy::data_only(feishu_id.clone()));

    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;
    let (feishu_session, mut feishu_rx) =
        h.kernel.gateway.connect_data("tok-feishu", feishu_src)?;

    let stream_started = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&stream_started),
            reasoning_prefix: Some("thinking...".to_owned()),
            text_prefix: Some("partial draft".to_owned()),
            uncommitted_calls: vec![CapabilityCall {
                call_id: "uncommitted_1".to_owned(),
                name: "dispatch".to_owned(),
                target: None,
                args: json!({}),
            }],
            output_tokens: 47,
        },
    );

    send_text_frame(&h, &cli_session, "m1", "write essay").await?;

    let kernel_bg = Arc::clone(&h.kernel);
    let step_task = tokio::spawn(async move { kernel_bg.step().await });
    stream_started.notified().await;

    for (idem, msg) in [("m2", "wait!"), ("m3", "1-line summary")] {
        send_text_frame(&h, &cli_session, idem, msg).await?;
    }
    send_text_frame(&h, &feishu_session, "f1", "hello from feishu").await?;

    let Some(partial_ev) = step_task.await?? else {
        return Err("expected partial_event".into());
    };
    assert!(partial_ev.interrupted);
    if let EventKind::Assistant(ref turn) = partial_ev.kind {
        assert_eq!(turn.calls, Vec::<CapabilityCall>::new());
    }

    assert!(matches!(
        h.telemetry.snapshot().as_slice(),
        [TelemetryEntry::Usage { caller, usage, .. }]
            if caller == "foreground" && usage.output_tokens == 47
    ));
    assert_eq!(h.kernel.metrics.snapshot().preempted_turns_total, 1);

    for text in ["CLI summary.", "Feishu reply."] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: vec![text.to_owned()],
                turn: text_turn(text),
                output_tokens: 8,
            },
        );
    }
    h.kernel.step().await?;
    h.kernel.step().await?;
    assert_eq!(h.kernel.inbox.len(), 0);

    let leaked = drain_channel(&mut feishu_rx).iter().any(|f| match f {
        ServerFrame::Event { event } => event.source.as_ref().map(|s| &s.id) != Some(&feishu_id),
        ServerFrame::Stream {
            frame: StreamFrame::Text { text },
            ..
        } => text.contains("CLI") || text.contains("partial"),
        _ => false,
    });
    assert!(!leaked);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_prefix_cancel_skips_noise_event_and_sync_paginates_by_source() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-cli", TokenPolicy::data_only(cli_id.clone()));
    let (cli_session, mut cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    let feishu_id = SourceId::new("feishu:work")?;
    let feishu_src = Source::new(feishu_id.clone(), "im");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-feishu", TokenPolicy::data_only(feishu_id));
    let (feishu_session, _feishu_rx) = h.kernel.gateway.connect_data("tok-feishu", feishu_src)?;

    let started = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&started),
            reasoning_prefix: None,
            text_prefix: None,
            uncommitted_calls: Vec::new(),
            output_tokens: 3,
        },
    );
    send_text_frame(&h, &cli_session, "m_cancel", "abort before first token").await?;

    let kernel_bg = Arc::clone(&h.kernel);
    let cancel_step = tokio::spawn(async move { kernel_bg.step().await });
    started.notified().await;

    // Unrelated source's Cancel must NOT preempt `cli:mac`'s active turn.
    h.kernel
        .gateway
        .handle_client_frame(&feishu_session, ClientFrame::Cancel)
        .await?;
    tokio::task::yield_now().await;
    assert!(!cancel_step.is_finished());

    h.kernel
        .gateway
        .handle_client_frame(&cli_session, ClientFrame::Cancel)
        .await?;

    assert_eq!(cancel_step.await??, None);
    let frames = drain_channel(&mut cli_rx);
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::End { event_id: None },
            ..
        }
    )));

    h.kernel
        .gateway
        .handle_client_frame(
            &cli_session,
            ClientFrame::Sync {
                since_id: 0,
                limit: 10,
            },
        )
        .await?;
    let sync_frames = drain_channel(&mut cli_rx);
    assert!(matches!(
        sync_frames.as_slice(),
        [ServerFrame::Sync { events, has_more: false }]
            if events.len() == 1 && events[0].source.as_ref().map(|s| &s.id) == Some(&cli_id)
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_multi_tool_batch_pairs_every_call_id_without_orphans() -> TestResult {
    let cfg = KernelConfig {
        inline_dispatch_wait: Duration::from_secs(5),
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);
    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-cli", TokenPolicy::data_only(cli_id));
    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    // SubTasks block on `subtask_gate` so Foreground's 3 parallel `dispatch` calls wait inline.
    let subtask_gate = Arc::new(Notify::new());
    for _ in 0..3 {
        h.oracle.push_step(
            "worker",
            ScriptedStep::Gated {
                release: Arc::clone(&subtask_gate),
                turn: text_turn("bg_done"),
            },
        );
    }

    let calls: Vec<CapabilityCall> = ["c_batch_1", "c_batch_2", "c_batch_3"]
        .into_iter()
        .map(|cid| CapabilityCall {
            call_id: cid.to_owned(),
            name: "dispatch".to_owned(),
            target: None,
            args: json!({ "kind": { "type": "sub_task", "goal": cid } }),
        })
        .collect();
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: Vec::new(),
            turn: AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls,
            },
            output_tokens: 30,
        },
    );

    send_text_frame(&h, &cli_session, "m_multi", "launch 3 jobs").await?;
    let kernel_bg = Arc::clone(&h.kernel);
    let step_task = tokio::spawn(async move { kernel_bg.step().await });

    // Wait until all 3 parallel `dispatch` calls have spawned their background jobs.
    while h.kernel.workers.active_jobs().len() < 3 {
        tokio::task::yield_now().await;
    }

    h.kernel
        .gateway
        .handle_client_frame(&cli_session, ClientFrame::Cancel)
        .await?;
    assert!(step_task.await??.is_some());

    // Verify `Timeline::Main` has User -> Assistant(3 calls) -> 3 ordered CapabilityResult events!
    let main_events = h
        .events
        .range(Timeline::Main { source_id: None }, 1, 100, 100)
        .await?;
    let result_ids: Vec<&str> = main_events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::CapabilityResult { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(result_ids, vec!["c_batch_1", "c_batch_2", "c_batch_3"]);

    h.kernel.shutdown();
    h.kernel.workers.drain().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_fault_isolation_keeps_daemon_and_workers_alive_and_emits_stream_error() -> TestResult
{
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-cli", TokenPolicy::data_only(cli_id));
    let (cli_session, mut cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src.clone())?;

    let worker_gate = Arc::new(Notify::new());
    h.oracle.push_step(
        "worker",
        ScriptedStep::Gated {
            release: Arc::clone(&worker_gate),
            turn: text_turn("bg_experiment_survived"),
        },
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::Unavailable,
            "503 upstream overloaded",
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let saw_bg = ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("bg_experiment_survived"))))
            });
            text_turn(&format!("daemon_alive_saw_bg={saw_bg}"))
        })),
    );

    let kernel_run = Arc::clone(&h.kernel);
    let run_handle = tokio::spawn(async move { kernel_run.run().await });

    let _bg_job = h
        .kernel
        .workers
        .dispatch(
            JobKind::SubTask {
                goal: "long experiment".to_owned(),
                model: None,
                budget: None,
            },
            Some(cli_src),
            None,
        )
        .await?;

    send_text_frame(&h, &cli_session, "m_fail", "trigger transient 503").await?;
    loop {
        tokio::task::yield_now().await;
        if h.telemetry
            .snapshot()
            .iter()
            .any(|e| matches!(e, TelemetryEntry::Trace { kind, .. } if kind == "engine.step_error"))
        {
            break;
        }
    }

    let err_frames = drain_channel(&mut cli_rx);
    assert!(err_frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::Error { code, retryable: true, .. },
            ..
        } if code == "oracle_unavailable"
    )));
    assert!(!run_handle.is_finished());
    assert_eq!(h.kernel.workers.active_jobs().len(), 1);

    worker_gate.notify_waiters();
    while !h.kernel.workers.active_jobs().is_empty() || !h.kernel.inbox.is_empty() {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;

    let recovery_frames = drain_channel(&mut cli_rx);
    assert!(recovery_frames.iter().any(|f| matches!(
        f,
        ServerFrame::Event { event }
            if matches!(&event.kind, EventKind::Assistant(t)
                if t.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "daemon_alive_saw_bg=true")))
    )));

    h.kernel.shutdown();
    assert_eq!(run_handle.await?, Ok(()));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overflow_self_healing_and_cancelled_ghost_prompt_suppression() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-cli", TokenPolicy::data_only(cli_id));
    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    // 1. Send a prompt and cancel it before any output -> must NOT reappear as a ghost prompt later.
    let started = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&started),
            reasoning_prefix: None,
            text_prefix: None,
            uncommitted_calls: Vec::new(),
            output_tokens: 0,
        },
    );
    send_text_frame(&h, &cli_session, "m_ghost", "GHOST_ESSAY_5000_WORDS").await?;
    let bg = Arc::clone(&h.kernel);
    let cancelled_turn = tokio::spawn(async move { bg.step().await });
    started.notified().await;
    h.kernel
        .gateway
        .handle_client_frame(&cli_session, ClientFrame::Cancel)
        .await?;
    assert_eq!(cancelled_turn.await??, None);

    // 2. Normal completed turn establishing historical group 0.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let has_ghost = ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("GHOST_ESSAY"))))
            });
            text_turn(&format!("ghost_present={has_ghost}"))
        })),
    );
    send_text_frame(&h, &cli_session, "m_ok_1", "OLDER_GROUP_TURN").await?;
    let ev1 = h.kernel.step().await?.ok_or("expected ev1")?;
    assert!(matches!(
        &ev1.kind,
        EventKind::Assistant(t) if t.parts == vec![Part::text("ghost_present=false")]
    ));

    // 3. Next turn hits ContextOverflow -> Kernel::step automatically sheds OLDER_GROUP_TURN and retries!
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt exceeds context window",
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let shed_old = !ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("OLDER_GROUP_TURN"))))
            });
            text_turn(&format!("overflow_recovered={shed_old}"))
        })),
    );
    send_text_frame(&h, &cli_session, "m_ok_2", "CURRENT_PROMPT").await?;
    let ev2 = h.kernel.step().await?.ok_or("expected ev2")?;
    assert!(matches!(
        &ev2.kind,
        EventKind::Assistant(t) if t.parts == vec![Part::text("overflow_recovered=true")]
    ));
    Ok(())
}
