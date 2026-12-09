// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for pure terminal presentation formatters in `om_ext_realtime::cli::ui`.

use std::collections::BTreeMap;

use clap::Parser as _;
use host::theme::ColorMode;
use om_ext_realtime::cli::{RealtimeCli, RealtimeCommand, SessionCommand, ui};
use om_ext_realtime::{
    RealtimeConfigTestReport, RealtimeDataChannelHints, RealtimeDispatchSummary,
    RealtimeFloorLease, RealtimeFloorState, RealtimeJoinOffer, RealtimeJoinRole,
    RealtimeProviderKind, RealtimeSessionGetResponse, RealtimeSessionKind,
    RealtimeSessionLeaveResponse, RealtimeSessionListResponse, RealtimeSessionOpenResponse,
    RealtimeSessionRecord, RealtimeSessionStatus, RealtimeStatusReport, RealtimeTrackPriority,
    RealtimeTrackSpec, SIGNAL_FLOOR_CHANGED, SIGNAL_PARTICIPANT_EVICTED, SIGNAL_SESSION_CLOSED,
    SIGNAL_SESSION_OPENED, SIGNAL_SESSION_UPDATED, default_permissions_for_role,
};
use proto::SourceId;
use serde_json::json;

use crate::TestResult;

#[test]
fn doctor_renders_clock_skew_warning_and_deployment_checklist() {
    let report = RealtimeConfigTestReport {
        ok: true,
        provider: RealtimeProviderKind::Livekit,
        server_url: "wss://rtc.example.com".to_owned(),
        api_url: "https://rtc.example.com".to_owned(),
        live_rooms: 3,
        latency_ms: 18,
        clock_skew_ms: Some(7_200),
        clock_skew_warning: true,
        message: "clock skew detected".to_owned(),
    };
    let rendered = ui::render_doctor(&report, ColorMode::Plain, Some(100));
    assert!(rendered.contains("7200 ms"));
    assert!(rendered.contains("CLOCK SKEW"));
    assert!(rendered.contains("room.auto_create: false"));
    assert!(rendered.contains("network_mode: host"));
    assert!(rendered.contains("169.254.169.254"));
}

#[test]
fn demo_and_join_offer_hide_raw_jwt_unless_show_token_enabled() -> TestResult {
    let floor = RealtimeFloorLease {
        state: RealtimeFloorState::Released,
        lease_epoch: 1,
        default_state: RealtimeFloorState::Released,
        holder_source_id: None,
        holder_participant_identity: None,
        expires_at_ms: None,
        updated_at_ms: 1_760_000_000_000,
    };
    let resp = RealtimeSessionOpenResponse {
        session: RealtimeSessionRecord {
            session_id: "rt_demo_01".to_owned(),
            room: "om-rt_demo_01".to_owned(),
            machine_id: "mach_01".to_owned(),
            provider: RealtimeProviderKind::Livekit,
            cluster_fingerprint: "lk_1234567890abcdef".to_owned(),
            server_url: "wss://rtc.example.com".to_owned(),
            kind: RealtimeSessionKind::Custom,
            status: RealtimeSessionStatus::Active,
            owner_source_id: SourceId::new("cli:op")?,
            title: Some("Demo".to_owned()),
            resource_key: None,
            tracks: Vec::new(),
            metadata: None,
            floor: floor.clone(),
            max_duration_secs: 300,
            close_when_owner_leaves: false,
            joins: std::collections::BTreeMap::new(),
            revoked_joins: std::collections::BTreeMap::new(),
            created_at_ms: 1_760_000_000_000,
            updated_at_ms: 1_760_000_000_000,
            closed_at_ms: None,
            close_reason: None,
        },
        reused: false,
        join_offer: Some(RealtimeJoinOffer {
            transport: RealtimeProviderKind::Livekit,
            url: "wss://rtc.example.com".to_owned(),
            room: "om-rt_demo_01".to_owned(),
            session_id: "rt_demo_01".to_owned(),
            kind: RealtimeSessionKind::Custom,
            title: Some("Demo".to_owned()),
            resource_key: None,
            participant_identity: "cli:op#11223344".to_owned(),
            token: "eyJ_RAW_JWT_SECRET_TOKEN".to_owned(),
            expires_at_ms: 1_760_000_120_000,
            role: RealtimeJoinRole::Participant,
            permissions: default_permissions_for_role(
                RealtimeJoinRole::Participant,
                Vec::new(),
                false,
            ),
            attributes: BTreeMap::new(),
            floor,
            data_channels: RealtimeDataChannelHints::default(),
        }),
        dispatches: Vec::new(),
    };

    let masked = ui::render_demo(&resp, false, ColorMode::Plain, Some(100));
    assert!(!masked.contains("eyJ_RAW_JWT_SECRET_TOKEN"));
    assert!(masked.contains("https://meet.livekit.io/custom"));

    let unmasked = ui::render_demo(&resp, true, ColorMode::Plain, Some(100));
    assert!(unmasked.contains("eyJ_RAW_JWT_SECRET_TOKEN"));
    assert!(unmasked.contains("liveKitUrl=wss%3A%2F%2Frtc.example.com"));
    Ok(())
}

#[test]
fn status_renders_clean_kv_summary() {
    let status = RealtimeStatusReport {
        provider: RealtimeProviderKind::Livekit,
        configured: true,
        config_revision: 4,
        server_url: Some("wss://rtc.example.com".to_owned()),
        api_url: None,
        machine_id: Some("mach_test".to_owned()),
        active_sessions: 2,
        draining_sessions: 1,
        tracked_joins: 5,
        last_reconcile_at_ms: Some(1_760_000_000_000),
        last_reconcile_error: None,
    };
    let out = ui::render_status(&status, ColorMode::Plain, Some(100));
    assert!(out.contains("livekit"));
    assert!(out.contains("2 active"));
    assert!(out.contains("1 draining"));
    assert!(out.contains("5 tracked joins"));
    assert!(out.contains("2025-10-09T08:53:20Z"));
}

#[test]
fn inspect_leave_list_pagination_and_signal_lines_render_cleanly() -> TestResult {
    let floor = RealtimeFloorLease {
        state: RealtimeFloorState::HumanOwned,
        lease_epoch: 3,
        default_state: RealtimeFloorState::AgentOwned,
        holder_source_id: Some(SourceId::new("cli:op")?),
        holder_participant_identity: Some("cli:op#aa11".to_owned()),
        expires_at_ms: Some(1_760_000_180_000),
        updated_at_ms: 1_760_000_000_000,
    };
    let mut revoked = BTreeMap::new();
    revoked.insert("cli:old#9999".to_owned(), 1_760_000_600_000);
    let session = RealtimeSessionRecord {
        session_id: "rt_insp_01".to_owned(),
        room: "om-rt_insp_01".to_owned(),
        machine_id: "mach_01".to_owned(),
        provider: RealtimeProviderKind::Livekit,
        cluster_fingerprint: "lk_abcdef".to_owned(),
        server_url: "wss://rtc.example.com".to_owned(),
        kind: RealtimeSessionKind::Robot,
        status: RealtimeSessionStatus::Active,
        owner_source_id: SourceId::new("ext:embodied")?,
        title: Some("Arm Teleop".to_owned()),
        resource_key: Some("body:arm_01".to_owned()),
        tracks: vec![RealtimeTrackSpec {
            role: "cam_head".to_owned(),
            priority: RealtimeTrackPriority::Critical,
            codec_hint: Some("h264_no_bframes".to_owned()),
            dynacast: true,
        }],
        metadata: Some(json!({ "body_id": "arm_01" })),
        floor: floor.clone(),
        max_duration_secs: 600,
        close_when_owner_leaves: true,
        joins: BTreeMap::new(),
        revoked_joins: revoked,
        created_at_ms: 1_760_000_000_000,
        updated_at_ms: 1_760_000_000_000,
        closed_at_ms: None,
        close_reason: None,
    };

    let get_resp = RealtimeSessionGetResponse {
        session: session.clone(),
        live_participants: Some(Vec::new()),
    };
    let dispatches = vec![RealtimeDispatchSummary {
        dispatch_id: "AD_01".to_owned(),
        agent_name: "teleop-assistant".to_owned(),
        room: "om-rt_insp_01".to_owned(),
        metadata: "{\"mode\":\"assist\"}".to_owned(),
    }];
    let inspected =
        ui::render_session_inspect(&get_resp, Some(&dispatches), ColorMode::Plain, Some(80));
    assert!(inspected.contains("Declared Tracks"));
    assert!(inspected.contains("cam_head"));
    assert!(inspected.contains("body_id"));
    assert!(inspected.contains("Revoked Joins"));
    assert!(inspected.contains("cli:old#9999"));
    assert!(inspected.contains("Agent Dispatches"));
    assert!(inspected.contains("teleop-assistant"));

    let leave_rendered = ui::render_session_leave(
        &RealtimeSessionLeaveResponse {
            session_id: "rt_insp_01".to_owned(),
            participant_identity: "cli:op#aa11".to_owned(),
            left_now: true,
            floor_released: true,
            session_closed: false,
            floor,
        },
        ColorMode::Plain,
        Some(80),
    );
    assert!(leave_rendered.contains("LEFT"));
    assert!(leave_rendered.contains("Floor Released"));

    let list_rendered = ui::render_session_list(
        &RealtimeSessionListResponse {
            sessions: vec![session],
            total: 4,
            has_more: true,
            next_cursor: Some("1760000000000:rt_insp_01".to_owned()),
        },
        ColorMode::Plain,
        Some(80),
    );
    assert!(list_rendered.contains("Showing 1 of 4 sessions"));
    assert!(list_rendered.contains("--cursor 1760000000000:rt_insp_01"));

    for (sig, payload) in [
        (
            SIGNAL_SESSION_OPENED,
            json!({ "session_id": "rt_1", "kind": "robot", "owner_source_id": "ext:embodied", "resource_key": "body:arm_01" }),
        ),
        (
            SIGNAL_SESSION_UPDATED,
            json!({ "session_id": "rt_1", "kind": "robot", "title": "Updated" }),
        ),
        (
            SIGNAL_FLOOR_CHANGED,
            json!({ "session_id": "rt_1", "kind": "robot", "floor": { "state": "human_owned", "lease_epoch": 2, "holder_participant_identity": "cli:op#1" } }),
        ),
        (
            SIGNAL_PARTICIPANT_EVICTED,
            json!({ "session_id": "rt_1", "kind": "robot", "participant_identity": "cli:op#1", "reason": "kicked" }),
        ),
        (
            SIGNAL_SESSION_CLOSED,
            json!({ "session_id": "rt_1", "kind": "robot", "reason": "owner_left" }),
        ),
    ] {
        let line = ui::render_signal_event_line(1_760_000_000_000, sig, &payload, ColorMode::Plain);
        assert!(line.contains(sig));
        assert!(line.contains("rt_1"));
    }
    Ok(())
}

#[test]
fn cli_parser_supports_new_flags_and_subcommands() -> TestResult {
    let inspect_live = RealtimeCli::try_parse_from(["om-realtime", "inspect", "rt_1"])?;
    assert!(matches!(inspect_live.command, RealtimeCommand::Inspect(a) if !a.no_live));

    let inspect_no_live =
        RealtimeCli::try_parse_from(["om-realtime", "inspect", "rt_1", "--no-live"])?;
    assert!(matches!(inspect_no_live.command, RealtimeCommand::Inspect(a) if a.no_live));

    let open = RealtimeCli::try_parse_from([
        "om-realtime",
        "--namespace",
        "realtime-eu",
        "session",
        "open",
        "--kind",
        "robot",
        "--track",
        "cam_head:critical:h264_no_bframes",
        "--min-playout-delay-ms",
        "20",
        "--max-playout-delay-ms",
        "120",
        "--allow-source",
        "camera",
        "--attr",
        "region=eu",
        "--agent",
        "voice-bot={\"lang\":\"zh\"}",
    ])?;
    assert_eq!(open.namespace.as_deref(), Some("realtime-eu"));
    assert!(matches!(
        open.command,
        RealtimeCommand::Session { action: SessionCommand::Open(ref a) }
            if a.tracks.len() == 1
                && a.min_playout_delay_ms == Some(20)
                && a.max_playout_delay_ms == Some(120)
                && a.allowed_sources.len() == 1
                && a.attributes.len() == 1
                && a.agents.len() == 1
    ));

    let leave =
        RealtimeCli::try_parse_from(["om-realtime", "session", "leave", "rt_1", "cli:op#abcd"])?;
    assert!(matches!(
        leave.command,
        RealtimeCommand::Session { action: SessionCommand::Leave(ref a) }
            if a.session_id == "rt_1" && a.participant_identity == "cli:op#abcd"
    ));

    let events = RealtimeCli::try_parse_from([
        "om-realtime",
        "events",
        "--session",
        "rt_1",
        "--kind",
        "robot",
        "--limit",
        "3",
    ])?;
    assert!(matches!(
        events.command,
        RealtimeCommand::Events(ref a)
            if a.session.as_deref() == Some("rt_1") && a.limit == Some(3)
    ));

    let demo = RealtimeCli::try_parse_from(["om-realtime", "demo", "--wait"])?;
    assert!(matches!(demo.command, RealtimeCommand::Demo(ref a) if a.wait));
    Ok(())
}
