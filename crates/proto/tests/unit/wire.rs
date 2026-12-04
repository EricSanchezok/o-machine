// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane JSON wire framing contracts (`DataClientFrame`, `DataServerFrame`, `Control*`, `Capability*`).

use proto::capability::{CapabilityExposure, InterruptPolicy};
use proto::event::{Part, Priority};
use proto::wire::{
    CapabilityNodeFrame, CapabilityServerFrame, ControlRequest, ControlResponse, DataClientFrame,
    DataServerFrame, StreamFrame,
};
use proto::{Map, Value};
use serde_json::json;

use crate::TestResult;

#[test]
fn data_plane_frames_apply_high_default_priority_and_round_trip() -> TestResult {
    let cancel_json = serde_json::to_value(DataClientFrame::Cancel)?;
    assert_eq!(cancel_json, json!({ "type": "cancel" }));
    assert_eq!(
        serde_json::from_value::<DataClientFrame>(cancel_json)?,
        DataClientFrame::Cancel
    );

    let send_without_priority: DataClientFrame = serde_json::from_value(json!({
        "type": "send",
        "idempotency_key": "019384a0-1122-7000-8000-000000000001",
        "parts": [{ "type": "text", "text": "ping" }]
    }))?;
    assert_eq!(
        send_without_priority,
        DataClientFrame::Send {
            idempotency_key: "019384a0-1122-7000-8000-000000000001".to_owned(),
            parts: vec![Part::text("ping")],
            priority: Priority::High,
            meta: Map::new(),
        }
    );

    let mut meta = Map::new();
    meta.insert("chat_id".to_owned(), json!("oc_123"));
    let send_with_meta = DataClientFrame::Send {
        idempotency_key: "k-meta".to_owned(),
        parts: vec![Part::text("hello")],
        priority: Priority::Urgent,
        meta,
    };
    assert_eq!(
        serde_json::from_value::<DataClientFrame>(serde_json::to_value(&send_with_meta)?)?,
        send_with_meta
    );

    let stream_call = DataServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::CapabilityCall {
            call_id: "c_1".to_owned(),
            name: "spawn".to_owned(),
            args: json!({ "name": "mc-bot", "role": "Minecraft" }),
        },
    };
    assert_eq!(
        serde_json::from_value::<DataServerFrame>(serde_json::to_value(&stream_call)?)?,
        stream_call
    );

    let stream_result = DataServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::CapabilityResult {
            call_id: "c_1".to_owned(),
            name: "spawn".to_owned(),
            parts: vec![Part::text("{\"bot_id\":\"bot_1\"}")],
            is_error: false,
        },
    };
    assert_eq!(
        serde_json::from_value::<DataServerFrame>(serde_json::to_value(&stream_result)?)?,
        stream_result
    );

    let stream_err = DataServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::Error {
            code: "oracle_rate_limited".to_owned(),
            message: "429 Too Many Requests".to_owned(),
            retryable: true,
        },
    };
    assert_eq!(
        serde_json::from_value::<DataServerFrame>(serde_json::to_value(&stream_err)?)?,
        stream_err
    );

    let ack = DataServerFrame::Ack {
        idempotency_key: "k1".to_owned(),
        event_id: 100,
    };
    assert_eq!(
        serde_json::from_value::<DataServerFrame>(serde_json::to_value(&ack)?)?,
        ack
    );
    Ok(())
}

#[test]
fn control_and_capability_plane_group_frames_round_trip() -> TestResult {
    let raw_register = json!({
        "type": "register",
        "source": { "id": "node:macbook", "kind": "node" },
        "groups": [{
            "name": "desktop",
            "claim": "Capture screenshots and inspect local display",
            "entries": [{
                "name": "capture",
                "description": "Capture active display screenshot",
                "params_schema": { "type": "object" }
            }]
        }]
    });

    let decoded: CapabilityNodeFrame = serde_json::from_value(raw_register)?;
    let CapabilityNodeFrame::Register { source, groups } = decoded else {
        return Err("expected Register variant".into());
    };

    assert_eq!(source.id.as_str(), "node:macbook");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].exposure, CapabilityExposure::Bot);
    assert_eq!(
        groups[0].claim.as_deref(),
        Some("Capture screenshots and inspect local display")
    );
    assert_eq!(
        groups[0].entries[0].interrupt_policy,
        InterruptPolicy::Cancel
    );

    let invoke = CapabilityServerFrame::Invoke {
        call_id: "c_99".to_owned(),
        group: "desktop".to_owned(),
        name: "capture".to_owned(),
        args: Value::Object(serde_json::Map::new()),
    };
    assert_eq!(
        serde_json::from_value::<CapabilityServerFrame>(serde_json::to_value(&invoke)?)?,
        invoke
    );

    let ctrl_req = ControlRequest {
        op: "bot.query".to_owned(),
        payload: json!({ "status": "running" }),
    };
    let ctrl_resp = ControlResponse {
        ok: true,
        payload: json!({ "bots": [] }),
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
