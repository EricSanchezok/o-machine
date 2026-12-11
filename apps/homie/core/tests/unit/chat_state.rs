// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{ChatPart, ChatToolStatus};
use o_machine_homie_core::runtime::{
    ChatState, ForegroundActivity, extract_bubble_preview, summarize_tool_args,
};
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part, StreamFrame};
use serde_json::json;

use crate::TestResult;

fn sample_assistant_event(id: u64, text: &str) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        created_at: 1_700_000_000_000,
        source: None,
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::Text {
                text: text.to_owned(),
            }],
            calls: Vec::new(),
            reasoning: Vec::new(),
        }),
        interrupted: false,
        idempotency_key: None,
    }
}

#[test]
fn bubble_preview_preserves_paragraphs_and_enforces_900_char_budget() -> TestResult {
    // Multi-paragraph Markdown under 900 chars keeps paragraph breaks intact without truncating.
    let multi_para = "这问题好 👇\n\n\n**1. 先干一件小事**\n\n比如摸一下西红柿。";
    let (preview, truncated) = extract_bubble_preview(&sample_assistant_event(1, multi_para))
        .ok_or("missing assistant preview")?;
    assert_eq!(
        preview,
        "这问题好 👇\n\n**1. 先干一件小事**\n\n比如摸一下西红柿。"
    );
    assert!(!truncated);

    // Fenced code blocks mark `truncated = true` so the user gets an explicit Panel expand cue.
    let with_code = "示例：\n```rust\nfn main() {}\n```";
    let (_, code_truncated) = extract_bubble_preview(&sample_assistant_event(2, with_code))
        .ok_or("missing code preview")?;
    assert!(code_truncated);

    // Over-budget replies (> 900 chars) truncate cleanly with an ellipsis.
    let long = "啊".repeat(950);
    let (clipped, long_truncated) =
        extract_bubble_preview(&sample_assistant_event(3, &long)).ok_or("missing long preview")?;
    assert!(long_truncated);
    assert_eq!(clipped.chars().count(), 900);
    assert!(clipped.ends_with('…'));
    Ok(())
}

#[test]
fn chat_state_pure_turn_stays_clean_and_silences_post_send() {
    assert_eq!(
        summarize_tool_args(&json!({ "command": "ls -la /tmp", "cwd": "/tmp" })),
        "ls -la /tmp"
    );
    assert_eq!(
        summarize_tool_args(&json!({ "content": "你的 Mac 已挂上 workspace 节点" })),
        "你的 Mac 已挂上 workspace 节点"
    );
    assert_eq!(summarize_tool_args(&json!({})), "");

    let mut chat = ChatState::default();
    chat.apply_stream_frame(
        1,
        &StreamFrame::Reasoning {
            text: "thinking".to_owned(),
        },
    );
    chat.apply_stream_frame(
        1,
        &StreamFrame::CapabilityCall {
            call_id: "send-1".to_owned(),
            name: "send".to_owned(),
            args: json!({ "parts": [] }),
        },
    );
    let _ = chat.ingest_live_event(&sample_assistant_event(10, "纯聊天回复"));
    let snap = chat.snapshot();
    assert!(snap.stream.silent);
    assert!(snap.stream.thinking_text.is_empty());
    assert_eq!(chat.activity(), ForegroundActivity::Idle);
    assert!(snap.messages[0].tools.is_empty());

    chat.apply_stream_frame(
        1,
        &StreamFrame::Text {
            text: "已回复，本轮结束".to_owned(),
        },
    );
    assert!(chat.snapshot().stream.silent);
    assert!(chat.snapshot().stream.thinking_text.is_empty());
    assert_eq!(chat.activity(), ForegroundActivity::Idle);
    chat.apply_stream_frame(1, &StreamFrame::End { event_id: None });
}

#[test]
fn chat_state_attaches_parallel_and_follow_up_tool_traces() -> TestResult {
    let mut chat = ChatState::default();
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityCall {
            call_id: "c1".to_owned(),
            name: "memory_write".to_owned(),
            args: json!({ "content": "Mac 已挂载" }),
        },
    );
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityCall {
            call_id: "send-2".to_owned(),
            name: "send".to_owned(),
            args: json!({}),
        },
    );
    let _ = chat.ingest_live_event(&sample_assistant_event(20, "已帮你演示了一下"));
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityResult {
            call_id: "c1".to_owned(),
            name: "memory_write".to_owned(),
            parts: vec![Part::text("saved mem_1")],
            is_error: false,
        },
    );

    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityCall {
            call_id: "c2".to_owned(),
            name: "memory_expire".to_owned(),
            args: json!({ "id": "mem_old" }),
        },
    );
    assert!(!chat.snapshot().stream.silent);
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityResult {
            call_id: "c2".to_owned(),
            name: "memory_expire".to_owned(),
            parts: vec![Part::text("expired")],
            is_error: false,
        },
    );
    chat.apply_stream_frame(2, &StreamFrame::End { event_id: None });

    let _ = chat.ingest_events(&[sample_assistant_event(20, "已帮你演示了一下")], None);

    let final_snap = chat.snapshot();
    let msg20 = final_snap
        .messages
        .iter()
        .find(|m| m.event_id == Some(20))
        .ok_or("missing event 20")?;
    assert_eq!(msg20.tools.len(), 2);
    assert_eq!(msg20.tools[0].name, "memory_write");
    assert_eq!(msg20.tools[0].status, ChatToolStatus::Ok);
    assert_eq!(msg20.tools[0].args_summary, "Mac 已挂载");
    assert_eq!(
        msg20.tools[0].output_summary.as_deref(),
        Some("saved mem_1")
    );
    assert_eq!(msg20.tools[1].name, "memory_expire");
    assert_eq!(msg20.tools[1].status, ChatToolStatus::Ok);
    Ok(())
}

#[test]
fn pending_send_arms_thinking_and_rolls_back_cleanly() {
    let mut chat = ChatState::default();
    chat.record_pending(
        "homie-key-1".to_owned(),
        vec![ChatPart::Text {
            text: "hi".to_owned(),
        }],
    );
    chat.begin_pending_turn();
    assert_eq!(chat.activity(), ForegroundActivity::Reasoning);
    assert!(chat.snapshot().stream.active);
    assert!(chat.snapshot().stream.turn_id.is_none());
    assert_eq!(chat.snapshot().messages.len(), 1);

    // Failed transport rolls back optimistic pending message and clears unattached pending stream.
    chat.rollback_pending("homie-key-1");
    chat.clear_stream();
    assert!(chat.snapshot().messages.is_empty());
    assert!(!chat.snapshot().stream.active);
    assert_eq!(chat.activity(), ForegroundActivity::Idle);
}
