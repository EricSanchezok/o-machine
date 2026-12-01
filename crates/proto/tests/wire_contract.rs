// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Golden JSON wire contract and zero-copy invariant tests for `proto`.

use std::collections::HashMap;
use std::error::Error;

use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, Event, EventKind, Part, ReasoningBlock, Source};
use proto::wire::{
    CapabilityInbound, CapabilityOutbound, ClientFrame, ControlRequest, ControlResponse,
    ServerFrame, StreamFrame,
};
use proto::{BlobId, Bytes, JobId, SourceId, Value};
use serde_json::json;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn domain_ids_reject_invalid_json_and_share_allocations() -> TestResult {
    for invalid in ["\"\"", "\"   \"", "\"\\n\\t\""] {
        assert!(serde_json::from_str::<SourceId>(invalid).is_err());
        assert!(serde_json::from_str::<BlobId>(invalid).is_err());
        assert!(serde_json::from_str::<JobId>(invalid).is_err());
    }

    let source_id = SourceId::new("feishu:work")?;
    let source_clone = source_id.clone();
    assert!(source_id.ptr_eq(&source_clone));
    assert_eq!(serde_json::to_value(&source_id)?, json!("feishu:work"));

    let mut routes = HashMap::new();
    routes.insert(source_id, "active");
    assert_eq!(routes.get("feishu:work"), Some(&"active"));
    Ok(())
}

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

#[test]
fn data_plane_frames_round_trip_deterministically() -> TestResult {
    let cancel_json = serde_json::to_value(ClientFrame::Cancel)?;
    assert_eq!(cancel_json, json!({ "type": "cancel" }));
    assert_eq!(
        serde_json::from_value::<ClientFrame>(cancel_json)?,
        ClientFrame::Cancel
    );

    let send = ClientFrame::Send {
        idempotency_key: "019384a0-1122-7000-8000-000000000001".to_owned(),
        parts: vec![Part::text("ping")],
        source: Source::new(SourceId::new("cli:mac")?, "cli"),
    };
    let send_val = serde_json::to_value(&send)?;
    assert_eq!(send_val["type"], json!("send"));
    assert_eq!(serde_json::from_value::<ClientFrame>(send_val)?, send);

    let stream_text = ServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::Text {
            text: "streaming delta".to_owned(),
        },
    };
    assert_eq!(
        serde_json::to_value(&stream_text)?,
        json!({
            "type": "stream",
            "turn_id": 7,
            "frame": { "type": "text", "text": "streaming delta" }
        })
    );

    let stream_end_uncommitted = ServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::End { event_id: None },
    };
    assert_eq!(
        serde_json::to_value(&stream_end_uncommitted)?,
        json!({
            "type": "stream",
            "turn_id": 7,
            "frame": { "type": "end" }
        })
    );
    assert_eq!(
        serde_json::from_value::<ServerFrame>(serde_json::to_value(&stream_end_uncommitted)?)?,
        stream_end_uncommitted
    );

    let ack = ServerFrame::Ack {
        idempotency_key: "k1".to_owned(),
        event_id: 100,
    };
    assert_eq!(
        serde_json::from_value::<ServerFrame>(serde_json::to_value(&ack)?)?,
        ack
    );
    Ok(())
}

#[test]
fn control_and_capability_plane_frames_apply_clean_defaults() -> TestResult {
    // Remote nodes omit `scope`, `locks`, and `interrupt_policy` when registering minimal specs.
    let raw_register = json!({
        "type": "register",
        "source": { "id": "node:macbook", "kind": "node" },
        "capabilities": [{
            "name": "desktop_capture",
            "description": "Capture active display screenshot",
            "params_schema": { "type": "object" }
        }]
    });

    let decoded: CapabilityOutbound = serde_json::from_value(raw_register)?;
    let CapabilityOutbound::Register {
        source,
        mut capabilities,
    } = decoded
    else {
        return Err("expected Register variant".into());
    };

    assert_eq!(source.id.as_str(), "node:macbook");
    assert_eq!(capabilities.len(), 1);
    let spec: &mut CapabilitySpec = &mut capabilities[0];
    assert_eq!(spec.scope, None);
    assert_eq!(spec.locks, Vec::<String>::new());
    assert_eq!(spec.interrupt_policy, InterruptPolicy::Cancel);

    // Gateway overwrites scope upon authenticated registration.
    spec.scope = Some(source.id.clone());
    assert_eq!(
        serde_json::to_value(&*spec)?["scope"],
        json!("node:macbook")
    );

    let invoke = CapabilityInbound::Invoke {
        call_id: "c_99".to_owned(),
        name: "desktop_capture".to_owned(),
        args: Value::Object(serde_json::Map::new()),
    };
    assert_eq!(
        serde_json::from_value::<CapabilityInbound>(serde_json::to_value(&invoke)?)?,
        invoke
    );

    let ctrl_req = ControlRequest {
        op: "usage.monthly".to_owned(),
        payload: json!({ "month": "2026-12" }),
    };
    let ctrl_resp = ControlResponse {
        ok: true,
        payload: json!({ "total_cost_usd": 12.45 }),
    };
    assert_eq!(
        serde_json::from_value::<ControlRequest>(serde_json::to_value(&ctrl_req)?)?,
        ctrl_req
    );
    assert_eq!(
        serde_json::from_value::<ControlResponse>(serde_json::to_value(&ctrl_resp)?)?,
        ctrl_resp
    );
    Ok(())
}
