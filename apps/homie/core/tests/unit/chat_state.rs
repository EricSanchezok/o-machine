// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::Path;

use o_machine_homie_core::contract::{
    ChatDeliveryState, ChatPart, ChatPresenceKind, MessageOrigin, MessageOriginKind,
};
use o_machine_homie_core::runtime::{
    ChatState, ForegroundActivity, ProtocolByteRangeOutcome, SessionBlobUrls,
    detect_attachment_mime, extract_bubble_preview, format_tool_args_json, format_tool_output,
    parse_protocol_blob_id, parse_protocol_byte_range, summarize_tool_args,
};
use proto::control::{BlobDisposition, BlobPresignReceipt};
use proto::event::{
    AssistantTurn, Event, EventKind, EventStream, Part, Source, StreamFrame, TrajectoryTrigger,
};
use proto::{BlobId, SourceId};
use serde_json::json;

use crate::TestResult;

fn sample_user_event(id: u64, text: &str, key: Option<&str>, reply_to: Option<u64>) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        created_at: 1_700_000_000_000 + i64::try_from(id).unwrap_or(0),
        source: None,
        kind: EventKind::User {
            parts: vec![Part::Text {
                text: text.to_owned(),
            }],
        },
        interrupted: false,
        idempotency_key: key.map(ToOwned::to_owned),
        reply_to,
    }
}

fn sample_assistant_event(id: u64, text: &str, reply_to: Option<u64>) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        created_at: 1_700_000_000_000 + i64::try_from(id).unwrap_or(0),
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
        reply_to,
    }
}

#[test]
fn bubble_preview_preserves_paragraphs_and_enforces_900_char_budget() -> TestResult {
    let multi_para = "这问题好 👇\n\n\n**1. 先干一件小事**\n\n比如摸一下西红柿。";
    let (preview, truncated) = extract_bubble_preview(&sample_assistant_event(1, multi_para, None))
        .ok_or("missing assistant preview")?;
    assert_eq!(
        preview,
        "这问题好 👇\n\n**1. 先干一件小事**\n\n比如摸一下西红柿。"
    );
    assert!(!truncated);

    let with_code = "示例：\n```rust\nfn main() {}\n```";
    let (_, code_truncated) = extract_bubble_preview(&sample_assistant_event(2, with_code, None))
        .ok_or("missing code preview")?;
    assert!(code_truncated);

    let long = "啊".repeat(950);
    let (clipped, long_truncated) = extract_bubble_preview(&sample_assistant_event(3, &long, None))
        .ok_or("missing long preview")?;
    assert!(long_truncated);
    assert_eq!(clipped.chars().count(), 900);
    assert!(clipped.ends_with('…'));
    Ok(())
}

fn submit_user_message(chat: &mut ChatState, key: &str, text: &str) {
    chat.record_pending(
        key.to_owned(),
        vec![ChatPart::Text {
            text: text.to_owned(),
        }],
        None,
    );
}

#[test]
fn concurrent_turns_track_independent_delivery_out_of_order_reply_and_quotes() {
    let mut chat = ChatState::default();

    // User submits message A (kA) -> Ack(101) -> TrajectoryBound(turn 11).
    submit_user_message(&mut chat, "kA", "帮我查一下 Mac 磁盘和编译缓存");
    assert_eq!(chat.snapshot().activity.active_count, 1);
    chat.apply_ack("kA", 101);
    let _ = chat.ingest_live_event(&sample_user_event(
        101,
        "帮我查一下 Mac 磁盘和编译缓存",
        Some("kA"),
        None,
    ));
    assert!(chat.apply_stream_frame(
        11,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(101))],
            base_version: 1,
        },
    ));

    // User submits message B (kB) while turn 11 is still working; TrajectoryBound arrives BEFORE Ack!
    submit_user_message(&mut chat, "kB", "今天上海天气怎么样？");
    let _ = chat.apply_stream_frame(
        12,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(102))],
            base_version: 1,
        },
    );
    chat.apply_ack("kB", 102);
    let _ = chat.ingest_live_event(&sample_user_event(
        102,
        "今天上海天气怎么样？",
        Some("kB"),
        None,
    ));

    // Both trajectories run concurrently; token deltas do NOT spuriously trigger snapshot changes.
    assert!(!chat.apply_stream_frame(
        11,
        &StreamFrame::Reasoning {
            text: "thinking".to_owned(),
        },
    ));
    let snap_both = chat.snapshot();
    assert_eq!(snap_both.activity.active_count, 2);
    assert_eq!(snap_both.activity.kind, ChatPresenceKind::Thinking);
    assert_eq!(
        snap_both.messages[0].delivery,
        ChatDeliveryState::Processing { turn_id: 11 }
    );
    assert_eq!(
        snap_both.messages[1].delivery,
        ChatDeliveryState::Processing { turn_id: 12 }
    );

    // Turn 12 replies FIRST to adjacent message B (102) -> no quote preview needed; A stays Processing!
    let reply_b = sample_assistant_event(103, "今天上海晴，22℃。", Some(102));
    assert_eq!(chat.non_adjacent_reply_preview(&reply_b), None);
    let _ = chat.ingest_live_event(&reply_b);
    let _ = chat.apply_stream_frame(12, &StreamFrame::End { event_id: None });

    let snap_after_b = chat.snapshot();
    assert_eq!(snap_after_b.activity.active_count, 1);
    assert_eq!(
        snap_after_b.messages[0].delivery,
        ChatDeliveryState::Processing { turn_id: 11 }
    );
    assert_eq!(
        snap_after_b.messages[1].delivery,
        ChatDeliveryState::Settled
    );

    // Turn 11 runs a tool (`Working`) and later replies out-of-order to A (101) -> quote preview populated!
    assert!(chat.apply_stream_frame(
        11,
        &StreamFrame::CapabilityCall {
            call_id: "c1".to_owned(),
            name: "workspace_exec".to_owned(),
            args: json!({ "command": "df -h" }),
        },
    ));
    assert_eq!(chat.snapshot().activity.kind, ChatPresenceKind::Working);
    let _ = chat.apply_stream_frame(
        11,
        &StreamFrame::CapabilityResult {
            call_id: "c1".to_owned(),
            name: "workspace_exec".to_owned(),
            parts: vec![Part::text("ok")],
            is_error: false,
            staged: true,
        },
    );

    let reply_a = sample_assistant_event(104, "编译缓存占用 18.4 GB。", Some(101));
    assert_eq!(
        chat.non_adjacent_reply_preview(&reply_a).as_deref(),
        Some("帮我查一下 Mac 磁盘和编译缓存")
    );
    let _ = chat.ingest_live_event(&reply_a);
    let _ = chat.apply_stream_frame(11, &StreamFrame::End { event_id: None });

    let final_snap = chat.snapshot();
    assert_eq!(final_snap.activity.active_count, 0);
    assert_eq!(final_snap.activity.kind, ChatPresenceKind::Idle);
    assert_eq!(final_snap.messages[0].delivery, ChatDeliveryState::Settled);
    assert_eq!(final_snap.messages[3].reply_to, Some(101));
}

#[test]
fn coalesced_rebased_cancelled_and_failed_turns_preserve_im_honesty() {
    let mut chat = ChatState::default();

    // Message 201 -> turn 21, Message 202 -> turn 22 coalesced into 21.
    submit_user_message(&mut chat, "k1", "A");
    chat.apply_ack("k1", 201);
    let _ = chat.ingest_live_event(&sample_user_event(201, "A", Some("k1"), None));
    let _ = chat.apply_stream_frame(
        21,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(201))],
            base_version: 2,
        },
    );

    submit_user_message(&mut chat, "k2", "B");
    chat.apply_ack("k2", 202);
    let _ = chat.ingest_live_event(&sample_user_event(202, "B", Some("k2"), None));
    let _ = chat.apply_stream_frame(
        22,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(202))],
            base_version: 2,
        },
    );

    // Coalesce turn 22 into turn 21 -> active_count drops to 1 and both messages point to turn 21.
    let _ = chat.apply_stream_frame(22, &StreamFrame::TrajectoryCoalesced { into_turn_id: 21 });
    let _ = chat.apply_stream_frame(22, &StreamFrame::End { event_id: None });
    let coalesced_snap = chat.snapshot();
    assert_eq!(coalesced_snap.activity.active_count, 1);
    assert_eq!(
        coalesced_snap.messages[0].delivery,
        ChatDeliveryState::Processing { turn_id: 21 }
    );
    assert_eq!(
        coalesced_snap.messages[1].delivery,
        ChatDeliveryState::Processing { turn_id: 21 }
    );

    // Rebase keeps turn 21 quietly thinking.
    let _ = chat.apply_stream_frame(
        21,
        &StreamFrame::TrajectoryRebased {
            base_version: 3,
            retry: 1,
        },
    );
    assert_eq!(chat.activity(), ForegroundActivity::Reasoning);

    // Error followed by End without any assistant reply marks both bound messages Failed.
    let _ = chat.apply_stream_frame(
        21,
        &StreamFrame::Error {
            code: "oracle_failed".to_owned(),
            message: "quota exceeded".to_owned(),
            retryable: false,
        },
    );
    let _ = chat.apply_stream_frame(21, &StreamFrame::End { event_id: None });
    let failed_snap = chat.snapshot();
    assert_eq!(failed_snap.activity.active_count, 0);
    assert_eq!(
        failed_snap.messages[0].delivery,
        ChatDeliveryState::Failed {
            message: "quota exceeded".to_owned()
        }
    );
    assert_eq!(
        failed_snap.messages[1].delivery,
        ChatDeliveryState::Failed {
            message: "quota exceeded".to_owned()
        }
    );

    // Cancelling one turn locally leaves sibling concurrent turns untouched.
    let _ = chat.apply_stream_frame(
        31,
        &StreamFrame::TrajectoryBound {
            triggers: vec![],
            base_version: 4,
        },
    );
    let _ = chat.apply_stream_frame(
        32,
        &StreamFrame::TrajectoryBound {
            triggers: vec![],
            base_version: 4,
        },
    );
    assert_eq!(chat.snapshot().activity.active_count, 2);
    chat.cancel_local_turn(Some(31));
    assert_eq!(chat.snapshot().activity.active_count, 1);

    // Late in-flight frames for a locally cancelled turn must be ignored instead of resurrecting it.
    assert!(!chat.apply_stream_frame(
        31,
        &StreamFrame::Reasoning {
            text: "late reasoning after cancel".to_owned(),
        },
    ));
    assert_eq!(chat.snapshot().activity.active_count, 1);
    chat.cancel_local_turn(None);
    assert_eq!(chat.snapshot().activity.active_count, 0);
    assert!(!chat.apply_stream_frame(
        32,
        &StreamFrame::Reasoning {
            text: "late reasoning after cancel all".to_owned(),
        },
    ));
    assert_eq!(chat.snapshot().activity.active_count, 0);
}

#[test]
fn pending_send_arms_thinking_and_rolls_back_cleanly() {
    let mut chat = ChatState::default();
    chat.record_pending(
        "homie-key-1".to_owned(),
        vec![ChatPart::Text {
            text: "hi".to_owned(),
        }],
        Some(42),
    );
    assert_eq!(chat.activity(), ForegroundActivity::Reasoning);
    assert_eq!(chat.snapshot().activity.active_count, 1);
    assert_eq!(chat.snapshot().messages.len(), 1);
    assert_eq!(chat.snapshot().messages[0].reply_to, Some(42));
    assert_eq!(
        chat.snapshot().messages[0].delivery,
        ChatDeliveryState::Sending
    );

    chat.rollback_pending("homie-key-1");
    assert!(chat.snapshot().messages.is_empty());
    assert_eq!(chat.snapshot().activity.active_count, 0);
    assert_eq!(chat.activity(), ForegroundActivity::Idle);
}

#[test]
fn bot_tool_formatting_helpers_extract_priority_args_and_output() {
    assert_eq!(
        summarize_tool_args(&json!({ "command": "ls -la /tmp", "cwd": "/tmp" })),
        "ls -la /tmp"
    );
    assert_eq!(
        summarize_tool_args(&json!({ "content": "你的 Mac 已挂上 workspace 节点" })),
        "你的 Mac 已挂上 workspace 节点"
    );
    assert_eq!(summarize_tool_args(&json!({})), "");
    assert!(format_tool_args_json(&json!({ "a": 1 })).contains("\"a\": 1"));

    let (summary, full) = format_tool_output(&[Part::text("line 1\nline 2")]);
    assert_eq!(summary.as_deref(), Some("line 1 line 2"));
    assert_eq!(full.as_deref(), Some("line 1\nline 2"));
}

#[test]
fn image_import_uses_bytes_before_filename_and_recognizes_camera_extensions() {
    assert_eq!(
        detect_attachment_mime(Path::new("letter.txt"), b"BM sample document"),
        "text/plain"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("letter.bmp"), b"BM sample document"),
        "application/octet-stream"
    );
    for brand in [b"avis", b"msf1"] {
        let mut sequence = b"\0\0\0\x14ftypavis\0\0\0\0avif".to_vec();
        sequence[8..12].copy_from_slice(brand);
        assert!(!detect_attachment_mime(Path::new("movie.avif"), &sequence).starts_with("image/"));
    }
    let photo = include_bytes!("../../../../../crates/raster/tests/fixtures/photo.heic");
    let avif = include_bytes!("../../../../../crates/raster/tests/fixtures/alpha.avif");
    assert_eq!(
        detect_attachment_mime(Path::new("camera.jpg"), photo),
        "image/heic"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("image.bin"), avif),
        "image/avif"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("file.HEIF"), &[]),
        "image/heif"
    );
}

#[test]
fn detect_attachment_mime_refines_ooxml_zip_and_video_formats() {
    let zip_magic = b"PK\x03\x04\x14\x00\x00\x00\x00\x00";
    assert_eq!(
        detect_attachment_mime(Path::new("中文报告.docx"), zip_magic),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("预算.xlsx"), zip_magic),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("演示.pptx"), zip_magic),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("归档.zip"), zip_magic),
        "application/zip"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("数据表格.csv"), b"a,b\n1,2\n"),
        "text/csv"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("录屏2026-12-13.mov"), b""),
        "video/quicktime"
    );
    assert_eq!(
        detect_attachment_mime(Path::new("icon.svg"), b"<?xml version=\"1.0\"?><svg/>"),
        "image/svg+xml"
    );
}

#[test]
fn chat_state_attributes_non_self_user_events_and_keeps_self_silent() -> TestResult {
    let mut chat = ChatState::default();
    chat.set_self_source_id(Some("homie-mac".to_owned()));

    let mut self_ev = sample_user_event(1, "你好", None, None);
    self_ev.source = Some(Source::new(SourceId::new("homie-mac")?, "channel"));
    let _ = chat.ingest_event(&self_ev);

    let mut sched_ev = sample_user_event(2, "每日回顾", None, None);
    sched_ev.source = Some(Source::new(SourceId::new("ext:scheduler")?, "extension"));
    let _ = chat.ingest_event(&sched_ev);

    let snap = chat.snapshot();
    assert_eq!(snap.messages.len(), 2);
    assert_eq!(snap.messages[0].origin, None);
    assert_eq!(
        snap.messages[1].origin,
        Some(MessageOrigin {
            kind: MessageOriginKind::Scheduler,
            label: None,
        })
    );
    Ok(())
}

#[test]
fn forward_sync_without_has_more_override_preserves_backward_history_flag() {
    let mut chat = ChatState::default();
    let page = vec![
        sample_user_event(10, "older", None, None),
        sample_user_event(11, "newer", None, None),
    ];
    let _ = chat.ingest_events(&page, Some(true));
    assert!(chat.snapshot().has_more_history);

    // Simulates `DataServerFrame::Sync` passing `None`: must NEVER wipe `has_more_history`.
    let sync_batch = vec![sample_user_event(12, "reconnected", None, None)];
    let _ = chat.ingest_events(&sync_batch, None);
    assert!(chat.snapshot().has_more_history);
    assert_eq!(chat.last_seen_event_id(), 12);

    let older = sample_user_event(1, "first", None, None);
    chat.ingest_events(&[older], Some(false));
    chat.ingest_events(&page, Some(true));
    assert_eq!(chat.snapshot().oldest_event_id, Some(1));
    assert!(
        !chat.snapshot().has_more_history,
        "rehydrating the tail must preserve the older cursor"
    );
}

#[test]
fn presign_cache_prunes_expired_tickets_and_patches_messages() -> TestResult {
    let mut chat = ChatState::default();
    let blob_id = proto::BlobId::new(
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )?;
    let event = Event {
        id: 1,
        stream: EventStream::Foreground,
        kind: EventKind::User {
            parts: vec![Part::Blob {
                id: blob_id.clone(),
                mime: "image/png".to_owned(),
                name: Some("pic.png".to_owned()),
            }],
        },
        created_at: 1_000,
        source: None,
        idempotency_key: None,
        reply_to: None,
        interrupted: false,
    };
    let uncached = chat.ingest_event(&event);
    assert_eq!(uncached, vec![blob_id.clone()]);

    // Recording an already-expired ticket must never be served as fresh.
    chat.record_presigned_url("sha256:expired", "https://oms.local/old?ticket=0", 1);
    assert!(chat.cached_presigned_url("sha256:expired").is_none());

    // Recording a fresh ticket prunes expired ones and patches committed attachments in place.
    let future_exp = i64::MAX / 2;
    chat.record_presigned_url(
        blob_id.as_str(),
        "https://oms.local/v1/blobs/sha256:0123?ticket=fresh",
        future_exp,
    );
    assert_eq!(
        chat.cached_presigned_url(blob_id.as_str()),
        Some((
            "https://oms.local/v1/blobs/sha256:0123?ticket=fresh".to_owned(),
            future_exp
        ))
    );
    let snap = chat.snapshot();
    assert!(matches!(
        &snap.messages[0].parts[0],
        ChatPart::Attachment {
            presigned_url: Some(url),
            ..
        } if url == "https://oms.local/v1/blobs/sha256:0123?ticket=fresh"
    ));
    Ok(())
}

#[test]
fn trim_history_preserves_active_turn_mappings_across_high_turn_volume() {
    let mut chat = ChatState::default();
    chat.record_pending(
        "k1".to_owned(),
        vec![ChatPart::Text {
            text: "long task".to_owned(),
        }],
        None,
    );
    chat.apply_ack("k1", 1);
    let _ = chat.ingest_live_event(&sample_user_event(1, "long task", Some("k1"), None));
    let _ = chat.apply_stream_frame(
        1,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(1))],
            base_version: 1,
        },
    );

    // Churn >1024 completed trajectories to trigger `trim_history_if_needed`.
    for tid in 2..=1_100u64 {
        let _ = chat.apply_stream_frame(
            tid,
            &StreamFrame::TrajectoryBound {
                triggers: vec![TrajectoryTrigger::new(None, Some(tid))],
                base_version: tid,
            },
        );
        let _ = chat.apply_stream_frame(tid, &StreamFrame::End { event_id: None });
    }

    // Active turn 1's mapping must remain intact and settle cleanly when turn 1 ends.
    assert_eq!(chat.snapshot().activity.active_count, 1);
    assert_eq!(
        chat.snapshot().messages[0].delivery,
        ChatDeliveryState::Processing { turn_id: 1 }
    );
    let _ = chat.apply_stream_frame(1, &StreamFrame::End { event_id: None });
    assert_eq!(chat.snapshot().activity.active_count, 0);
    assert_eq!(
        chat.snapshot().messages[0].delivery,
        ChatDeliveryState::Settled
    );
}

#[test]
fn trajectory_bound_before_ack_keeps_active_count_monotonic_without_blip() {
    let mut chat = ChatState::default();
    chat.record_pending(
        "k-race".to_owned(),
        vec![ChatPart::Text {
            text: "hello".to_owned(),
        }],
        None,
    );
    assert_eq!(chat.chat_activity().active_count, 1);

    // `TrajectoryBound` arrives before `Ack` and before `Event`: must stay 1, never blip to 2.
    let _ = chat.apply_stream_frame(
        77,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(501))],
            base_version: 1,
        },
    );
    assert_eq!(chat.chat_activity().active_count, 1);

    chat.apply_ack("k-race", 501);
    assert_eq!(chat.chat_activity().active_count, 1);

    let _ = chat.ingest_live_event(&sample_user_event(501, "hello", Some("k-race"), None));
    assert_eq!(chat.chat_activity().active_count, 1);
}

#[test]
fn trim_history_preserves_ack_raced_mapping_and_multihop_coalesced_error_chains() -> TestResult {
    let mut chat = ChatState::default();

    // 1. Multi-hop coalesced chain: ev 10 -> T1 -> T2 -> T3, where T3 ends with an error.
    submit_user_message(&mut chat, "k-chain", "chain test");
    chat.apply_ack("k-chain", 10);
    let _ = chat.ingest_live_event(&sample_user_event(10, "chain test", Some("k-chain"), None));
    let _ = chat.apply_stream_frame(
        1,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(10))],
            base_version: 1,
        },
    );
    let _ = chat.apply_stream_frame(1, &StreamFrame::TrajectoryCoalesced { into_turn_id: 2 });
    let _ = chat.apply_stream_frame(2, &StreamFrame::TrajectoryCoalesced { into_turn_id: 3 });

    // 2. Churn > 600 unrelated turns AND coalesced entries to trigger `trim_history_if_needed`.
    for i in 100..750u64 {
        let tid = i * 2;
        let _ = chat.apply_stream_frame(
            tid,
            &StreamFrame::TrajectoryBound {
                triggers: vec![TrajectoryTrigger::new(None, Some(tid))],
                base_version: tid,
            },
        );
        let _ = chat.apply_stream_frame(
            tid,
            &StreamFrame::TrajectoryCoalesced {
                into_turn_id: tid + 1,
            },
        );
        let _ = chat.apply_stream_frame(tid + 1, &StreamFrame::End { event_id: None });
    }

    // 3. Turn 3 ends with Error + End after trim — ev 10 must STILL resolve through T1 -> T2 -> T3 -> Failed!
    let _ = chat.apply_stream_frame(
        3,
        &StreamFrame::Error {
            code: "upstream".to_owned(),
            message: "chain boom".to_owned(),
            retryable: false,
        },
    );
    let _ = chat.apply_stream_frame(3, &StreamFrame::End { event_id: None });
    assert!(matches!(
        chat.snapshot().messages[0].delivery,
        ChatDeliveryState::Failed { ref message } if message.contains("chain boom")
    ));

    // 4. Ack-raced recent turn: TrajectoryBound + Error + End arrive BEFORE Ack while map is over limit.
    submit_user_message(&mut chat, "k-late-ack", "late ack");
    let _ = chat.apply_stream_frame(
        9_999,
        &StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(None, Some(9_999))],
            base_version: 9_999,
        },
    );
    let _ = chat.apply_stream_frame(
        9_999,
        &StreamFrame::Error {
            code: "upstream".to_owned(),
            message: "late boom".to_owned(),
            retryable: false,
        },
    );
    let _ = chat.apply_stream_frame(9_999, &StreamFrame::End { event_id: None });
    chat.apply_ack("k-late-ack", 9_999);
    let _ = chat.ingest_live_event(&sample_user_event(
        9_999,
        "late ack",
        Some("k-late-ack"),
        None,
    ));
    let latest = chat
        .snapshot()
        .messages
        .last()
        .cloned()
        .ok_or("late-ack message present")?;
    assert!(matches!(
        latest.delivery,
        ChatDeliveryState::Failed { ref message } if message.contains("late boom")
    ));
    assert_eq!(chat.chat_activity().active_count, 0);
    Ok(())
}

#[test]
fn clear_stream_transitions_unacked_sending_messages_to_failed() {
    let mut chat = ChatState::default();
    submit_user_message(&mut chat, "k-unacked", "hello offline");
    assert!(matches!(
        chat.snapshot().messages[0].delivery,
        ChatDeliveryState::Sending
    ));
    assert!(chat.snapshot().messages[0].pending);

    chat.clear_stream();
    let msg = &chat.snapshot().messages[0];
    assert!(!msg.pending);
    assert!(matches!(msg.delivery, ChatDeliveryState::Failed { .. }));
}

#[test]
fn resolve_attachment_url_normalizes_direct_https_trailing_slash() -> TestResult {
    let blob_id =
        BlobId::new("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")?;
    let blob_path = format!("/v1/blobs/{blob_id}?ticket=secret_123");
    let receipt = BlobPresignReceipt {
        id: blob_id,
        url_path: blob_path.clone(),
        ticket: "secret_123".to_owned(),
        expires_at_ms: 1_700_000_000_000,
        disposition: BlobDisposition::Inline,
    };
    assert_eq!(
        SessionBlobUrls::default()
            .resolve_attachment_url("https://machine.example.com:8443/", &receipt),
        format!("https://machine.example.com:8443{blob_path}")
    );
    Ok(())
}

#[test]
fn protocol_blob_id_and_range_parsers_validate_strictly() -> TestResult {
    let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let expected = format!("sha256:{digest}");
    assert_eq!(
        parse_protocol_blob_id(&format!("/v1/blobs/{expected}"))
            .map_err(|e| format!("valid literal failed: {e}"))?
            .as_str(),
        expected
    );
    assert_eq!(
        parse_protocol_blob_id(&format!("/v1/blobs/sha256%3A{digest}?ignored=1"))
            .map_err(|e| format!("valid percent-encoded colon failed: {e}"))?
            .as_str(),
        expected
    );

    for bad in [
        "/v1/blobs/",
        "/v1/blobs/../etc/passwd",
        "/v1/blobs/sha256:short",
        "/v1/blobs/sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
        "/v1/blobs/md5:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "/v1/other/sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        &format!("/v1/blobs/{expected}/extra"),
    ] {
        assert!(
            parse_protocol_blob_id(bad).is_err(),
            "expected malformed protocol blob path '{bad}' to be rejected"
        );
    }

    assert_eq!(
        parse_protocol_byte_range(None, 100),
        ProtocolByteRangeOutcome::Full
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=0-9"), 100),
        ProtocolByteRangeOutcome::Range { start: 0, end: 9 }
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=10-"), 100),
        ProtocolByteRangeOutcome::Range { start: 10, end: 99 }
    );
    // Bound open-ended video seeks while preserving explicit lengths and WebView fallback.
    let limit = 4 * 1024 * 1024;
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=17-"), 3 * limit),
        ProtocolByteRangeOutcome::Range {
            start: 17,
            end: 16 + limit
        }
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=0-5000000"), 3 * limit),
        ProtocolByteRangeOutcome::Range {
            start: 0,
            end: 5_000_000
        }
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=0-1,3-4"), 3 * limit),
        ProtocolByteRangeOutcome::Full
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=-25"), 100),
        ProtocolByteRangeOutcome::Range { start: 75, end: 99 }
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=100-120"), 100),
        ProtocolByteRangeOutcome::Unsatisfiable
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=50-10"), 100),
        ProtocolByteRangeOutcome::Unsatisfiable
    );
    assert_eq!(
        parse_protocol_byte_range(Some("bytes=0-0"), 0),
        ProtocolByteRangeOutcome::Unsatisfiable
    );
    Ok(())
}
