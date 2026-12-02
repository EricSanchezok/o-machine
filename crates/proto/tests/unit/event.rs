// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Golden schemas and zero-copy buffer invariants for `Part`, `BlobData`, and `Event`.

use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, BlobData, Event, EventKind, Part, ReasoningBlock, Source};
use proto::{BlobId, Bytes, JobId, SourceId};
use serde_json::json;

use crate::TestResult;

#[test]
fn blob_data_clones_bytes_without_copying_buffer() {
    let raw = Bytes::from_static(b"\x89PNG\r\n\x1a\npayload");
    let blob = BlobData::new("image/png", Some("screen.png".to_owned()), raw);
    let cloned = blob.clone();

    assert_eq!(blob, cloned);
    assert_eq!(blob.bytes.as_ptr(), cloned.bytes.as_ptr());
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
fn main_and_subtask_timeline_events_match_golden_schema() -> TestResult {
    let source = {
        let mut s = Source::new(SourceId::new("feishu:work")?, "im");
        s.meta.insert("chat_id".to_owned(), json!("oc_9988"));
        s
    };

    let assistant_event = Event {
        id: 42,
        job_id: None,
        source: Some(source),
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("Dispatched background check.")],
            reasoning: vec![ReasoningBlock {
                text: Some("Inspecting server metrics in WorkerPool.".to_owned()),
                signature: Some("sig_v1_abc".to_owned()),
            }],
            calls: vec![CapabilityCall {
                call_id: "call_01".to_owned(),
                name: "dispatch".to_owned(),
                target: Some(SourceId::new("node:devbox")?),
                args: json!({ "goal": "check gpu utilization" }),
            }],
        }),
        interrupted: false,
        created_at: 1_764_590_000_000,
    };

    let wire_json = serde_json::to_value(&assistant_event)?;
    assert_eq!(
        wire_json,
        json!({
            "id": 42,
            "source": {
                "id": "feishu:work",
                "kind": "im",
                "meta": { "chat_id": "oc_9988" }
            },
            "kind": {
                "type": "assistant",
                "parts": [{ "type": "text", "text": "Dispatched background check." }],
                "reasoning": [{
                    "text": "Inspecting server metrics in WorkerPool.",
                    "signature": "sig_v1_abc"
                }],
                "calls": [{
                    "call_id": "call_01",
                    "name": "dispatch",
                    "target": "node:devbox",
                    "args": { "goal": "check gpu utilization" }
                }]
            },
            "created_at": 1_764_590_000_000_i64
        })
    );
    assert_eq!(serde_json::from_value::<Event>(wire_json)?, assistant_event);

    let subtask_step = Event {
        id: 43,
        job_id: Some(JobId::new("job_01")?),
        source: None,
        kind: EventKind::CapabilityResult {
            call_id: "call_bash_1".to_owned(),
            parts: vec![Part::text("GPU 0: 98%")],
            is_error: false,
        },
        interrupted: true,
        created_at: 1_764_590_001_200,
    };

    let step_json = serde_json::to_value(&subtask_step)?;
    assert_eq!(step_json["job_id"], json!("job_01"));
    assert_eq!(step_json["interrupted"], json!(true));
    assert!(step_json.get("source").is_none());
    assert_eq!(serde_json::from_value::<Event>(step_json)?, subtask_step);
    Ok(())
}
