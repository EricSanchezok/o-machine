// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane JSON wire framing contracts (`ClientFrame`, `ServerFrame`, `Control*`, `Capability*`).

use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{Part, Source};
use proto::wire::{
    CapabilityInbound, CapabilityOutbound, ClientFrame, ControlRequest, ControlResponse,
    ServerFrame, StreamFrame,
};
use proto::{SourceId, Value};
use serde_json::json;

use crate::TestResult;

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

    let stream_err = ServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::Error {
            code: "oracle_rate_limited".to_owned(),
            message: "429 Too Many Requests".to_owned(),
            retryable: true,
        },
    };
    assert_eq!(
        serde_json::to_value(&stream_err)?,
        json!({
            "type": "stream",
            "turn_id": 7,
            "frame": {
                "type": "error",
                "code": "oracle_rate_limited",
                "message": "429 Too Many Requests",
                "retryable": true
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<ServerFrame>(serde_json::to_value(&stream_err)?)?,
        stream_err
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

    let progress = CapabilityOutbound::InvokeProgress {
        call_id: "c_99".to_owned(),
        message: Some("epoch 3/20".to_owned()),
    };
    assert_eq!(
        serde_json::to_value(&progress)?,
        json!({
            "type": "invoke_progress",
            "call_id": "c_99",
            "message": "epoch 3/20"
        })
    );
    assert_eq!(
        serde_json::from_value::<CapabilityOutbound>(json!({
            "type": "invoke_progress",
            "call_id": "c_99"
        }))?,
        CapabilityOutbound::InvokeProgress {
            call_id: "c_99".to_owned(),
            message: None,
        }
    );

    let ctrl_req = ControlRequest {
        op: "usage.summary".to_owned(),
        payload: json!({ "caller_prefix": "foreground" }),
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
