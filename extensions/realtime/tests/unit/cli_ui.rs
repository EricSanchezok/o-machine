// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for pure terminal presentation formatters in `om_ext_realtime::cli::ui`.

use host::theme::ColorMode;
use om_ext_realtime::cli::ui;
use om_ext_realtime::{
    RealtimeConfigTestReport, RealtimeDataChannelHints, RealtimeFloorLease, RealtimeFloorState,
    RealtimeJoinOffer, RealtimeJoinRole, RealtimeProviderKind, RealtimeSessionKind,
    RealtimeSessionOpenResponse, RealtimeSessionRecord, RealtimeSessionStatus,
    RealtimeStatusReport,
};
use proto::SourceId;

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
            participant_identity: "cli:op#11223344".to_owned(),
            token: "eyJ_RAW_JWT_SECRET_TOKEN".to_owned(),
            expires_at_ms: 1_760_000_120_000,
            role: RealtimeJoinRole::Participant,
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
}
