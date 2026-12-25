// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane JSON wire framing contracts (`DataClientFrame`, `DataServerFrame`, `Extension*`).

use proto::Map;
use proto::capability::{AgentExposure, InterruptPolicy};
use proto::control::{ControlActionSpec, ControlServiceSpec};
use proto::event::{Part, Priority};
use proto::hook::{HookMeta, HookPoint};
use proto::runtime::StaticSlot;
use proto::signal::{SignalFilter, SignalSpec, SignalTopic};
use proto::wire::{
    ControlRequest, DataClientFrame, EXTENSION_PROTOCOL_VERSION, ExtensionClientFrame,
    ExtensionRegistration,
};
use serde_json::json;

use crate::TestResult;

#[test]
fn data_plane_frames_apply_high_default_priority_and_golden_tags() -> TestResult {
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
            reply_to: None,
            meta: Map::new(),
        }
    );

    let send_with_reply = DataClientFrame::Send {
        idempotency_key: "019384a0-1122-7000-8000-000000000002".to_owned(),
        parts: vec![Part::text("follow up")],
        priority: Priority::High,
        reply_to: Some(42),
        meta: Map::new(),
    };
    let reply_json = serde_json::to_value(&send_with_reply)?;
    assert_eq!(reply_json["reply_to"], json!(42));
    assert_eq!(
        serde_json::from_value::<DataClientFrame>(reply_json)?,
        send_with_reply
    );
    Ok(())
}

fn sample_register_json() -> serde_json::Value {
    json!({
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
            "interface": "workspace@1.0",
            "description": "Local display control",
            "actions": [{
                "name": "ping",
                "description": "Check desktop bridge health",
                "input_schema": { "type": "object" }
            }]
        }],
        "name": "MacBook Node",
        "description": "Local desktop companion node",
        "version": "1.2.3",
        "platform": "macos-aarch64"
    })
}

#[test]
fn extension_register_frame_round_trip() -> TestResult {
    let decoded: ExtensionClientFrame = serde_json::from_value(sample_register_json())?;
    let ExtensionClientFrame::Register(reg) = decoded else {
        return Err("expected Register variant".into());
    };
    let ExtensionRegistration {
        protocol_version,
        api_level,
        features,
        source,
        name,
        description,
        version,
        platform,
        capability_groups,
        skills,
        hooks,
        signal_filter,
        signal_specs,
        control_services,
    } = *reg;
    assert_eq!(protocol_version, EXTENSION_PROTOCOL_VERSION);
    assert_eq!(api_level, proto::wire::EXTENSION_API_LEVEL);
    assert!(features.is_empty());
    assert_eq!(source.id.as_str(), "node:macbook");
    assert_eq!(name.as_deref(), Some("MacBook Node"));
    assert_eq!(description.as_deref(), Some("Local desktop companion node"));
    assert_eq!(version.as_deref(), Some("1.2.3"));
    assert_eq!(platform.as_deref(), Some("macos-aarch64"));
    assert_eq!(skills, Vec::new());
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
                .with_interface(proto::InterfaceContract::parse("workspace@1.0")?)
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

#[test]
fn client_surface_control_dtos_and_reserved_names_round_trip() -> TestResult {
    use proto::control::{ControlListRequest, ControlListScope};
    use proto::{ExtensionId, HOST_CONTROL_NAMESPACE};

    assert_eq!(HOST_CONTROL_NAMESPACE, "host");
    assert!(proto::permissions::RESERVED_CONTROL_NAMESPACES.contains(&"host"));
    assert!(!proto::permissions::is_valid_control_namespace("host"));
    for reserved in ["timeline", "host", "state", "trace", "hook"] {
        assert!(
            ExtensionId::new(reserved).is_err(),
            "reserved CLI command '{reserved}' must not be a valid ExtensionId"
        );
    }

    let default_list: ControlListRequest = serde_json::from_value(json!({}))?;
    assert_eq!(default_list.scope, ControlListScope::All);
    assert_eq!(default_list.namespace, None);
    assert!(serde_json::from_value::<ControlListRequest>(json!({ "extra": 1 })).is_err());
    Ok(())
}

#[test]
fn capability_detach_feature_and_server_frame_round_trip() -> TestResult {
    use proto::ExtensionFeature;
    use proto::wire::ExtensionServerFrame;

    assert_eq!(
        ExtensionFeature::CapabilityDetach.as_str(),
        "capability_detach"
    );
    assert_eq!(
        ExtensionFeature::from_wire_name("capability_detach"),
        Some(ExtensionFeature::CapabilityDetach)
    );
    assert!(ExtensionFeature::supported_wire_names().contains("capability_detach"));

    let reg = ExtensionRegistration::new(proto::event::Source::new(
        proto::SourceId::new("ext:ws")?,
        "extension",
    ));
    assert!(reg.features.contains("capability_detach"));

    let frame = ExtensionServerFrame::CapabilityDetach {
        call_id: "cap_1_7".to_owned(),
    };
    let encoded = serde_json::to_value(&frame)?;
    assert_eq!(
        encoded,
        json!({ "type": "capability_detach", "call_id": "cap_1_7" })
    );
    assert_eq!(
        serde_json::from_value::<ExtensionServerFrame>(encoded)?,
        frame
    );

    assert_eq!(ExtensionFeature::SlotQuota16k.as_str(), "slot_quota_16k");
    assert_eq!(
        ExtensionFeature::from_wire_name("slot_quota_16k"),
        Some(ExtensionFeature::SlotQuota16k)
    );
    assert!(ExtensionFeature::supported_wire_names().contains("slot_quota_16k"));
    assert!(reg.features.contains("slot_quota_16k"));
    assert_eq!(
        proto::runtime::effective_slot_bytes_quota(&reg.features),
        proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION
    );
    let legacy_features = std::collections::BTreeSet::from(["capability_detach".to_owned()]);
    assert_eq!(
        proto::runtime::effective_slot_bytes_quota(&legacy_features),
        proto::runtime::LEGACY_MAX_SLOT_BYTES_PER_EXTENSION
    );
    Ok(())
}
