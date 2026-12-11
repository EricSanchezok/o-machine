// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::sync::Arc;

use o_machine_homie_core::contract::{
    AvatarPhase, ChatHistoryInput, ChatMessageRole, ChatPart, ChatSearchInput, HomieEvent,
    SendMessageInput,
};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    HomieTestRig, ScriptedStep, call_turn, text_turn, timeout_op, wait_for_event,
};

/// Minimal valid 1x1 PNG header so `infer` detects `image/png`.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE,
];

#[tokio::test]
async fn send_multimodal_dedups_ack_presigns_blob_streams_and_searches() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut rx) = rig.pair_fresh_homie("chat-mac").await?;

    let source_id = runtime.machine_snapshot().machines[0].source_id.clone();

    // Script Foreground: stream reasoning + text, call `send` back to Homie's source_id, then stop.
    rig.oracle.push(ScriptedStep::streaming(
        vec!["inspecting image..."],
        vec!["preparing reply..."],
        call_turn(
            "call-send-1",
            "send",
            json!({
                "target": source_id,
                "parts": [{ "type": "text", "text": "Hello from your companion needle-77!" }]
            }),
        ),
    ));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let png_path = dir.path().join("sketch.png");
    fs::write(&png_path, TINY_PNG)?;

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "Look at this sketch".to_owned(),
            attachment_paths: vec![png_path.display().to_string()],
            urgent: false,
        })
        .await?;

    // Wait until the assistant reply arrives AND the Foreground turn finishes streaming.
    wait_for_event(&mut rx, "assistant ChatChanged and turn end", |ev| {
        matches!(
            ev,
            HomieEvent::ChatChanged(snap)
                if !snap.stream.active
                    && snap
                        .messages
                        .iter()
                        .any(|m| m.role == ChatMessageRole::Assistant)
        )
    })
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

    // Verify PNG attachment was uploaded with `image/png` and hydrated with a presigned ticket URL.
    let attachment = user_msgs[0].parts.iter().find_map(|p| match p {
        ChatPart::Attachment {
            blob_id,
            mime,
            name,
            presigned_url,
        } => Some((blob_id, mime, name, presigned_url)),
        ChatPart::Text { .. } => None,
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
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("cancel-mac").await?;

    let started = Arc::new(Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started),
    });

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "start a long turn".to_owned(),
            attachment_paths: Vec::new(),
            urgent: false,
        })
        .await?;

    timeout_op("oracle start", started.notified()).await?;
    runtime.cancel_turn().await?;
    timeout_op("oracle cancel", rig.oracle.cancelled.notified()).await?;

    assert!(!runtime.chat_snapshot().stream.active);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn new_send_clears_stale_bubble_and_text_deltas_dedup_avatar_events() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("stream-mac").await?;
    let source_id = runtime.machine_snapshot().machines[0].source_id.clone();

    // Turn 1: deliver a committed assistant reply so a PetBubble is visible.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "call-send-t1",
        "send",
        json!({
            "target": source_id,
            "parts": [{ "type": "text", "text": "First reply bubble" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let _ = runtime
        .send_message(&SendMessageInput {
            text: "turn 1".to_owned(),
            attachment_paths: Vec::new(),
            urgent: false,
        })
        .await?;

    wait_for_event(&mut rx, "turn 1 complete", |ev| {
        matches!(
            ev,
            HomieEvent::ChatChanged(snap)
                if !snap.stream.active
                    && snap.messages.iter().any(|m| m.role == ChatMessageRole::Assistant)
        )
    })
    .await?;
    assert!(
        runtime
            .avatar_snapshot()
            .bubbles
            .first()
            .is_some_and(|b| b.text == "First reply bubble")
    );

    // Turn 2: stream 6 consecutive text deltas, then commit a second reply.
    rig.oracle.push(ScriptedStep::streaming(
        Vec::new(),
        vec!["a", "b", "c", "d", "e", "f"],
        call_turn(
            "call-send-t2",
            "send",
            json!({
                "target": source_id,
                "parts": [{ "type": "text", "text": "Second reply bubble" }]
            }),
        ),
    ));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let sent_snap = runtime
        .send_message(&SendMessageInput {
            text: "turn 2".to_owned(),
            attachment_paths: Vec::new(),
            urgent: false,
        })
        .await?;

    // Stale bubble stack from Turn 1 clears immediately and optimistic thinking activates at t = 0ms.
    assert!(sent_snap.stream.active);
    assert!(runtime.avatar_snapshot().bubbles.is_empty());

    let (thinking_avatar_events, thinking_chat_deltas, saw_silent_post_send) =
        drain_turn_two_events(&mut rx).await?;

    assert!(
        thinking_chat_deltas >= 2,
        "expected streamed thinking deltas, got {thinking_chat_deltas}"
    );
    assert!(
        thinking_avatar_events < thinking_chat_deltas,
        "redundant AvatarChanged emitted on every thinking delta ({thinking_avatar_events} vs {thinking_chat_deltas})"
    );
    assert!(
        saw_silent_post_send,
        "expected silent post-send wrap-up transition after assistant reply committed"
    );
    assert!(
        runtime
            .chat_snapshot()
            .messages
            .iter()
            .all(|m| m.tools.is_empty()),
        "pure send-only turns must keep tools empty"
    );
    assert!(
        runtime
            .avatar_snapshot()
            .bubbles
            .first()
            .is_some_and(|b| b.text == "Second reply bubble")
    );

    runtime.shutdown().await;
    Ok(())
}

async fn drain_turn_two_events(
    rx: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
) -> TestResult<(usize, usize, bool)> {
    let mut thinking_avatar_events = 0_usize;
    let mut thinking_chat_deltas = 0_usize;
    let mut saw_silent_post_send = false;
    loop {
        let ev = timeout_op("turn 2 event", rx.recv()).await??;
        match ev {
            HomieEvent::AvatarChanged(intent) if intent.phase == AvatarPhase::Thinking => {
                thinking_avatar_events += 1;
            }
            HomieEvent::ChatChanged(snap) => {
                if snap.stream.active
                    && !snap.stream.silent
                    && !snap.stream.thinking_text.is_empty()
                {
                    thinking_chat_deltas += 1;
                }
                if snap.stream.active && snap.stream.silent {
                    saw_silent_post_send = true;
                    assert!(
                        snap.stream.thinking_text.is_empty(),
                        "post-send silent wrap-up must not leak monologue into thinking_text"
                    );
                }
                if !snap.stream.active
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
    Ok((
        thinking_avatar_events,
        thinking_chat_deltas,
        saw_silent_post_send,
    ))
}
