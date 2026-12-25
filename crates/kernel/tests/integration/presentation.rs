// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real tool dispatch, tape retention and model context across human and private messages.

use std::sync::Arc;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::gateway::TokenPolicy;
use kernel::signal::SignalRecv;
use kernel::store::{BlobStore, BotStore, EventStore, Timeline};
use proto::capability::CapabilityCall;
use proto::control::{BotSpawnRequest, EventAppendRequest, EventAppendRole};
use proto::event::{AssistantTurn, BlobData, EventKind, EventStream, Part, Priority, Source};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::{ControlRequest, DataClientFrame, DataServerFrame};
use proto::{BlobId, Map, Presentation, PresentationDocument, SourceId};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, call_turn, send_text_frame, text_turn};

async fn draft(
    h: &TestHarness,
    assets: Vec<BlobId>,
) -> Result<Presentation, Box<dyn std::error::Error>> {
    let document = PresentationDocument {
        version: 1,
        format: "json-render".into(),
        assets,
        content: Map::from_iter([("title".into(), json!("opaque document body"))]),
    };
    let blob_id = h.blobs.put(document.to_blob()?).await?;
    Ok(Presentation {
        version: document.version,
        format: document.format,
        blob_id,
    })
}

fn assert_compact_model_context(h: &TestHarness, reference: &Presentation) -> TestResult {
    let expected = reference.clone().into_part();
    let requests = h.oracle.recorded_requests();
    for model in ["bot", "foreground"] {
        assert!(
            requests
                .iter()
                .filter(|req| req.model == model)
                .any(|req| req.items.iter().any(|item| {
                    matches!(item, EventKind::User { .. })
                        && item.message_parts().contains(&expected)
                })),
            "missing compact reference for {model}"
        );
    }
    for req in &requests {
        assert!(!serde_json::to_string(&req.items)?.contains("opaque document body"));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_messages_forward_the_same_document_to_a_human_without_inlining_it() -> TestResult
{
    let h = TestHarness::new();
    let (session, _rx) = h.connect_channel("cli:report", "cli", "report-test")?;
    let reference = draft(&h, Vec::new()).await?;
    let id = &reference.blob_id;
    send_text_frame(&h, &session, "ask", "Check the costs").await?;
    let release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: None,
            release: Arc::clone(&release),
            turn: call_turn(
                "report",
                "talk",
                json!({
                    "to": "foreground", "text": "Checked the costs", "presentation": id,
                }),
            ),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Done")));
    h.oracle.push_step("foreground", ScriptedStep::turn(call_turn("assign", "spawn", json!({
        "name": "review", "role": "Check amounts", "text": "Review these costs", "presentation": id,
    }))));
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("Delegated")));
    h.kernel.step().await?;
    let bot_id = h
        .bots
        .list_roster(1)
        .await?
        .first()
        .ok_or("Bot missing")?
        .id
        .clone();

    release.notify_one();
    h.wait_until_bots_idle().await;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "reply",
            "send",
            json!({
                "target": "cli:report", "text": "The costs are correct", "presentation": id,
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("Reported")));
    h.kernel.step().await?;

    let channel = h
        .events
        .list_since(Timeline::Channel("cli:report"), 0, 8)
        .await?;
    assert_eq!(
        channel.len(),
        2,
        "only the explicit send can reach the channel"
    );
    let reply = channel.last().ok_or("missing reply")?;
    assert_eq!(
        reply.kind.message_parts(),
        &[
            Part::text("The costs are correct"),
            reference.clone().into_part()
        ]
    );
    assert_compact_model_context(&h, &reference)?;

    send_text_frame(&h, &session, "revise", "Check next month").await?;
    h.oracle.push_step("foreground", ScriptedStep::turn(call_turn("revise", "patch_bot", json!({
        "bot_id": bot_id, "role": "Audit amounts", "text": "Check next month", "presentation": id,
    }))));
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("Updated")));
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Checked again")));
    h.kernel.step().await?;
    h.wait_until_bots_idle().await;
    let bot = h.bots.get(&bot_id).await?.ok_or("lost Bot")?;
    assert_eq!(bot.role, "Audit amounts");
    let messages = h
        .events
        .list_since(Timeline::Bot(bot_id.as_str()), 0, 32)
        .await?;
    let tasks: Vec<_> = messages
        .iter()
        .filter(|ev| matches!(ev.kind, EventKind::User { .. }))
        .collect();
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        assert_eq!(
            Presentation::from_message(task.kind.message_parts())?.as_ref(),
            Some(&reference)
        );
    }
    Ok(())
}

#[tokio::test]
async fn only_declared_assets_survive_expiry_of_private_bot_work() -> TestResult {
    let mut config = TestHarness::default_config();
    config.ephemeral_blob_ttl = Duration::from_secs(10);
    let h = TestHarness::with_config(config);
    let asset = h
        .blobs
        .put(BlobData::new("image/png", None, b"logo".as_slice()))
        .await?;
    let file = h
        .blobs
        .put(BlobData::new("text/plain", None, b"scratch".as_slice()))
        .await?;
    let reference = draft(&h, vec![asset.clone()]).await?;
    let unused = draft(&h, Vec::new()).await?;
    let sender = BotSender::foreground();
    let bot = h
        .kernel
        .bots()
        .spawn(&sender, BotSpawnRequest::new("check", "Check the numbers"))
        .await?;
    let parts = vec![
        Part::text("Check"),
        Part::blob(file.clone(), "text/plain", None),
        reference.clone().into_part(),
    ];
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Done")));
    for expected in [true, false] {
        let created = h
            .kernel
            .bots()
            .talk(
                &sender,
                &bot.id,
                parts.clone(),
                Priority::Normal,
                Some("check".into()),
            )
            .await?;
        assert_eq!(created, expected);
        h.wait_until_bots_idle().await;
    }
    h.kernel.bots().close(&bot.id).await?;
    h.clock.advance_ms(60_000);
    h.kernel.sweep_expired_blobs().await?;
    assert!(h.blobs.head(&asset).await?.pinned);
    let retained = h.blobs.get(&reference.blob_id).await?;
    assert_eq!(
        PresentationDocument::from_blob(&retained)?.assets,
        vec![asset]
    );
    assert!(h.blobs.get(&file).await.is_err());
    assert!(h.blobs.get(&unused.blob_id).await.is_err());
    Ok(())
}

#[tokio::test]
async fn malformed_structured_input_cannot_create_a_bot_or_pin_a_partial_asset_set() -> TestResult {
    let h = TestHarness::new();
    let asset = h
        .blobs
        .put(BlobData::new("text/plain", None, b"existing".as_slice()))
        .await?;
    let missing = BlobId::from_content(b"never uploaded");
    let incomplete = draft(&h, vec![asset.clone(), missing]).await?;
    let valid = draft(&h, Vec::new()).await?;
    let wrong_format = Presentation {
        format: "other".into(),
        ..valid.clone()
    };
    let wrong_mime = Presentation {
        blob_id: asset.clone(),
        ..valid.clone()
    };
    let text = Part::text("Text");
    for parts in [
        vec![Part::text("  "), valid.clone().into_part()],
        vec![
            text.clone(),
            valid.clone().into_part(),
            valid.clone().into_part(),
        ],
        vec![text.clone(), wrong_format.into_part()],
        vec![text.clone(), wrong_mime.into_part()],
        vec![text, incomplete.clone().into_part()],
    ] {
        let req = BotSpawnRequest::new("invalid", "Should not exist").with_parts(parts);
        assert!(
            h.kernel
                .bots()
                .spawn(&BotSender::foreground(), req)
                .await
                .is_err()
        );
    }
    assert!(h.bots.list_roster(4).await?.is_empty());
    for id in [valid.blob_id, incomplete.blob_id, asset] {
        assert!(!h.blobs.head(&id).await?.pinned);
    }
    Ok(())
}

fn collect_capability_error_texts(
    events: &[proto::event::Event],
) -> std::collections::HashMap<String, String> {
    events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                is_error: true,
                parts,
                ..
            } => {
                let text = parts
                    .iter()
                    .filter_map(Part::as_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((call_id.clone(), text))
            }
            _ => None,
        })
        .collect()
}

async fn wait_for_pin_state(
    blobs: &dyn BlobStore,
    ids: &[BlobId],
    expected_pinned: bool,
) -> Result<bool, Box<dyn std::error::Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let mut all_match = true;
        for id in ids {
            if blobs.head(id).await?.pinned != expected_pinned {
                all_match = false;
                break;
            }
        }
        if all_match {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn invalid_tool_arguments_fail_before_delivery_or_configuration_changes() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_concurrency.max_concurrent_trajectories = 1;
    let h = TestHarness::with_config(cfg);
    let (session, _rx) = h.connect_channel("cli:review", "cli", "review-test")?;
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            BotSpawnRequest::new("idle", "Original"),
        )
        .await?;
    let valid = draft(&h, Vec::new()).await?;
    let missing_doc = BlobId::from_content(b"missing document blob");
    let missing_asset = BlobId::from_content(b"missing image");
    let incomplete = draft(&h, vec![missing_asset.clone()]).await?;
    let incomplete_id = &incomplete.blob_id;
    send_text_frame(&h, &session, "invalid", "Try invalid requests").await?;
    h.oracle.push_step("foreground", ScriptedStep::turn(AssistantTurn {
        parts: Vec::new(),
        reasoning: Vec::new(),
        calls: vec![
            CapabilityCall::new("blank", "send", json!({"target":"cli:review", "presentation":valid.blob_id})),
            CapabilityCall::new("missing_doc", "send", json!({"target":"cli:review", "text":"Check", "presentation":missing_doc})),
            CapabilityCall::new("create", "spawn", json!({"name":"bad","role":"invalid","text":"Check","presentation":incomplete_id})),
            CapabilityCall::new("patch", "patch_bot", json!({"bot_id":bot.id,"role":"Changed","text":"Review","presentation":incomplete_id})),
            CapabilityCall::new("talk", "talk", json!({"to":bot.id,"text":"Check again","presentation":incomplete_id})),
        ],
    }));
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("Stopped")));
    h.kernel.step().await?;
    let events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    let error_texts = collect_capability_error_texts(&events);
    assert_eq!(error_texts.len(), 5);

    let blank_err = error_texts.get("blank").ok_or("missing blank error")?;
    assert!(blank_err.contains("[invalid_argument]"), "{blank_err}");
    assert!(
        blank_err.contains("include non-empty 'text' describing the presentation"),
        "{blank_err}"
    );

    let missing_doc_err = error_texts
        .get("missing_doc")
        .ok_or("missing missing_doc error")?;
    assert!(missing_doc_err.contains("[not_found]"), "{missing_doc_err}");
    assert!(
        missing_doc_err.contains(missing_doc.as_str()),
        "{missing_doc_err}"
    );
    assert!(
        missing_doc_err.contains("omit the presentation and continue with plain text"),
        "{missing_doc_err}"
    );
    assert!(!missing_doc_err.contains("declared by presentation"));

    for call_id in ["create", "patch", "talk"] {
        let asset_err = error_texts.get(call_id).ok_or("missing asset error")?;
        assert!(asset_err.contains("[not_found]"), "{call_id}: {asset_err}");
        assert!(
            asset_err.contains(missing_asset.as_str())
                && asset_err.contains(incomplete_id.as_str())
                && asset_err.contains("declared by presentation")
                && asset_err.contains("omit the presentation and continue with plain text"),
            "{call_id}: {asset_err}"
        );
    }

    assert_eq!(h.bots.list_roster(4).await?.len(), 1);
    assert_eq!(
        h.bots.get(&bot.id).await?.ok_or("missing Bot")?.role,
        "Original"
    );
    assert!(
        h.events
            .list_since(Timeline::Bot(bot.id.as_str()), 0, 8)
            .await?
            .is_empty()
    );
    assert_eq!(
        h.events
            .list_since(Timeline::Channel("cli:review"), 0, 8)
            .await?
            .len(),
        1
    );
    assert!(!h.blobs.head(incomplete_id).await?.pinned);
    Ok(())
}

#[tokio::test]
async fn a_retried_channel_key_keeps_only_the_original_presentation() -> TestResult {
    let h = TestHarness::new();
    let original = draft(&h, Vec::new()).await?;
    let asset = h
        .blobs
        .put(BlobData::new("image/png", None, b"second".as_slice()))
        .await?;
    let replacement = draft(&h, vec![asset.clone()]).await?;
    let source = proto::event::Source::new(proto::SourceId::new("cli:retry")?, "cli");
    for reference in [&original, &replacement] {
        let mut parts = vec![Part::text("Summary"), reference.clone().into_part()];
        if reference == &replacement {
            parts.push(Part::blob(asset.clone(), "image/png", None));
        }
        let outcome = h
            .kernel
            .gateway()
            .submit_trigger(
                Priority::High,
                source.clone(),
                parts,
                None,
                Some("unique-request".into()),
            )
            .await?;
        assert_eq!(
            Presentation::from_message(outcome.event().kind.message_parts())?.as_ref(),
            Some(&original)
        );
    }
    assert!(h.blobs.head(&original.blob_id).await?.pinned);
    assert!(!h.blobs.head(&replacement.blob_id).await?.pinned);
    assert!(!h.blobs.head(&asset).await?.pinned);
    Ok(())
}

#[tokio::test]
async fn a_busy_bot_does_not_lose_an_accepted_presentation_to_the_sweeper() -> TestResult {
    let mut config = TestHarness::default_config();
    config.ephemeral_blob_ttl = Duration::from_secs(10);
    let h = TestHarness::with_config(config);
    let sender = BotSender::foreground();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&started)),
            release: Arc::clone(&release),
            turn: text_turn("First answer"),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Second answer")));
    let task =
        BotSpawnRequest::new("busy", "Check reports").with_parts(vec![Part::text("First report")]);
    let bot = h.kernel.bots().spawn(&sender, task).await?;
    tokio::time::timeout(Duration::from_secs(5), started.notified()).await?;
    let asset = h
        .blobs
        .put(BlobData::new("text/plain", None, b"needed".as_slice()))
        .await?;
    let reference = draft(&h, vec![asset.clone()]).await?;
    let parts = vec![Part::text("Second report"), reference.clone().into_part()];
    h.kernel
        .bots()
        .talk(&sender, &bot.id, parts, Priority::Normal, None)
        .await?;
    h.clock.advance_ms(60_000);
    h.kernel.sweep_expired_blobs().await?;
    release.notify_one();
    h.wait_until_bots_idle().await;
    assert!(h.blobs.head(&asset).await?.pinned);
    let record = h.bots.get(&bot.id).await?.ok_or("lost Bot")?;
    assert_eq!(
        Presentation::from_message(&record.anchor.ok_or("lost anchor")?.parts)?,
        Some(reference)
    );
    Ok(())
}

#[tokio::test]
async fn in_process_data_sessions_also_receive_text_on_live_delivery_and_sync() -> TestResult {
    let h = TestHarness::new();
    let gateway = h.kernel.gateway();
    let (session, mut frames) = h.connect_channel("cli:embedded", "cli", "embedded")?;
    let reference = draft(&h, Vec::new()).await?;
    let outcome = gateway
        .submit_trigger(
            Priority::Normal,
            session.source().clone(),
            vec![Part::text("Details"), reference.clone().into_part()],
            None,
            None,
        )
        .await?;
    let DataServerFrame::Event { event } = frames.try_recv()? else {
        return Err("missing live event".into());
    };
    assert_eq!(event.kind.message_parts(), &[Part::text("Details")]);
    assert_eq!(event.id, outcome.event().id);
    assert_eq!(
        Presentation::from_message(outcome.event().kind.message_parts())?,
        Some(reference)
    );
    gateway
        .handle_data_frame(
            &session,
            DataClientFrame::Sync {
                since_id: 0,
                limit: 5,
            },
        )
        .await?;
    let DataServerFrame::Sync { events, .. } = frames.try_recv()? else {
        return Err("missing sync".into());
    };
    assert_eq!(events, [event]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bot_can_forward_a_presentation_to_a_peer_without_speaking_to_the_user() -> TestResult {
    let h = TestHarness::new();
    let sender = BotSender::foreground();
    let peer = h
        .kernel
        .bots()
        .spawn(&sender, BotSpawnRequest::new("editor", "Review"))
        .await?;
    let reference = draft(&h, Vec::new()).await?;
    h.oracle.push_step("bot", ScriptedStep::turn(call_turn("review", "talk", json!({
        "to": format!("bot:{}", peer.id), "text": "Check the chart", "presentation": reference.blob_id,
    }))));
    for _ in 0..2 {
        h.oracle
            .push_step("bot", ScriptedStep::turn(text_turn("Done")));
    }
    let request = BotSpawnRequest::new("author", "Prepare a report").with_parts(vec![
        Part::text("Send to the editor"),
        reference.clone().into_part(),
    ]);
    let author = h.kernel.bots().spawn(&sender, request).await?;
    h.wait_until_bots_idle().await;
    let events = h
        .events
        .list_since(Timeline::Bot(peer.id.as_str()), 0, 4)
        .await?;
    let [task, _answer] = events.as_slice() else {
        return Err("expected exactly one peer task and one answer".into());
    };
    let EventKind::User { parts } = &task.kind else {
        return Err("expected a peer message".into());
    };
    assert_eq!(
        parts,
        &[
            Part::text(format!(
                "[from: bot:{} (author)]\nCheck the chart",
                author.id
            )),
            reference.into_part()
        ]
    );
    assert!(h.kernel.foreground_inbox().is_empty());
    assert!(
        h.events
            .list_since(Timeline::Foreground, 0, 1)
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn embedded_signal_streams_project_per_session_and_retain_formats_across_resubscribe()
-> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let source_id = SourceId::new("cli:sig-embedded")?;
    gw.set_memory_token("tok-sig-full", TokenPolicy::full(source_id.clone()))?;

    let filter = SignalFilter::topics([SignalTopic::Events]);
    let (legacy_session, mut legacy_sub) = gw.open_signal_stream("tok-sig-full", filter.clone())?;
    let (rich_session, mut rich_sub) =
        gw.open_signal_stream_with_formats("tok-sig-full", filter.clone(), "json-render".parse()?)?;
    let mut internal_sub = h.kernel.signals().subscribe(filter.clone());

    let reference = draft(&h, Vec::new()).await?;
    let parts = vec![Part::text("Signal summary"), reference.clone().into_part()];
    let append = |key: &str| EventAppendRequest {
        timeline: format!("channel:{source_id}"),
        role: EventAppendRole::Assistant,
        parts: parts.clone(),
        source_kind: None,
        source_id: None,
        interrupted: false,
        idempotency_key: Some(key.to_owned()),
        reply_to: None,
        meta: Map::new(),
    };

    gw.append_event(
        EventStream::Channel(source_id.clone()),
        append("first"),
        Source::new(source_id.clone(), "cli"),
        &kernel::CancelToken::new(),
    )
    .await?;

    // `try_recv()` must apply the same projection contract as `recv()`.
    let extract_parts = |recv: SignalRecv| -> Result<Vec<Part>, Box<dyn std::error::Error>> {
        let SignalRecv::Signal(sig) = recv else {
            return Err("expected SignalRecv::Signal".into());
        };
        let Signal::EventAppended { event, .. } = sig.as_ref() else {
            return Err("expected Signal::EventAppended".into());
        };
        Ok(event.kind.message_parts().to_vec())
    };
    assert_eq!(
        extract_parts(legacy_sub.try_recv().ok_or("missing legacy signal")?)?,
        vec![Part::text("Signal summary")]
    );
    assert_eq!(
        extract_parts(rich_sub.try_recv().ok_or("missing rich signal")?)?,
        parts
    );
    assert_eq!(
        extract_parts(internal_sub.try_recv().ok_or("missing internal signal")?)?,
        parts
    );

    // `SignalSession::resubscribe` retains negotiated formats; direct `resubscribe_signals`
    // defaults to legacy text-only.
    let mut legacy_resub = legacy_session.resubscribe(filter.clone())?;
    let mut rich_resub = rich_session.resubscribe(filter.clone())?;
    let mut direct_resub = gw.resubscribe_signals(&source_id, filter)?;

    gw.append_event(
        EventStream::Channel(source_id.clone()),
        append("second"),
        Source::new(source_id.clone(), "cli"),
        &kernel::CancelToken::new(),
    )
    .await?;

    assert_eq!(
        extract_parts(tokio::time::timeout(Duration::from_secs(10), legacy_resub.recv()).await?)?,
        vec![Part::text("Signal summary")]
    );
    assert_eq!(
        extract_parts(tokio::time::timeout(Duration::from_secs(10), rich_resub.recv()).await?)?,
        parts
    );
    assert_eq!(
        extract_parts(tokio::time::timeout(Duration::from_secs(10), direct_resub.recv()).await?)?,
        vec![Part::text("Signal summary")]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_compaction_preserves_presentation_in_task_anchor_without_inlining_document()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.ephemeral_blob_ttl = Duration::from_secs(10);
    cfg.bot.compaction_watermark_pct = 75;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);

    let asset = h
        .blobs
        .put(BlobData::new("image/png", None, b"chart-img".as_slice()))
        .await?;
    let reference = draft(&h, vec![asset.clone()]).await?;

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("s1", "query_bots", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(call_turn("s2", "query_bots", json!({})), 820),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::turn(text_turn("Compacted earlier inspection steps.")),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(text_turn("Analysis complete after compaction.")),
    );

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            BotSpawnRequest::new("analyst", "Analyze reports").with_parts(vec![
                Part::text("Analyze the attached quarterly presentation"),
                reference.clone().into_part(),
            ]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let record = h.bots.get(&bot.id).await?.ok_or("missing bot record")?;
    let anchor = record.anchor.ok_or("missing anchor")?;
    assert!(record.compacted_through_id >= anchor.event_id);
    assert_eq!(
        Presentation::from_message(&anchor.parts)?,
        Some(reference.clone())
    );

    let bot_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "bot" && !r.is_generate)
        .collect();
    assert_eq!(bot_reqs.len(), 3);
    assert_eq!(bot_reqs[0].system, bot_reqs[2].system);
    let EventKind::User { parts: anchor_item } = &bot_reqs[2].items[1] else {
        return Err("expected <task_anchor> user item after compaction".into());
    };
    let anchor_text = anchor_item
        .iter()
        .filter_map(Part::as_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(anchor_text.contains("<task_anchor>"), "{anchor_text}");
    assert!(
        anchor_text.contains("Analyze the attached quarterly presentation"),
        "{anchor_text}"
    );
    assert_eq!(
        Presentation::from_message(anchor_item)?,
        Some(reference.clone())
    );
    assert!(!serde_json::to_string(&bot_reqs[2].items)?.contains("opaque document body"));

    h.clock.advance_ms(60_000);
    h.kernel.sweep_expired_blobs().await?;
    assert!(h.blobs.head(&reference.blob_id).await?.pinned);
    assert!(h.blobs.head(&asset).await?.pinned);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn speculative_deferrable_send_recovers_when_presentation_expires_before_flush() -> TestResult
{
    let mut cfg = TestHarness::default_config();
    cfg.ephemeral_blob_ttl = Duration::from_secs(10);
    cfg.foreground_concurrency.max_concurrent_trajectories = 4;
    let h = TestHarness::with_config(cfg);
    let (session, _rx) = h.connect_channel("cli:spec", "cli", "spec-test")?;

    let asset = h
        .blobs
        .put(BlobData::new(
            "image/png",
            None,
            b"ephemeral-img".as_slice(),
        ))
        .await?;
    let reference = draft(&h, vec![asset.clone()]).await?;

    let step2_started = Arc::new(Notify::new());
    let step2_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "staged_send",
            "send",
            json!({
                "target": "cli:spec",
                "text": "Quarterly chart",
                "presentation": reference.blob_id,
            }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&step2_started)),
            release: Arc::clone(&step2_release),
            turn: text_turn("Queued chart delivery."),
        },
    );
    // Recovery turn after speculative `send` fails during leased flush.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "fallback_send",
            "send",
            json!({
                "target": "cli:spec",
                "text": "Quarterly summary (plain text fallback)",
            }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("Delivered plain-text fallback.")),
    );

    send_text_frame(&h, &session, "ask-spec", "Send the quarterly chart").await?;
    let kernel = Arc::clone(&h.kernel);
    let step_task = tokio::spawn(async move { kernel.step().await });

    // Wait until speculative step 2 starts (step 1's `send` is staged in `B_u`, not flushed yet).
    tokio::time::timeout(Duration::from_secs(5), step2_started.notified()).await?;
    // Expire the unpinned presentation + asset before flush runs.
    h.clock.advance_ms(60_000);
    h.kernel.sweep_expired_blobs().await?;
    assert!(h.blobs.head(&reference.blob_id).await.is_err());

    step2_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), step_task).await???;

    // Verify recovery turn received `<action_flush_report>` with our actionable diagnostic.
    let flush_report = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|req| req.model == "foreground")
        .flat_map(|req| req.items)
        .find_map(|item| match item {
            EventKind::User { parts } => {
                let text = parts
                    .iter()
                    .filter_map(Part::as_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                text.contains("<action_flush_report>").then_some(text)
            }
            _ => None,
        })
        .ok_or("missing <action_flush_report> after expired presentation flush")?;
    assert!(flush_report.contains("FAILED"), "{flush_report}");
    assert!(
        flush_report.contains(reference.blob_id.as_str()),
        "{flush_report}"
    );
    assert!(
        flush_report.contains("omit the presentation and continue with plain text"),
        "{flush_report}"
    );

    let channel = h
        .events
        .list_since(Timeline::Channel("cli:spec"), 0, 8)
        .await?;
    assert_eq!(channel.len(), 2);
    assert_eq!(
        channel[1].kind.message_parts(),
        &[Part::text("Quarterly summary (plain text fallback)")]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_inbox_presentation_unpins_without_restart() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.ephemeral_blob_ttl = Duration::from_secs(10);
    let h = TestHarness::with_config(cfg);

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("s1", "query_bots", json!({}))),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Initial reply")));
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            BotSpawnRequest::new("busy-compact", "Hold compaction slot")
                .with_parts(vec![Part::text("First task")]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    // Hold `BotSlot::Compacting` open via `timeline.compact` so a concurrent `talk` parks in
    // `activate_or_enqueue` *after* `InboxPresentation::reserve` has pinned presentation + asset.
    h.kernel.gateway().set_memory_token(
        "tok-compact",
        TokenPolicy::full(SourceId::new("cli:compact")?),
    )?;
    let compact_started = Arc::new(Notify::new());
    let compact_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&compact_started)),
            release: Arc::clone(&compact_release),
            turn: text_turn("Compacted summary"),
        },
    );
    let gw_for_compact = Arc::clone(h.kernel.gateway());
    let bot_tl = format!("bot:{}", bot.id);
    let compact_task = tokio::spawn(async move {
        gw_for_compact
            .handle_control(
                "tok-compact",
                ControlRequest {
                    op: "timeline.compact".to_owned(),
                    payload: json!({ "timeline": bot_tl, "keep_recent": 1 }),
                    parent_call_id: None,
                    parent_signal_id: None,
                },
                &kernel::CancelToken::new(),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), compact_started.notified()).await?;

    let asset = h
        .blobs
        .put(BlobData::new("image/png", None, b"cancel-asset".as_slice()))
        .await?;
    let reference = draft(&h, vec![asset.clone()]).await?;

    let bots_for_talk = Arc::clone(h.kernel.bots());
    let bot_id_for_talk = bot.id.clone();
    let talk_parts = vec![
        Part::text("Cancel me mid-enqueue"),
        reference.clone().into_part(),
    ];
    let talk_task = tokio::spawn(async move {
        bots_for_talk
            .talk(
                &BotSender::foreground(),
                &bot_id_for_talk,
                talk_parts,
                Priority::Normal,
                None,
            )
            .await
    });

    let watched = [reference.blob_id.clone(), asset.clone()];
    assert!(
        wait_for_pin_state(h.blobs.as_ref(), &watched, true).await?,
        "InboxPresentation should have pinned before parking"
    );

    // Cancel `talk` mid-await; `InboxPresentation::drop` must spawn best-effort unpin.
    talk_task.abort();
    let _ = talk_task.await;
    assert!(
        wait_for_pin_state(h.blobs.as_ref(), &watched, false).await?,
        "dropped InboxPresentation must release its short-lived pin without restart"
    );

    compact_release.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), compact_task).await?;

    h.clock.advance_ms(60_000);
    h.kernel.sweep_expired_blobs().await?;
    assert!(h.blobs.head(&reference.blob_id).await.is_err());
    assert!(h.blobs.head(&asset).await.is_err());
    Ok(())
}
