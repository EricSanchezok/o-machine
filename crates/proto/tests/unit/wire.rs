// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane JSON wire framing contracts (`DataClientFrame`, `DataServerFrame`, `Extension*`).

use proto::capability::{AgentExposure, InterruptPolicy};
use proto::control::{ControlActionSpec, ControlServiceSpec};
use proto::event::{Part, Priority, StreamFrame};
use proto::hook::{
    BeforeCapabilityPayload, BeforeCapabilityVerdict, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::runtime::StaticSlot;
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalSpec, SignalTopic};
use proto::wire::{
    ControlRequest, DataClientFrame, DataServerFrame, EXTENSION_PROTOCOL_VERSION,
    ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame,
};
use proto::{Actor, Map, Value};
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
fn extension_register_frame_round_trip() -> TestResult {
    let raw_register = json!({
        "type": "register",
        "protocol_version": EXTENSION_PROTOCOL_VERSION,
        "source": { "id": "node:macbook", "kind": "node" },
        "capability_groups": [{
            "name": "desktop",
            "claim": "Capture screenshots and inspect local display",
            "entries": [{
                "name": "capture",
                "description": "Capture active display screenshot",
                "params_schema": { "type": "object" }
            }]
        }],
        "hooks": [{
            "hook_id": "approval_gate",
            "point": "before_capability",
            "priority": 10,
            "allow_heartbeat": true
        }],
        "signal_filter": { "topics": ["events", "turns"] },
        "signal_specs": [{
            "name": "desktop.display.changed",
            "description": "Emitted when active display geometry changes",
            "payload_schema": { "type": "object" }
        }],
        "control_services": [{
            "namespace": "desktop",
            "description": "Local display control",
            "actions": [{
                "name": "ping",
                "description": "Check desktop bridge health",
                "input_schema": { "type": "object" }
            }]
        }]
    });

    let decoded: ExtensionClientFrame = serde_json::from_value(raw_register)?;
    let ExtensionClientFrame::Register(ExtensionRegistration {
        protocol_version,
        source,
        capability_groups,
        skills,
        hooks,
        signal_filter,
        signal_specs,
        control_services,
    }) = decoded
    else {
        return Err("expected Register variant".into());
    };
    assert_eq!(skills, Vec::new());

    assert_eq!(protocol_version, EXTENSION_PROTOCOL_VERSION);
    assert_eq!(source.id.as_str(), "node:macbook");
    assert_eq!(capability_groups.len(), 1);
    assert_eq!(capability_groups[0].exposure, AgentExposure::Bot);
    assert_eq!(
        capability_groups[0].claim.as_deref(),
        Some("Capture screenshots and inspect local display")
    );
    assert_eq!(
        capability_groups[0].entries[0].interrupt_policy,
        InterruptPolicy::Cancel
    );
    assert_eq!(
        hooks,
        vec![
            HookMeta::new("approval_gate", HookPoint::BeforeCapability)
                .with_priority(10)
                .with_heartbeat(true)
        ]
    );
    assert_eq!(
        signal_filter,
        Some(SignalFilter::topics([
            SignalTopic::Events,
            SignalTopic::Turns
        ]))
    );
    assert_eq!(
        signal_specs,
        vec![
            SignalSpec::new("desktop.display.changed")
                .with_description("Emitted when active display geometry changes")
                .with_payload_schema(json!({ "type": "object" }))
        ]
    );
    assert_eq!(
        control_services,
        vec![
            ControlServiceSpec::new("desktop")
                .with_description("Local display control")
                .with_actions(vec![
                    ControlActionSpec::new("ping", "Check desktop bridge health")
                        .with_input_schema(json!({ "type": "object" }))
                ])
        ]
    );
    Ok(())
}

#[test]
fn static_slot_exposure_and_control_request_parent_call_id_round_trip() -> TestResult {
    // StaticSlot defaults to `AgentExposure::Both` when omitted and round-trips explicit exposure.
    let legacy_slot: StaticSlot = serde_json::from_value(json!({
        "slot_id": "global",
        "content": "UTC+8"
    }))?;
    assert_eq!(legacy_slot.exposure, AgentExposure::Both);
    let fg_slot = StaticSlot::new("persona", "FG only").with_exposure(AgentExposure::Foreground);
    let fg_rt: StaticSlot = serde_json::from_value(serde_json::to_value(&fg_slot)?)?;
    assert_eq!(fg_rt, fg_slot);

    // ControlRequest optional parent_call_id & parent_signal_id omit when None and round-trip when present.
    let plain_req: ControlRequest = serde_json::from_value(json!({ "op": "status" }))?;
    assert_eq!(plain_req.parent_call_id, None);
    assert_eq!(plain_req.parent_signal_id, None);
    let chained = ControlRequest {
        op: "scheduler.upsert".to_owned(),
        payload: json!({ "id": "job-1" }),
        parent_call_id: Some("ctrl_1_9".to_owned()),
        parent_signal_id: Some("sig_abcd1234_7".to_owned()),
    };
    let chained_rt: ControlRequest = serde_json::from_value(serde_json::to_value(&chained)?)?;
    assert_eq!(chained_rt, chained);
    assert!(
        serde_json::from_value::<ControlRequest>(json!({ "op": "status", "unknown_field": 1 }))
            .is_err(),
        "ControlRequest must reject unknown fields"
    );
    Ok(())
}

#[test]
fn extension_upcall_frames_round_trip() -> TestResult {
    let bot_actor = Actor::Bot {
        id: proto::BotId::new("bot_coder")?,
        name: "coder".to_owned(),
        role: None,
        hop: 0,
    };
    assert_eq!(
        bot_actor.bot_id().map(proto::BotId::as_str),
        Some("bot_coder")
    );
    assert_eq!(bot_actor.bot_name(), Some("coder"));

    let ctrl_actor = Actor::Control {
        source_id: proto::SourceId::new("cli:laptop")?,
    };
    assert_eq!(
        ctrl_actor.source_id().map(proto::SourceId::as_str),
        Some("cli:laptop")
    );

    let hook_input = HookInput::BeforeCapability(BeforeCapabilityPayload {
        actor: Actor::Foreground,
        call_id: "c_99".to_owned(),
        name: "send".to_owned(),
        args: json!({ "text": "hi" }),
    });
    assert_eq!(hook_input.actor(), Some(&Actor::Foreground));

    let server_frames = vec![
        ExtensionServerFrame::Registered {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            epoch: 3,
        },
        ExtensionServerFrame::CapabilityInvoke {
            call_id: "c_99".to_owned(),
            actor: bot_actor,
            group: "desktop".to_owned(),
            name: "capture".to_owned(),
            args: Value::Object(serde_json::Map::new()),
        },
        ExtensionServerFrame::HookInvoke {
            call_id: "h_1".to_owned(),
            hook_id: "approval_gate".to_owned(),
            input: hook_input,
        },
        ExtensionServerFrame::Signal {
            signal: Signal::BotStatusChanged {
                bot_id: proto::BotId::new("bot_coder")?,
                name: "coder".to_owned(),
                status: proto::store::BotStatus::Closed,
                status_note: Some("archived".to_owned()),
            },
        },
        ExtensionServerFrame::Shutdown {
            reason: "supervisor stopping".to_owned(),
        },
        ExtensionServerFrame::ConfigChanged { revision: 7 },
        ExtensionServerFrame::SignalLagged {
            channel: SignalChannel::Stream,
            skipped: 4,
        },
        ExtensionServerFrame::ControlInvoke {
            call_id: "ctrl_1".to_owned(),
            actor: ctrl_actor,
            namespace: "desktop".to_owned(),
            action: "ping".to_owned(),
            payload: json!({}),
            parent_signal_id: Some("sig_1".to_owned()),
        },
    ];
    for frame in server_frames {
        assert_eq!(
            serde_json::from_value::<ExtensionServerFrame>(serde_json::to_value(&frame)?)?,
            frame
        );
    }

    let client_frames = vec![
        ExtensionClientFrame::HookResult {
            call_id: "h_1".to_owned(),
            output: Some(HookOutput::BeforeCapability(BeforeCapabilityVerdict::Allow)),
            error: None,
        },
        ExtensionClientFrame::ControlResult {
            call_id: "ctrl_1".to_owned(),
            ok: true,
            payload: json!({ "pong": true }),
        },
    ];
    for frame in client_frames {
        assert_eq!(
            serde_json::from_value::<ExtensionClientFrame>(serde_json::to_value(&frame)?)?,
            frame
        );
    }
    Ok(())
}

#[test]
fn token_lifecycle_dtos_round_trip_and_redact_secrets_in_debug() -> TestResult {
    let summary = proto::TokenSummary {
        id: "tok_abc123".to_owned(),
        persisted: true,
        policy: proto::TokenPolicy::control_only(proto::SourceId::new("ci:deploy")?)
            .with_label("CI runner"),
        created_at: Some(1_700_000_000_000),
        last_used_at: Some(1_700_000_005_000),
        expires_at: Some(1_700_003_600_000),
    };
    let created = proto::CreatedToken {
        token: "om_tok_super_secret_value".to_owned(),
        summary: summary.clone(),
    };
    let dbg_created = format!("{created:?}");
    assert!(!dbg_created.contains("om_tok_super_secret_value"));
    assert!(dbg_created.contains("[REDACTED]"));
    assert_eq!(
        serde_json::from_value::<proto::CreatedToken>(serde_json::to_value(&created)?)?,
        created
    );

    let rotated = proto::RotatedToken {
        token: "om_tok_rotated_secret_value".to_owned(),
        summary,
        previous_id: "tok_old".to_owned(),
        previous_expires_at: Some(1_700_000_060_000),
    };
    let dbg_rotated = format!("{rotated:?}");
    assert!(!dbg_rotated.contains("om_tok_rotated_secret_value"));
    assert!(dbg_rotated.contains("[REDACTED]"));
    assert_eq!(
        serde_json::from_value::<proto::RotatedToken>(serde_json::to_value(&rotated)?)?,
        rotated
    );

    // Older TokenSummary JSON without timestamp fields deserializes cleanly.
    let legacy: proto::TokenSummary = serde_json::from_value(json!({
        "id": "tok_legacy",
        "persisted": true,
        "policy": {
            "source_id": "cli:old",
            "planes": { "data": true, "control": true, "extension": false }
        }
    }))?;
    assert_eq!(legacy.created_at, None);
    assert_eq!(legacy.last_used_at, None);
    assert_eq!(legacy.expires_at, None);
    Ok(())
}
