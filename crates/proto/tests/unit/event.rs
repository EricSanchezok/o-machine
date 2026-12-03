// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Golden schemas and ordering invariants for `Priority`, `EventStream`, `Part`, `BlobData`, and `Event`.

use proto::capability::CapabilityCall;
use proto::event::{
    AssistantTurn, BlobData, Event, EventKind, EventStream, Part, Priority, ReasoningBlock, Source,
};
use proto::{BlobId, BotId, Bytes, SourceId};
use serde_json::json;

use crate::TestResult;

#[test]
fn priority_ordering_and_blob_zero_copy_invariants_hold() -> TestResult {
    assert!(Priority::Urgent > Priority::High);
    assert!(Priority::High > Priority::Normal);
    assert!(Priority::Normal > Priority::Low);
    assert_eq!(Priority::default(), Priority::Normal);
    assert_eq!(serde_json::to_value(Priority::Urgent)?, json!("urgent"));

    let raw = Bytes::from_static(b"\x89PNG\r\n\x1a\npayload");
    let blob = BlobData::new("image/png", Some("screen.png".to_owned()), raw);
    let cloned = blob.clone();
    assert_eq!(blob, cloned);
    assert_eq!(blob.bytes.as_ptr(), cloned.bytes.as_ptr());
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
    let encoded = serde_json::to_string(&data)?;
    let decoded: Part = serde_json::from_str(&encoded)?;
    assert_eq!(decoded, data);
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
            calls: vec![CapabilityCall {
                call_id: "call_01".to_owned(),
                name: "spawn".to_owned(),
                args: json!({ "name": "mc-companion", "role": "Play Minecraft" }),
            }],
        }),
        interrupted: false,
        created_at: 1_764_590_000_000,
    };
    let fg_json = serde_json::to_value(&fg_event)?;
    assert_eq!(fg_json["stream"], json!({ "type": "foreground" }));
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
        created_at: 1_764_590_001_200,
    };
    let bot_json = serde_json::to_value(&bot_event)?;
    assert_eq!(bot_json["stream"], json!({ "type": "bot", "id": "bot_01" }));
    assert_eq!(bot_json["interrupted"], json!(true));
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
        created_at: 1_764_590_002_000,
    };
    let ch_json = serde_json::to_value(&ch_event)?;
    assert_eq!(
        ch_json["stream"],
        json!({ "type": "channel", "id": "feishu:work" })
    );
    assert_eq!(serde_json::from_value::<Event>(ch_json)?, ch_event);
    Ok(())
}
