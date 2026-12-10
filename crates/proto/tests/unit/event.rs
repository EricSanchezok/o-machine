// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Golden schemas and ordering invariants for `Priority`, `EventStream`, `Part`, and `Event`.

use proto::capability::CapabilityCall;
use proto::event::{
    AssistantTurn, Event, EventKind, EventStream, Part, Priority, ReasoningBlock, Source,
};
use proto::{BlobId, BotId, SourceId};
use serde_json::json;

use crate::TestResult;

#[test]
fn priority_ordering_and_default_hold() -> TestResult {
    assert!(Priority::Urgent > Priority::High);
    assert!(Priority::High > Priority::Normal);
    assert!(Priority::Normal > Priority::Low);
    assert_eq!(Priority::default(), Priority::Normal);
    assert_eq!(serde_json::to_value(Priority::Urgent)?, json!("urgent"));
    Ok(())
}

#[test]
fn part_golden_wire_shapes_round_trip() -> TestResult {
    let blob_id = BlobId::new("sha256:9f86d081884c7d659a2feaa0c55ad015")?;

    let text = Part::text("hello o-machine");
    assert_eq!(
        serde_json::to_value(&text)?,
        json!({ "type": "text", "text": "hello o-machine" })
    );

    let blob = Part::blob(blob_id, "audio/ogg", None);
    assert_eq!(
        serde_json::to_value(&blob)?,
        json!({
            "type": "blob",
            "id": "sha256:9f86d081884c7d659a2feaa0c55ad015",
            "mime": "audio/ogg"
        })
    );

    let data = Part::data("approval_request", json!({ "call_id": "c_1" }));
    assert_eq!(
        serde_json::to_value(&data)?,
        json!({
            "type": "data",
            "kind": "approval_request",
            "payload": { "call_id": "c_1" }
        })
    );
    Ok(())
}

#[test]
fn three_timeline_events_match_golden_schema() -> TestResult {
    let fg_event = Event {
        id: 42,
        stream: EventStream::Foreground,
        source: None,
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("Delegating Minecraft task to bot.")],
            reasoning: vec![ReasoningBlock {
                text: Some("Spawning mc-companion.".to_owned()),
                signature: Some("sig_v1_abc".to_owned()),
            }],
            calls: vec![CapabilityCall::new(
                "call_01",
                "spawn",
                json!({ "name": "mc-companion", "role": "Play Minecraft" }),
            )],
        }),
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at: 1_764_590_000_000,
    };
    let fg_json = serde_json::to_value(&fg_event)?;
    assert_eq!(fg_json["stream"], json!({ "type": "foreground" }));
    assert!(fg_json.get("idempotency_key").is_none());
    assert!(fg_json.get("reply_to").is_none());
    assert_eq!(serde_json::from_value::<Event>(fg_json)?, fg_event);

    let bot_event = Event {
        id: 43,
        stream: EventStream::Bot(BotId::new("bot_01")?),
        source: None,
        kind: EventKind::CapabilityResult {
            call_id: "call_mc_1".to_owned(),
            parts: vec![Part::text("Joined world at (120, 64, -40)")],
            is_error: false,
        },
        interrupted: true,
        idempotency_key: Some("idem-bot-43".to_owned()),
        reply_to: None,
        created_at: 1_764_590_001_200,
    };
    let bot_json = serde_json::to_value(&bot_event)?;
    assert_eq!(bot_json["stream"], json!({ "type": "bot", "id": "bot_01" }));
    assert_eq!(bot_json["interrupted"], json!(true));
    assert_eq!(bot_json["idempotency_key"], json!("idem-bot-43"));
    assert_eq!(serde_json::from_value::<Event>(bot_json)?, bot_event);

    let src_id = SourceId::new("feishu:work")?;
    let mut source = Source::new(src_id.clone(), "im");
    source.meta.insert("chat_id".to_owned(), json!("oc_9988"));
    let ch_event = Event {
        id: 44,
        stream: EventStream::Channel(src_id),
        source: Some(source),
        kind: EventKind::User {
            parts: vec![Part::text("ping")],
        },
        interrupted: false,
        idempotency_key: Some("idem-ch-44".to_owned()),
        reply_to: Some(41),
        created_at: 1_764_590_002_000,
    };
    let ch_json = serde_json::to_value(&ch_event)?;
    assert_eq!(
        ch_json["stream"],
        json!({ "type": "channel", "id": "feishu:work" })
    );
    assert_eq!(ch_json["idempotency_key"], json!("idem-ch-44"));
    assert_eq!(ch_json["reply_to"], json!(41));
    assert_eq!(serde_json::from_value::<Event>(ch_json)?, ch_event);

    // Foreground event.append internal "{len}:{source_id}:{raw_key}" prefix unwraps deterministically.
    let ext_src = Source::new(SourceId::new("ext:telegram")?, "im");
    let scoped = format!("{}:{}:msg-99", ext_src.id.as_str().len(), ext_src.id);
    assert_eq!(
        proto::event::expose_event_idempotency_key(
            &EventStream::Foreground,
            Some(&ext_src),
            Some(&scoped),
        ),
        Some("msg-99".to_owned())
    );
    assert_eq!(
        proto::event::expose_event_idempotency_key(
            &EventStream::Channel(ext_src.id.clone()),
            Some(&ext_src),
            Some(&scoped),
        ),
        Some(scoped)
    );
    Ok(())
}
