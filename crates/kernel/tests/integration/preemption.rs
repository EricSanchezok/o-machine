// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-duplex `Urgent` preemption, partial `Usage` preservation, empty-prefix skip,
//! same-source coalescing, and cross-source stream/sync isolation.

use std::sync::Arc;

use kernel::KernelConfig;
use kernel::engine::TokenPolicy;
use kernel::telemetry::TelemetryEntry;
use proto::SourceId;
use proto::capability::CapabilityCall;
use proto::event::{EventKind, Source};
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
        .set_token("tok-cli", TokenPolicy::data_only(cli_id));
    h.kernel
        .gateway
        .set_token("tok-feishu", TokenPolicy::data_only(feishu_id.clone()));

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
        .set_token("tok-cli", TokenPolicy::data_only(cli_id.clone()));
    let (cli_session, mut cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    let feishu_id = SourceId::new("feishu:work")?;
    let feishu_src = Source::new(feishu_id.clone(), "im");
    h.kernel
        .gateway
        .set_token("tok-feishu", TokenPolicy::data_only(feishu_id));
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
