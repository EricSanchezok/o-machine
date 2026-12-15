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
    use proto::control::{
        BlobDisposition, BlobPresignReceipt, BlobPresignRequest, ControlListRequest,
        ControlListScope, TokenWhoami,
    };
    use proto::{BlobId, ExtensionId, HOST_CONTROL_NAMESPACE, PlaneAccess, SourceId};

    assert_eq!(HOST_CONTROL_NAMESPACE, "host");
    assert!(proto::permissions::RESERVED_CONTROL_NAMESPACES.contains(&"host"));
    assert!(!proto::permissions::is_valid_control_namespace("host"));
    for reserved in ["timeline", "host", "state", "trace", "hook"] {
        assert!(
            ExtensionId::new(reserved).is_err(),
            "reserved CLI command '{reserved}' must not be a valid ExtensionId"
        );
    }

    let whoami = TokenWhoami {
        token_id: "tok_123".to_owned(),
        source_id: SourceId::new("cli:mac")?,
        label: Some("Mac".to_owned()),
        planes: PlaneAccess::FULL,
        extension: None,
        created_at: Some(1_700_000_000_000),
        expires_at: None,
        machine_id: None,
    };
    assert_eq!(
        serde_json::from_value::<TokenWhoami>(serde_json::to_value(&whoami)?)?,
        whoami
    );

    let default_list: ControlListRequest = serde_json::from_value(json!({}))?;
    assert_eq!(default_list.scope, ControlListScope::All);
    assert_eq!(default_list.namespace, None);
    assert!(serde_json::from_value::<ControlListRequest>(json!({ "extra": 1 })).is_err());

    let blob_id =
        BlobId::new("sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")?;
    let presign_req = BlobPresignRequest {
        id: blob_id.clone(),
        ttl_secs: Some(45),
        disposition: BlobDisposition::Attachment,
    };
    assert_eq!(
        serde_json::from_value::<BlobPresignRequest>(serde_json::to_value(&presign_req)?)?,
        presign_req
    );
    let presign_receipt = BlobPresignReceipt {
        id: blob_id,
        url_path: "/v1/blobs/sha256:bbb?ticket=t1".to_owned(),
        ticket: "t1".to_owned(),
        expires_at_ms: 1_700_000_045_000,
        disposition: BlobDisposition::Attachment,
    };
    assert_eq!(
        serde_json::from_value::<BlobPresignReceipt>(serde_json::to_value(&presign_receipt)?)?,
        presign_receipt
    );
    verify_timeline_event_and_doctor_dtos()?;
    Ok(())
}

fn verify_timeline_event_and_doctor_dtos() -> TestResult {
    use proto::control::{
        ChannelLedgerSummary, SurfaceCapabilitySummary, SurfaceSlotSummary, TimelineCompactReceipt,
        TimelineCompactRequest, TimelineContextSnapshot, TimelineSurfaceSnapshot,
    };
    use proto::{Actor, ReasoningEffort, SourceId};

    let ctx_snap = TimelineContextSnapshot {
        timeline: "foreground".to_owned(),
        model: "smart".to_owned(),
        reasoning_effort: Some(ReasoningEffort::Medium),
        estimated_tokens: 1_234,
        max_context_tokens: Some(128_000),
        usage_pct: Some(1),
        uncompacted_events: 8,
        compacted_through_id: 12,
        compacted_summary_bytes: 64,
        compacted_summary: Some("rolling summary".to_owned()),
    };
    assert_eq!(
        serde_json::from_value::<TimelineContextSnapshot>(serde_json::to_value(&ctx_snap)?)?,
        ctx_snap
    );

    let compact_req = TimelineCompactRequest {
        timeline: "foreground".to_owned(),
        keep_recent: Some(2),
        instructions: Some("keep file paths".to_owned()),
    };
    assert_eq!(
        serde_json::from_value::<TimelineCompactRequest>(serde_json::to_value(&compact_req)?)?,
        compact_req
    );
    let compact_receipt = TimelineCompactReceipt {
        timeline: "foreground".to_owned(),
        compacted: true,
        before_tokens: 4_000,
        after_tokens: 1_200,
        compacted_through_id: 20,
        summary_bytes: 180,
    };
    assert_eq!(
        serde_json::from_value::<TimelineCompactReceipt>(serde_json::to_value(&compact_receipt)?)?,
        compact_receipt
    );

    let surface_snap = TimelineSurfaceSnapshot {
        timeline: "foreground".to_owned(),
        actor: Actor::Foreground,
        model: "smart".to_owned(),
        reasoning_effort: None,
        capabilities: vec![SurfaceCapabilitySummary {
            name: "send".to_owned(),
            group: "kernel".to_owned(),
            description: "Send a reply".to_owned(),
        }],
        cli_capabilities: Vec::new(),
        group_instructions_count: 1,
        bot_claims: Vec::new(),
        skills: Vec::new(),
        hooks: Vec::new(),
        static_slots: vec![SurfaceSlotSummary {
            slot_id: "persona".to_owned(),
            exposure: proto::capability::AgentExposure::Both,
            bytes: 32,
        }],
        model_routes: vec!["smart".to_owned()],
        static_prompt_bytes: 512,
        estimated_static_tokens: 128,
        static_prompt: Some("# Protocol".to_owned()),
    };
    assert_eq!(
        serde_json::from_value::<TimelineSurfaceSnapshot>(serde_json::to_value(&surface_snap)?)?,
        surface_snap
    );

    let channel = ChannelLedgerSummary {
        source_id: SourceId::new("cli:mac")?,
        online: true,
        last_event_id: Some(7),
        last_event_at_ms: Some(1_700_000_000_000),
        event_count: 4,
    };
    assert_eq!(
        serde_json::from_value::<ChannelLedgerSummary>(serde_json::to_value(&channel)?)?,
        channel
    );
    verify_event_and_doctor_dtos()
}

fn verify_event_and_doctor_dtos() -> TestResult {
    use proto::control::{
        DoctorCheck, DoctorReport, DoctorStatus, EventGetRequest, EventGetResponse,
        EventSearchPage, EventSearchRequest,
    };

    let get_req = EventGetRequest {
        timeline: "foreground".to_owned(),
        event_id: 5,
        around: 2,
    };
    assert_eq!(
        serde_json::from_value::<EventGetRequest>(serde_json::to_value(&get_req)?)?,
        get_req
    );
    let get_resp = EventGetResponse {
        event: None,
        context: Vec::new(),
    };
    assert_eq!(
        serde_json::from_value::<EventGetResponse>(serde_json::to_value(&get_resp)?)?,
        get_resp
    );

    let search_req = EventSearchRequest {
        timeline: "foreground".to_owned(),
        query: Some("deploy".to_owned()),
        kinds: vec!["user".to_owned()],
        since_ms: Some(100),
        until_ms: Some(200),
        before_id: Some(99),
        limit: Some(25),
    };
    assert_eq!(
        serde_json::from_value::<EventSearchRequest>(serde_json::to_value(&search_req)?)?,
        search_req
    );
    let search_page = EventSearchPage {
        events: Vec::new(),
        has_more: false,
    };
    assert_eq!(
        serde_json::from_value::<EventSearchPage>(serde_json::to_value(&search_page)?)?,
        search_page
    );

    let report = DoctorReport {
        data_dir: "/var/lib/oms".to_owned(),
        overall_ok: true,
        passed: 2,
        warned: 1,
        failed: 0,
        checks: vec![
            DoctorCheck {
                name: "sqlite_database".to_owned(),
                status: DoctorStatus::Pass,
                summary: "ok".to_owned(),
                details: None,
            },
            DoctorCheck {
                name: "tls".to_owned(),
                status: DoctorStatus::Warn,
                summary: "loopback only".to_owned(),
                details: Some("behind reverse proxy".to_owned()),
            },
        ],
    };
    assert_eq!(
        serde_json::from_value::<DoctorReport>(serde_json::to_value(&report)?)?,
        report
    );
    Ok(())
}
