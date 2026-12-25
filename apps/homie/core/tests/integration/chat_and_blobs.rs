// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::sync::Arc;

use o_machine_homie_core::HomieError;
use o_machine_homie_core::contract::{
    AvatarCueKind, AvatarIntent, AvatarPhase, BlobDownloadInput, BlobOpenNativeInput,
    BlobPresignInput, BlobReadTextInput, BlobStageUploadsInput, BlobUploadStage, ChatDeliveryState,
    ChatHistoryInput, ChatMessageRole, ChatPart, ChatSearchInput, HomieEvent, SendMessageInput,
    SettingsPatchInput,
};
use proto::event::BlobData;
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    HomieTestRig, ScriptedStep, call_turn, drain_buffered_events, stage_and_wait_ready, text_turn,
    timeout_op, wait_for_event, wait_for_event_or_live,
};

/// Minimal valid 1x1 PNG header so `infer` detects `image/png`.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE,
];

fn assert_uploaded_png_attachment(parts: &[ChatPart]) -> TestResult {
    let attachment = parts.iter().find_map(|p| match p {
        ChatPart::Attachment {
            blob_id,
            mime,
            name,
            presigned_url,
        } => Some((blob_id, mime, name, presigned_url)),
        ChatPart::Text { .. } | ChatPart::Presentation { .. } => None,
    });
    let (blob_id, mime, name, presigned_url) =
        attachment.ok_or("expected uploaded PNG attachment part")?;
    assert!(blob_id.starts_with("sha256:"));
    assert_eq!(mime, "image/png");
    assert_eq!(name.as_deref(), Some("sketch.png"));
    let url = presigned_url
        .as_deref()
        .ok_or("expected presigned URL to be hydrated")?;
    assert!(url.contains("?ticket="), "unexpected presigned url: {url}");
    Ok(())
}

#[tokio::test]
async fn send_multimodal_dedups_ack_presigns_blob_streams_and_searches() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut rx) = rig.pair_fresh_homie("chat-mac").await?;

    let source_id = runtime.machine_snapshot().machines[0].source_id.clone();

    // Script Foreground: stream reasoning + text, call flat `send` (ADR 0032), then stop.
    rig.oracle.push(ScriptedStep::streaming(
        vec!["inspecting image..."],
        vec!["preparing reply..."],
        call_turn(
            "call-send-1",
            "send",
            json!({
                "target": source_id,
                "text": "Hello from your companion needle-77!"
            }),
        ),
    ));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let png_path = dir.path().join("sketch.png");
    fs::write(&png_path, TINY_PNG)?;
    runtime.approve_attachment_paths([png_path.clone()]);
    let upload_ids =
        stage_and_wait_ready(&runtime, &mut rx, vec![png_path.display().to_string()]).await?;

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "Look at this sketch".to_owned(),
            upload_ids,
            urgent: false,
            reply_to: None,
        })
        .await?;
    assert!(
        runtime.blob_upload_snapshot().is_empty(),
        "sent upload_ids must be consumed from staging"
    );

    // Wait until the assistant reply arrives AND the Foreground turn finishes streaming.
    let reply_settled = |snap: &o_machine_homie_core::contract::ChatSnapshot| {
        snap.activity.active_count == 0
            && snap
                .messages
                .iter()
                .any(|m| m.role == ChatMessageRole::Assistant)
    };
    wait_for_event_or_live(
        &mut rx,
        "assistant ChatChanged and turn end",
        || reply_settled(&runtime.chat_snapshot()).then_some(()),
        |ev| matches!(ev, HomieEvent::ChatChanged(ref snap) if reply_settled(snap)).then_some(()),
    )
    .await?;

    let chat = runtime.chat_snapshot();
    // Deduplication check: exactly 1 User message + 1 Assistant message (no duplicate pending copy).
    let user_msgs: Vec<_> = chat
        .messages
        .iter()
        .filter(|m| m.role == ChatMessageRole::User)
        .collect();
    assert_eq!(
        user_msgs.len(),
        1,
        "optimistic send must deduplicate cleanly"
    );
    assert!(!user_msgs[0].pending);
    assert!(user_msgs[0].event_id.is_some());
    assert_eq!(user_msgs[0].delivery, ChatDeliveryState::Settled);

    assert_uploaded_png_attachment(&user_msgs[0].parts)?;

    // Verify incoming assistant message raised a PetBubble stack entry and incremented unread_count.
    let avatar = runtime.avatar_snapshot();
    assert_eq!(avatar.unread_count, 1);
    assert_eq!(avatar.bubbles.len(), 1);
    assert!(avatar.bubbles[0].text.contains("needle-77"));

    // Dismissing the bubble by ID removes that entry, clears unread_count, and transitions back to Idle.
    let top_id = avatar.bubbles[0].id.clone();
    let dismissed = runtime.dismiss_bubble(Some(&top_id));
    assert_eq!(dismissed.unread_count, 0);
    assert!(dismissed.bubbles.is_empty());
    assert_eq!(dismissed.phase, AvatarPhase::Idle);

    // Verify channel search & history pagination RPCs work end-to-end.
    let search = runtime
        .search_history(&ChatSearchInput {
            query: "needle-77".to_owned(),
            limit: Some(10),
        })
        .await?;
    assert_eq!(search.matches.len(), 1);

    let history = runtime
        .load_history(&ChatHistoryInput {
            before_id: None,
            limit: Some(20),
        })
        .await?;
    assert!(history.messages.len() >= 2);

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancel_turn_aborts_in_flight_foreground_oracle() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("cancel-mac").await?;

    let started = Arc::new(Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started),
    });

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "start a long turn".to_owned(),
            upload_ids: Vec::new(),
            urgent: false,
            reply_to: None,
        })
        .await?;

    timeout_op("oracle start", started.notified()).await?;
    // Ensure Homie has received `TrajectoryBound` before cancelling so the local cancel records
    // the active turn ID and ignores any late in-flight `StreamFrame::Reasoning` deltas.
    let is_processing = |snap: &o_machine_homie_core::contract::ChatSnapshot| {
        snap.messages
            .iter()
            .any(|m| matches!(m.delivery, ChatDeliveryState::Processing { .. }))
    };
    wait_for_event_or_live(
        &mut rx,
        "turn bound before cancel",
        || is_processing(&runtime.chat_snapshot()).then_some(()),
        |ev| matches!(ev, HomieEvent::ChatChanged(ref snap) if is_processing(snap)).then_some(()),
    )
    .await?;

    runtime.cancel_turn(None).await?;
    timeout_op("oracle cancel", rig.oracle.cancelled.notified()).await?;

    wait_for_event_or_live(
        &mut rx,
        "ChatChanged(active_count == 0) after cancel",
        || (runtime.chat_snapshot().activity.active_count == 0).then_some(()),
        |ev| {
            matches!(ev, HomieEvent::ChatChanged(snap) if snap.activity.active_count == 0)
                .then_some(())
        },
    )
    .await?;
    assert_eq!(runtime.chat_snapshot().activity.active_count, 0);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn new_send_clears_stale_bubble_and_text_deltas_dedup_chat_and_avatar_events() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("stream-mac").await?;
    let source_id = runtime.machine_snapshot().machines[0].source_id.clone();

    // Turn 1: deliver a committed assistant reply so a PetBubble is visible.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "call-send-t1",
        "send",
        json!({
            "target": source_id,
            "text": "First reply bubble"
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "turn 1".to_owned(),
            upload_ids: Vec::new(),
            urgent: false,
            reply_to: None,
        })
        .await?;

    wait_for_turn_one_settled(&runtime, &mut rx).await?;
    drain_buffered_events(&mut rx);

    let prev_cue_id = runtime.avatar_snapshot().cue.map_or(0, |c| c.id);
    let first_user_id = runtime
        .chat_snapshot()
        .messages
        .iter()
        .find(|m| m.role == ChatMessageRole::User)
        .and_then(|m| m.event_id)
        .ok_or("missing turn 1 user event_id")?;
    assert!(
        runtime
            .avatar_snapshot()
            .bubbles
            .first()
            .is_some_and(|b| b.text == "First reply bubble")
    );

    // Turn 2: reply explicitly to Turn 1's user message, stream 20 consecutive text deltas
    // behind a gate so we assert synchronous stale-bubble clearing before streaming begins.
    let turn2_gate = Arc::new(Notify::new());
    rig.oracle.push(ScriptedStep::streaming_gated(
        Vec::new(),
        vec![
            "d0", "d1", "d2", "d3", "d4", "d5", "d6", "d7", "d8", "d9", "d10", "d11", "d12", "d13",
            "d14", "d15", "d16", "d17", "d18", "d19",
        ],
        call_turn(
            "call-send-t2",
            "send",
            json!({
                "target": source_id,
                "text": "Second reply bubble",
                "reply_to": first_user_id
            }),
        ),
        Arc::clone(&turn2_gate),
    ));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let sent_snap = runtime
        .send_message(&SendMessageInput {
            text: "turn 2".to_owned(),
            upload_ids: Vec::new(),
            urgent: false,
            reply_to: Some(first_user_id),
        })
        .await?;

    // Stale bubble stack from Turn 1 clears immediately and optimistic thinking activates at t = 0ms.
    assert_eq!(sent_snap.activity.active_count, 1);
    assert!(runtime.avatar_snapshot().bubbles.is_empty());
    turn2_gate.notify_one();

    let (thinking_avatar_events, chat_events_during_turn2, saw_celebrate) =
        drain_turn_two_events(&mut rx, prev_cue_id).await?;

    // Pure-IM chat suppresses raw text delta floods so neither AvatarChanged nor ChatChanged thrash.
    assert!(
        thinking_avatar_events <= 4,
        "redundant AvatarChanged emitted on thinking deltas ({thinking_avatar_events})"
    );
    assert!(
        chat_events_during_turn2 < 10,
        "pure-IM mode must suppress token-delta ChatChanged floods ({chat_events_during_turn2})"
    );

    let snap = runtime.chat_snapshot();
    let second_reply = snap
        .messages
        .iter()
        .rev()
        .find(|m| m.role == ChatMessageRole::Assistant)
        .ok_or("missing second assistant reply")?;
    assert_eq!(second_reply.reply_to, Some(first_user_id));

    let top_bubble = runtime
        .avatar_snapshot()
        .bubbles
        .first()
        .cloned()
        .ok_or("missing second bubble")?;
    assert_eq!(top_bubble.text, "Second reply bubble");
    assert_eq!(top_bubble.reply_preview.as_deref(), Some("turn 1"));
    if !saw_celebrate {
        wait_for_idle_celebrate(&mut rx, prev_cue_id).await?;
    }

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn panel_bubble_suppression_preserves_animations_and_uploads_utf8_docx() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut rx) = rig.pair_fresh_homie("panel-mac").await?;
    let source_id = runtime.machine_snapshot().machines[0].source_id.clone();

    // Deliver one normal reply first so a bubble is populated, then activate Panel chat suppression.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "call-send-initial",
        "send",
        json!({ "target": source_id, "text": "Initial bubble before Panel opens" }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));
    let _ = runtime
        .send_message(&SendMessageInput {
            text: "before panel".to_owned(),
            upload_ids: Vec::new(),
            urgent: false,
            reply_to: None,
        })
        .await?;
    wait_for_turn_one_settled(&runtime, &mut rx).await?;
    assert!(!runtime.avatar_snapshot().bubbles.is_empty());

    // Activating Panel chat clears existing bubbles immediately and suppresses new ones while
    // preserving live BoopFace animations and lossless UTF-8 attachment uploads.
    runtime.set_bubble_suppressed(true);
    assert!(runtime.avatar_snapshot().bubbles.is_empty());
    assert_eq!(runtime.avatar_snapshot().unread_count, 0);
    // Drain any pre-suppression Turn 1 events still buffered in `rx` before asserting Turn 2.
    drain_buffered_events(&mut rx);

    let utf8_file = dir.path().join("中文报告.docx");
    std::fs::write(&utf8_file, b"PK\x03\x04\x14\x00\x00\x00\x00\x00test-docx")?;
    runtime.approve_attachment_paths([utf8_file.clone()]);
    let upload_ids =
        stage_and_wait_ready(&runtime, &mut rx, vec![utf8_file.display().to_string()]).await?;
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "call-send-suppressed",
        "send",
        json!({ "target": source_id, "text": "Panel reply stays off pet-bubble" }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "panel chat with utf8 docx".to_owned(),
            upload_ids,
            urgent: false,
            reply_to: None,
        })
        .await?;

    let saw_thinking_animation = drain_suppressed_turn_two(&runtime, &mut rx).await?;
    assert!(saw_thinking_animation);
    let final_snap = runtime.chat_snapshot();
    assert!(final_snap.messages.iter().any(|m| {
        m.parts.iter().any(|p| {
            matches!(
                p,
                ChatPart::Attachment { name, mime, .. }
                    if name.as_deref() == Some("中文报告.docx")
                        && mime == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            )
        })
    }));

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn staged_upload_checks_paths_send_gate_and_cancellation() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut rx) = rig.pair_fresh_homie("staged-upload-mac").await?;

    // 1. Unapproved local filesystem path must be rejected immediately without echoing the path.
    let secret_file = dir.path().join("id_ed25519_private_key");
    fs::write(&secret_file, b"super-secret-material")?;
    let err = runtime
        .stage_blob_uploads(&BlobStageUploadsInput {
            session: None,
            paths: vec![secret_file.display().to_string()],
        })
        .await
        .err()
        .ok_or("expected unapproved attachment path to be rejected")?;
    match err {
        HomieError::InvalidArgument(msg) => {
            assert!(
                !msg.contains("id_ed25519_private_key"),
                "error message must not echo unapproved filesystem paths: {msg}"
            );
        }
        other => return Err(format!("expected InvalidArgument, got {other:?}").into()),
    }

    // 2. Sending with an unknown/expired upload_id is rejected by Rust's strict send gate.
    let missing_err = runtime
        .send_message(&SendMessageInput {
            text: String::new(),
            upload_ids: vec!["upl_9999".to_owned()],
            urgent: false,
            reply_to: None,
        })
        .await
        .err()
        .ok_or("expected missing upload_id to be rejected")?;
    assert!(matches!(missing_err, HomieError::InvalidArgument(_)));

    // 3. Approved file stages, reaches Ready with presigned URL, and cancels cleanly on remove.
    let ok_file = dir.path().join("notes.txt");
    fs::write(&ok_file, b"hello staged upload")?;
    runtime.approve_attachment_paths([ok_file.clone()]);
    let ids = stage_and_wait_ready(&runtime, &mut rx, vec![ok_file.display().to_string()]).await?;
    assert_eq!(ids.len(), 1);
    let snap = runtime.blob_upload_snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].stage, BlobUploadStage::Ready);
    assert_eq!(snap[0].session, runtime.machine_snapshot().session);
    assert!(runtime.retry_blob_upload(&ids[0]).is_err());
    assert_eq!(runtime.blob_upload_snapshot(), snap);
    assert!((snap[0].progress - 1.0).abs() < f32::EPSILON);
    assert!(
        snap[0]
            .blob_id
            .as_deref()
            .is_some_and(|s| s.starts_with("sha256:"))
    );
    assert!(snap[0].presigned_url.is_some());

    runtime.cancel_blob_upload(&ids[0]);
    assert!(runtime.blob_upload_snapshot().is_empty());

    // 4. A path removed before validation never enters the queue.
    let retry_file = dir.path().join("retry-demo.txt");
    fs::write(&retry_file, b"retry payload")?;
    runtime.approve_attachment_paths([retry_file.clone()]);
    fs::remove_file(&retry_file)?;
    let staged_missing = runtime
        .stage_blob_uploads(&BlobStageUploadsInput {
            session: None,
            paths: vec![retry_file.display().to_string()],
        })
        .await;
    // Canonicalize rejects deleted file safely before staging.
    assert!(matches!(
        staged_missing,
        Err(HomieError::InvalidArgument(_))
    ));

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn retry_keeps_the_failed_upload_id_and_reads_the_current_file_size() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut rx) = rig.pair_fresh_homie("retry-upload").await?;
    let retry_file = dir.path().join("retry-demo.txt");
    fs::File::create(&retry_file)?
        .set_len(u64::try_from(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)? + 1)?;
    runtime.approve_attachment_paths([retry_file.clone()]);
    let failed = runtime
        .stage_blob_uploads(&BlobStageUploadsInput {
            session: runtime.machine_snapshot().session,
            paths: vec![retry_file.display().to_string()],
        })
        .await?;
    assert_eq!(failed[0].stage, BlobUploadStage::Failed);
    assert_eq!(failed[0].session, None);
    let restored = b"retry payload restored";
    fs::write(&retry_file, restored)?;
    let retried = runtime.retry_blob_upload(&failed[0].upload_id)?;
    assert_eq!(retried.upload_id, failed[0].upload_id);
    assert_eq!(retried.stage, BlobUploadStage::Preparing);
    assert!(runtime.retry_blob_upload(&retried.upload_id).is_err());
    let is_retried_ready = |items: &[o_machine_homie_core::contract::BlobUploadItem]| {
        items
            .iter()
            .any(|it| it.upload_id == retried.upload_id && it.stage == BlobUploadStage::Ready)
    };
    wait_for_event_or_live(
        &mut rx,
        "retried upload ready",
        || is_retried_ready(&runtime.blob_upload_snapshot()).then_some(()),
        |ev| {
            matches!(ev, HomieEvent::BlobUploadsChanged(ref items) if is_retried_ready(items))
                .then_some(())
        },
    )
    .await?;
    let ready = runtime.blob_upload_snapshot();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].original_bytes, u64::try_from(restored.len())?);
    assert_eq!(ready[0].uploaded_bytes, Some(ready[0].original_bytes));
    assert_eq!(ready[0].session, runtime.machine_snapshot().session);

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn blob_presign_mints_caches_refreshes_and_rejects_malformed_id() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("ext-blob-mac").await?;

    let admin = rig.admin_client()?;
    let receipt = admin
        .blobs()
        .upload(BlobData::new(
            "image/png",
            Some("sense_frame.png".to_owned()),
            TINY_PNG.to_vec(),
        ))
        .await?;

    let first = runtime
        .presign_blob(&BlobPresignInput {
            session: None,
            previous_local_handle: None,
            blob_id: receipt.id.as_str().to_owned(),
            force_refresh: false,
        })
        .await?;
    assert_eq!(first.blob_id, receipt.id.as_str());
    assert!(
        first.presigned_url.starts_with(&rig.base_url),
        "expected full server origin in presigned URL: {}",
        first.presigned_url
    );
    assert!(
        first.presigned_url.contains("?ticket="),
        "expected short-lived ticket query parameter: {}",
        first.presigned_url
    );
    assert!(first.expires_at_ms > 0);

    // Without `force_refresh`, cache returns the same live presigned URL without re-minting.
    let cached = runtime
        .presign_blob(&BlobPresignInput {
            session: None,
            previous_local_handle: None,
            blob_id: receipt.id.as_str().to_owned(),
            force_refresh: false,
        })
        .await?;
    assert_eq!(cached.presigned_url, first.presigned_url);
    assert_eq!(cached.expires_at_ms, first.expires_at_ms);

    // Advance past the current millisecond so the deterministic Ed25519 ticket
    // (`expires_at_ms`) cannot collide with `first` on fast hosts.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    // With `force_refresh: true`, server mints a brand-new ticket.
    let refreshed = runtime
        .presign_blob(&BlobPresignInput {
            session: None,
            previous_local_handle: None,
            blob_id: receipt.id.as_str().to_owned(),
            force_refresh: true,
        })
        .await?;
    assert!(refreshed.presigned_url.contains("?ticket="));
    assert_ne!(refreshed.presigned_url, first.presigned_url);

    let err = runtime
        .presign_blob(&BlobPresignInput {
            session: None,
            previous_local_handle: None,
            blob_id: "../invalid/blob id".to_owned(),
            force_refresh: false,
        })
        .await
        .err()
        .ok_or("expected malformed blob_id to be rejected")?;
    assert!(matches!(err, HomieError::InvalidArgument(_)));

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn blob_read_text_handles_utf8_bom_empty_and_multibyte_truncation() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("blob-read-mac").await?;
    let admin = rig.admin_client()?;

    let markdown = "# 焊接机器人简报\n\n| 维度 | 结论 |\n| --- | --- |\n| 成本 | ¥12万 |\n";
    let md_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/markdown",
            Some("welding-robot-brief.md".to_owned()),
            markdown.as_bytes().to_vec(),
        ))
        .await?;

    let full = runtime
        .read_blob_text(&BlobReadTextInput {
            session: None,
            blob_id: md_receipt.id.as_str().to_owned(),
            max_bytes: None,
        })
        .await?;
    assert_eq!(full.text, markdown);
    assert!(!full.truncated);
    assert_eq!(full.total_bytes, u64::try_from(markdown.len())?);

    // "# 焊" = 2 ASCII bytes + 3 UTF-8 bytes; requesting 4 bytes cuts right inside '焊'.
    let partial = runtime
        .read_blob_text(&BlobReadTextInput {
            session: None,
            blob_id: md_receipt.id.as_str().to_owned(),
            max_bytes: Some(4),
        })
        .await?;
    assert!(partial.truncated);
    assert_eq!(partial.text, "# ");
    assert!(!partial.text.contains('\u{FFFD}'));

    let bom_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("bom.txt".to_owned()),
            "\u{feff}你好世界".as_bytes().to_vec(),
        ))
        .await?;
    let bom_out = runtime
        .read_blob_text(&BlobReadTextInput {
            session: None,
            blob_id: bom_receipt.id.as_str().to_owned(),
            max_bytes: None,
        })
        .await?;
    assert_eq!(bom_out.text, "你好世界");

    let empty_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("empty.txt".to_owned()),
            Vec::new(),
        ))
        .await?;
    let empty_out = runtime
        .read_blob_text(&BlobReadTextInput {
            session: None,
            blob_id: empty_receipt.id.as_str().to_owned(),
            max_bytes: None,
        })
        .await?;
    assert_eq!(empty_out.text, "");
    assert_eq!(empty_out.total_bytes, 0);
    assert!(!empty_out.truncated);

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn blob_download_dedup_and_native_cache_work_end_to_end() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, _rx) = rig.pair_fresh_homie("blob-dl-mac").await?;

    // Filesystem root and Homie's own data directory must both be rejected even when approved.
    let external_dl_dir = tempfile::TempDir::new()?;
    let downloads_dir = external_dl_dir.path().join("my-downloads");

    runtime.approve_download_directory(std::path::Path::new("/"));
    let root_err = runtime
        .patch_settings(&SettingsPatchInput {
            download_dir: Some("/".to_owned()),
            ..SettingsPatchInput::default()
        })
        .err()
        .ok_or("expected filesystem root download_dir to fail")?;
    assert!(matches!(root_err, HomieError::InvalidArgument(_)));

    let tokens_dir = dir.path().join("tokens");
    runtime.approve_download_directory(&tokens_dir);
    let inside_homie_err = runtime
        .patch_settings(&SettingsPatchInput {
            download_dir: Some(tokens_dir.display().to_string()),
            ..SettingsPatchInput::default()
        })
        .err()
        .ok_or("expected download_dir inside homie_dir to fail")?;
    assert!(matches!(inside_homie_err, HomieError::InvalidArgument(_)));

    // Approving a valid external user directory succeeds cleanly.
    runtime.approve_download_directory(&downloads_dir);
    let _ = runtime.patch_settings(&SettingsPatchInput {
        download_dir: Some(downloads_dir.display().to_string()),
        ..SettingsPatchInput::default()
    })?;

    let admin = rig.admin_client()?;
    let markdown = "# 焊接机器人简报\n\n| 维度 | 结论 |\n| --- | --- |\n| 成本 | ¥12万 |\n";
    let md_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/markdown",
            Some("welding-robot-brief.md".to_owned()),
            markdown.as_bytes().to_vec(),
        ))
        .await?;

    let download = BlobDownloadInput {
        session: None,
        blob_id: md_receipt.id.to_string(),
        suggested_name: Some("welding-robot-brief.md".to_owned()),
        mime: Some("text/markdown".to_owned()),
    };
    let first_dl = runtime.download_blob(&download).await?;
    assert_eq!(first_dl.file_name, "welding-robot-brief.md");
    assert_eq!(first_dl.byte_len, u64::try_from(markdown.len())?);
    assert_eq!(fs::read_to_string(&first_dl.saved_path)?, markdown);
    let second_dl = runtime.download_blob(&download).await?;
    assert_eq!(second_dl.file_name, "welding-robot-brief (1).md");
    assert_ne!(second_dl.saved_path, first_dl.saved_path);
    assert_eq!(fs::read_to_string(&second_dl.saved_path)?, markdown);

    let mut open = BlobOpenNativeInput {
        session: None,
        blob_id: download.blob_id,
        suggested_name: download.suggested_name,
        mime: download.mime,
    };
    let first_open = runtime.prepare_native_blob_file(&open).await?;
    assert_eq!(fs::read_to_string(&first_open.opened_path)?, markdown);
    fs::write(&first_open.opened_path, vec![b'x'; markdown.len()])?;
    let second_open = runtime.prepare_native_blob_file(&open).await?;
    assert_eq!(second_open.opened_path, first_open.opened_path);
    assert_eq!(fs::read_to_string(&second_open.opened_path)?, markdown);
    open.session = Some("retired".into());
    assert!(runtime.prepare_native_blob_file(&open).await.is_err());

    assert!(
        runtime
            .validate_reveal_path(std::path::Path::new(&first_dl.saved_path))
            .is_ok()
    );
    assert!(
        runtime
            .validate_reveal_path(std::path::Path::new(&first_open.opened_path))
            .is_ok()
    );
    assert!(runtime.is_exact_allowed_reveal_root(&std::fs::canonicalize(&downloads_dir)?));
    assert!(!runtime.is_exact_allowed_reveal_root(std::path::Path::new(&first_dl.saved_path)));

    // Reconnecting must transition prior-session staged uploads to Failed (retryable) rather than
    // leaving them stuck in Ready/Preparing for an obsolete session_gen.
    let re_file = external_dl_dir.path().join("reconnect-note.txt");
    fs::write(&re_file, b"hello reconnect")?;
    runtime.approve_attachment_paths([re_file.clone()]);
    let mut rx2 = runtime.subscribe();
    let staged_ids =
        stage_and_wait_ready(&runtime, &mut rx2, vec![re_file.display().to_string()]).await?;
    assert_eq!(staged_ids.len(), 1);
    let _ = runtime.reconnect_machine()?;
    let after_reconnect = runtime.blob_upload_snapshot();
    assert_eq!(after_reconnect.len(), 1);
    assert_eq!(after_reconnect[0].stage, BlobUploadStage::Failed);
    assert!(after_reconnect[0].error.is_some());

    runtime.shutdown().await;
    Ok(())
}

async fn drain_suppressed_turn_two(
    runtime: &o_machine_homie_core::HomieRuntime,
    rx: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
) -> TestResult<bool> {
    let mut saw_thinking_animation = false;
    let is_turn_two_done = |snap: &o_machine_homie_core::contract::ChatSnapshot| {
        snap.activity.active_count == 0
            && snap
                .messages
                .iter()
                .filter(|m| m.role == ChatMessageRole::Assistant)
                .count()
                >= 2
    };
    loop {
        let ev = match timeout_op("suppressed turn event", rx.recv()).await? {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                let avatar = runtime.avatar_snapshot();
                assert!(
                    avatar.bubbles.is_empty(),
                    "pet bubbles must stay suppressed while Panel chat is active"
                );
                assert_eq!(avatar.unread_count, 0);
                if avatar.phase == AvatarPhase::Thinking {
                    saw_thinking_animation = true;
                }
                if is_turn_two_done(&runtime.chat_snapshot()) {
                    break;
                }
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        match ev {
            HomieEvent::AvatarChanged(intent) => {
                if intent.phase == AvatarPhase::Thinking {
                    saw_thinking_animation = true;
                }
                assert!(
                    intent.bubbles.is_empty(),
                    "pet bubbles must stay suppressed while Panel chat is active"
                );
                assert_eq!(intent.unread_count, 0);
            }
            HomieEvent::ChatChanged(ref snap) if is_turn_two_done(snap) => break,
            _ => {}
        }
    }
    Ok(saw_thinking_animation)
}

async fn wait_for_turn_one_settled(
    runtime: &o_machine_homie_core::HomieRuntime,
    rx: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
) -> TestResult {
    let mut chat_done = false;
    let mut bubble_done = false;
    let mut celebrate_done = false;
    while !chat_done || !bubble_done || !celebrate_done {
        let ev = match timeout_op("turn 1 settle", rx.recv()).await? {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                let chat = runtime.chat_snapshot();
                if chat.activity.active_count == 0
                    && chat
                        .messages
                        .iter()
                        .any(|m| m.role == ChatMessageRole::Assistant)
                {
                    chat_done = true;
                }
                let avatar = runtime.avatar_snapshot();
                if !avatar.bubbles.is_empty() {
                    bubble_done = true;
                }
                if avatar
                    .cue
                    .is_some_and(|c| c.kind == AvatarCueKind::Celebrate)
                    && avatar.phase != AvatarPhase::Thinking
                {
                    celebrate_done = true;
                }
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        match ev {
            HomieEvent::ChatChanged(snap)
                if snap.activity.active_count == 0
                    && snap
                        .messages
                        .iter()
                        .any(|m| m.role == ChatMessageRole::Assistant) =>
            {
                chat_done = true;
            }
            HomieEvent::AvatarChanged(intent) => {
                if !intent.bubbles.is_empty() {
                    bubble_done = true;
                }
                if intent
                    .cue
                    .is_some_and(|c| c.kind == AvatarCueKind::Celebrate)
                    && intent.phase != AvatarPhase::Thinking
                {
                    celebrate_done = true;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn drain_turn_two_events(
    rx: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
    prev_cue_id: u64,
) -> TestResult<(usize, usize, bool)> {
    let mut thinking_avatar_events = 0_usize;
    let mut chat_events = 0_usize;
    let mut saw_celebrate = false;
    let mut prev_avatar: Option<AvatarIntent> = None;
    loop {
        let ev = match timeout_op("turn 2 event", rx.recv()).await? {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => return Err(err.into()),
        };
        match ev {
            HomieEvent::AvatarChanged(intent) => {
                if let Some(prev) = &prev_avatar {
                    assert_ne!(
                        prev, &intent,
                        "duplicate consecutive AvatarChanged emitted during turn 2"
                    );
                }
                if intent.phase == AvatarPhase::Thinking {
                    thinking_avatar_events += 1;
                }
                if intent
                    .cue
                    .is_some_and(|c| c.id > prev_cue_id && c.kind == AvatarCueKind::Celebrate)
                {
                    assert_ne!(intent.phase, AvatarPhase::Thinking);
                    saw_celebrate = true;
                }
                prev_avatar = Some(intent);
            }
            HomieEvent::ChatChanged(snap) => {
                chat_events += 1;
                if snap.activity.active_count == 0
                    && snap
                        .messages
                        .iter()
                        .filter(|m| m.role == ChatMessageRole::Assistant)
                        .count()
                        >= 2
                {
                    break;
                }
            }
            _ => {}
        }
    }
    Ok((thinking_avatar_events, chat_events, saw_celebrate))
}

async fn wait_for_idle_celebrate(
    rx: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
    prev_cue_id: u64,
) -> TestResult {
    // Clean Turn 2 completion emits `Celebrate` causally on `StreamFrame::End` once idle
    // (never racing ahead on `WS /v1/signal` during `Thinking`).
    let celebrate = wait_for_event(rx, "turn 2 causal celebrate", |ev| {
        matches!(
            ev,
            HomieEvent::AvatarChanged(intent)
                if intent
                    .cue
                    .is_some_and(|c| c.id > prev_cue_id && c.kind == AvatarCueKind::Celebrate)
        )
    })
    .await?;
    if let HomieEvent::AvatarChanged(intent) = celebrate {
        assert_ne!(intent.phase, AvatarPhase::Thinking);
    }
    Ok(())
}

#[tokio::test]
async fn native_cache_hits_refresh_recency_and_bound_each_named_copy() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("native").await?;
    let receipt = rig
        .admin_client()?
        .blobs()
        .upload(BlobData::new("text/plain", None, b"memo".to_vec()))
        .await?;
    let mut open = BlobOpenNativeInput {
        session: None,
        blob_id: receipt.id.to_string(),
        suggested_name: Some("first.txt".into()),
        mime: None,
    };
    let (first, second) = tokio::try_join!(
        runtime.prepare_native_blob_file(&open),
        runtime.prepare_native_blob_file(&open),
    )?;
    assert_eq!(first.opened_path, second.opened_path);
    assert_eq!(fs::read(&first.opened_path)?, b"memo");
    let path = std::path::Path::new(&second.opened_path);
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(old)?;
    let (left, right) = tokio::try_join!(
        runtime.prepare_native_blob_file(&open),
        runtime.prepare_native_blob_file(&open)
    )?;
    assert_eq!(left.opened_path, right.opened_path);
    assert!(fs::metadata(path)?.modified()? > old);

    open.suggested_name = Some("other.txt".into());
    let other = runtime.prepare_native_blob_file(&open).await?;
    assert_ne!(
        path.parent(),
        std::path::Path::new(&other.opened_path).parent()
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn full_staging_queue_never_evicts_files_from_another_unsent_draft() -> TestResult {
    use o_machine_homie_core::{HomieLayout, HomieRuntime};
    let dir = tempfile::tempdir()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
    let paths = (0..130)
        .map(|i| dir.path().join(format!("note-{i}.txt")))
        .collect::<Vec<_>>();
    for path in &paths {
        fs::write(path, b"draft")?;
    }
    runtime.approve_attachment_paths(paths.clone());
    let stage = |range: std::ops::Range<usize>| BlobStageUploadsInput {
        session: None,
        paths: paths[range]
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
    };
    let first = runtime.stage_blob_uploads(&stage(0..127)).await?;
    let overflow = runtime.stage_blob_uploads(&stage(127..129)).await;
    assert!(matches!(overflow, Err(HomieError::InvalidArgument(_))));
    assert_eq!(runtime.blob_upload_snapshot().len(), first.len());
    assert!(runtime.stage_blob_uploads(&stage(127..128)).await.is_ok());
    assert!(runtime.stage_blob_uploads(&stage(128..129)).await.is_err());
    let full = runtime.blob_upload_snapshot();
    assert_eq!(full.len(), 128);
    assert_eq!(full[0].upload_id, first[0].upload_id);
    runtime.cancel_blob_upload(&first[0].upload_id);
    assert!(runtime.stage_blob_uploads(&stage(129..130)).await.is_ok());
    runtime.shutdown().await;
    Ok(())
}
