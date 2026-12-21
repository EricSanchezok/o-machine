// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyControlMode, BodyEvent, BodySafetyLockRequest, BodyTransportSpec,
    BodyUpsertRequest, DEFAULT_EMBODIED_GROUP, EmbodiedControlClient as _, EmbodiedRuntimeConfig,
    SessionState, TOOL_ATTACH,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::Part;
use proto::signal::SignalEmitRequest;
use serde_json::json;

use crate::harness::{EmbodiedHarness, MockWsBody, TestResult, make_handshake, wait_until};

/// Minimal in-memory SFU provider double for real dual-extension `oms-ext-realtime` +
/// `oms-ext-embodied` loopback `GatewayServer` integration verification.
#[derive(Default)]
struct DualExtMockRealtimeProvider {
    rooms: std::sync::RwLock<
        std::collections::HashMap<String, om_ext_realtime::provider::ProviderRoomInfo>,
    >,
}

#[async_trait::async_trait]
impl om_ext_realtime::RealtimeProvider for DualExtMockRealtimeProvider {
    fn provider_kind(&self) -> om_ext_realtime::RealtimeProviderKind {
        om_ext_realtime::RealtimeProviderKind::Livekit
    }

    fn cluster_fingerprint(&self) -> &'static str {
        "dual-ext-mock"
    }

    fn server_url(&self) -> &'static str {
        "ws://127.0.0.1:7880"
    }

    fn api_url(&self) -> &'static str {
        "http://127.0.0.1:7880"
    }

    async fn probe(
        &self,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<om_ext_realtime::provider::ProviderProbeResult> {
        Ok(om_ext_realtime::provider::ProviderProbeResult {
            live_rooms: 0,
            latency_ms: 1,
            clock_skew_ms: Some(0),
        })
    }

    async fn create_room(
        &self,
        spec: &om_ext_realtime::provider::CreateRoomSpec,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<om_ext_realtime::provider::ProviderRoomInfo> {
        let info = om_ext_realtime::provider::ProviderRoomInfo {
            sid: format!("RM_{}", spec.name),
            name: spec.name.clone(),
            metadata: spec.metadata.clone(),
            num_participants: 0,
            creation_time: 1_796_738_000,
        };
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.name.clone(), info.clone());
        Ok(info)
    }

    async fn list_rooms(
        &self,
        names: Vec<String>,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<Vec<om_ext_realtime::provider::ProviderRoomInfo>> {
        let guard = self
            .rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard
            .values()
            .filter(|r| names.is_empty() || names.contains(&r.name))
            .cloned()
            .collect())
    }

    async fn delete_room(
        &self,
        room: &str,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<()> {
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(room);
        Ok(())
    }

    async fn update_room_metadata(
        &self,
        room: &str,
        metadata: &str,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<()> {
        if let Some(info) = self
            .rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(room)
        {
            metadata.clone_into(&mut info.metadata);
        }
        Ok(())
    }

    async fn list_participants(
        &self,
        _room: &str,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<Vec<om_ext_realtime::RealtimeLiveParticipant>> {
        Ok(Vec::new())
    }

    async fn update_participant(
        &self,
        _room: &str,
        _identity: &str,
        _update: &om_ext_realtime::provider::ParticipantUpdateSpec,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<()> {
        Ok(())
    }

    async fn remove_participant(
        &self,
        _room: &str,
        _identity: &str,
        _revoke_token_ts_ms: Option<i64>,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<()> {
        Ok(())
    }

    async fn mute_published_track(
        &self,
        _room: &str,
        _identity: &str,
        track_sid: &str,
        muted: bool,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<om_ext_realtime::RealtimeLiveTrack> {
        Ok(om_ext_realtime::RealtimeLiveTrack {
            sid: track_sid.to_owned(),
            name: "cam".to_owned(),
            kind: "video".to_owned(),
            source: "camera".to_owned(),
            mime_type: Some("video/h264".to_owned()),
            muted,
            width: Some(640),
            height: Some(480),
            simulcast: false,
        })
    }

    async fn send_data(
        &self,
        _room: &str,
        _data: Vec<u8>,
        _delivery: om_ext_realtime::RealtimeDataDelivery,
        _topic: Option<String>,
        _destinations: Vec<String>,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<()> {
        Ok(())
    }

    async fn create_dispatch(
        &self,
        room: &str,
        agent_name: &str,
        metadata: Option<&str>,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<om_ext_realtime::RealtimeDispatchSummary> {
        Ok(om_ext_realtime::RealtimeDispatchSummary {
            dispatch_id: "AD_mock".to_owned(),
            agent_name: agent_name.to_owned(),
            room: room.to_owned(),
            metadata: metadata.unwrap_or_default().to_owned(),
        })
    }

    async fn list_dispatches(
        &self,
        _room: &str,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<Vec<om_ext_realtime::RealtimeDispatchSummary>> {
        Ok(Vec::new())
    }

    async fn delete_dispatch(
        &self,
        room: &str,
        dispatch_id: &str,
        _cancel: &sdk::CancelToken,
    ) -> om_ext_realtime::Result<om_ext_realtime::RealtimeDispatchSummary> {
        Ok(om_ext_realtime::RealtimeDispatchSummary {
            dispatch_id: dispatch_id.to_owned(),
            agent_name: "mock".to_owned(),
            room: room.to_owned(),
            metadata: String::new(),
        })
    }

    fn mint_join_token(
        &self,
        spec: &om_ext_realtime::provider::MintTokenSpec,
        now_ms: i64,
    ) -> om_ext_realtime::Result<om_ext_realtime::provider::MintedToken> {
        Ok(om_ext_realtime::provider::MintedToken {
            token: format!("mock-jwt-{}-{}", spec.room, spec.participant_identity),
            expires_at_ms: now_ms + i64::try_from(spec.ttl_secs * 1_000).unwrap_or(120_000),
        })
    }
}

/// Scenario 12: Real dual-extension loopback `GatewayServer` collaboration between live
/// `oms-ext-realtime` and live `oms-ext-embodied` over real `SignalBus`:
/// - an unrelated `kind=browser` realtime room acquiring Floor leaves `dual_arm` untouched;
/// - `realtime.session.open(kind=robot, resource_key="body:dual_arm")` + `floor.acquire`
///   automatically transitions `dual_arm` into `PausedByHuman` recording the exact `holder`;
/// - `realtime.session.leave` (without separate `floor.release`) atomically releases Floor and
///   emits `realtime.floor.changed`, returning `dual_arm` cleanly to `SafetyLocked`.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_12_live_realtime_and_embodied_floor_control_linkage() -> TestResult {
    use std::sync::Arc;

    use om_ext_realtime::{
        GatewaySignalSink, GatewayStateBackend, RealtimeControlClient as _,
        RealtimeFloorAcquireRequest, RealtimeFloorState, RealtimeJoinRole, RealtimeManager,
        RealtimeManagerInit, RealtimeRuntimeConfig, RealtimeSessionJoinRequest,
        RealtimeSessionKind, RealtimeSessionLeaveRequest, RealtimeSessionOpenRequest,
        RealtimeSignalSink, RealtimeStateBackend, RevocationRetryPolicy, SystemRealtimeClock,
    };

    let tmp = tempfile::tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    // Mount live `oms-ext-realtime` on the EXACT same `GatewayServer` with its own least-privilege manifest token.
    let rt_manifest: proto::ExtensionManifest =
        toml::from_str(include_str!("../../../../realtime/extension.toml"))?;
    rt_manifest.validate()?;
    let rt_id = rt_manifest.default_extension_id()?;
    let rt_source = rt_id.source_id();
    let rt_token = "tok_ext_realtime_dual_e2e";
    harness.kernel.gateway().set_memory_token(
        rt_token,
        kernel::gateway::TokenPolicy::extension(rt_manifest.bind_permissions(&rt_id)?),
    )?;
    let rt_omachine =
        sdk::OMachineClient::new(sdk::ClientConfig::new(&harness.endpoint, rt_token))?;
    let rt_cfg = RealtimeRuntimeConfig {
        server_url: Some("ws://127.0.0.1:7880".to_owned()),
        api_key: Some("devkey".to_owned()),
        api_secret: Some(
            "secret_that_is_at_least_32_characters_long!"
                .to_owned()
                .into(),
        ),
        ..Default::default()
    };
    let rt_manager = Arc::new(RealtimeManager::new(RealtimeManagerInit {
        state: Arc::new(GatewayStateBackend::new(rt_omachine.clone()))
            as Arc<dyn RealtimeStateBackend>,
        omachine: Some(rt_omachine.clone()),
        machine_id: None,
        provider_factory: Arc::new(|_| Ok(Arc::new(DualExtMockRealtimeProvider::default()))),
        clock: Arc::new(SystemRealtimeClock),
        signal_sink: Arc::new(GatewaySignalSink::new(rt_omachine.clone()))
            as Arc<dyn RealtimeSignalSink>,
        fallback_config: rt_cfg,
        revocation_retry_policy: RevocationRetryPolicy::default(),
    }));
    let rt_reg =
        RealtimeManager::registration(proto::event::Source::new(rt_source.clone(), "extension"));
    let rt_client = sdk::ExtensionClient::connect(rt_omachine, rt_reg);
    let rt_shutdown = sdk::CancelToken::new();
    let rt_shutdown_bg = rt_shutdown.clone();
    let rt_mgr_bg = Arc::clone(&rt_manager);
    let rt_task = tokio::spawn(async move {
        rt_client.run(rt_mgr_bg, rt_shutdown_bg).await;
    });
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .kernel
                .gateway()
                .extension_session_epoch(&rt_source)
                .is_some()
        })
        .await,
        "realtime extension failed to register alongside embodied"
    );

    // Register & connect a safety-locked Body (`dual_arm`), attach a Bot, and unlock into `ReadyIdle`.
    let _ = harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "dual_arm".to_owned(),
            display_name: Some("Dual-Ext Arm".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: true,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("dual_arm").await?;
    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "dual_arm",
            true,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        ),
    )
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("dual_arm")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );
    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "dual_attach",
        cap_attach,
        json!({ "body_id": "dual_arm" }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("dual-arm-pilot", "Attach dual_arm")
                .with_parts(vec![Part::text("Attach dual_arm.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    let _ = harness
        .admin
        .embodied_body_unlock(&BodySafetyLockRequest {
            body_id: "dual_arm".to_owned(),
            reason: Some("dual-ext operator ready".to_owned()),
        })
        .await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("dual_arm")
            .await?
            .state,
        SessionState::ReadyIdle
    );

    // 1. Open a browser realtime room (even with spoofed `metadata.body_id`) AND an untargeted
    //    robot room (no `resource_key`, no `metadata.body_id`) -> `dual_arm` MUST stay unaffected!
    let browser_open = harness
        .admin
        .realtime_session_open(
            &RealtimeSessionOpenRequest::new(RealtimeSessionKind::Browser)
                .with_resource_key("tab:99")
                .with_metadata(json!({ "body_id": "dual_arm" }))
                .with_initial_floor(RealtimeFloorState::AgentOwned)
                .without_join(),
        )
        .await?;
    let browser_join = harness
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest::new(
            &browser_open.session.session_id,
            RealtimeJoinRole::Controller,
        ))
        .await?;
    let _ = harness
        .admin
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: browser_open.session.session_id.clone(),
            participant_identity: browser_join.participant_identity.clone(),
            lease_secs: Some(60),
            force: false,
        })
        .await?;

    let untargeted_robot = harness
        .admin
        .realtime_session_open(
            &RealtimeSessionOpenRequest::new(RealtimeSessionKind::Robot)
                .with_initial_floor(RealtimeFloorState::AgentOwned)
                .without_join(),
        )
        .await?;
    let untargeted_join = harness
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest::new(
            &untargeted_robot.session.session_id,
            RealtimeJoinRole::Controller,
        ))
        .await?;
    let _ = harness
        .admin
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: untargeted_robot.session.session_id.clone(),
            participant_identity: untargeted_join.participant_identity.clone(),
            lease_secs: Some(60),
            force: false,
        })
        .await?;

    harness.sync_custom_signals("test.sync.s12_1").await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("dual_arm")
            .await?
            .state,
        SessionState::ReadyIdle,
        "browser room (even with metadata.body_id) and untargeted robot room must fail closed"
    );

    // 2. Open a robot teleop realtime room linked via `resource_key = "body:dual_arm"` ->
    //    `realtime.floor.acquire` drives `embodied` directly into `PausedByHuman` + `Manual`!
    let robot_open = harness
        .admin
        .realtime_session_open(
            &RealtimeSessionOpenRequest::new(RealtimeSessionKind::Robot)
                .with_title("Dual Arm Teleop")
                .with_resource_key("body:dual_arm")
                .with_initial_floor(RealtimeFloorState::AgentOwned)
                .without_join(),
        )
        .await?;
    let teleop_join = harness
        .admin
        .realtime_session_join(
            &RealtimeSessionJoinRequest::new(
                &robot_open.session.session_id,
                RealtimeJoinRole::Controller,
            )
            .with_display_name("Teleop Pilot"),
        )
        .await?;
    let _ = harness
        .admin
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: robot_open.session.session_id.clone(),
            participant_identity: teleop_join.participant_identity.clone(),
            lease_secs: Some(60),
            force: false,
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("dual_arm")
                .await
                .is_ok_and(|s| {
                    s.state == SessionState::PausedByHuman
                        && s.hold_reason
                            .as_deref()
                            .is_some_and(|r| r.contains(&teleop_join.participant_identity))
                })
        })
        .await,
        "live realtime.floor.acquire must transition embodied body into PausedByHuman with holder"
    );
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.controls
                .lock()
                .await
                .iter()
                .any(|s| s.mode == BodyControlMode::Manual)
        })
        .await,
        "realtime.floor.acquire takeover must dispatch Manual stop command to Body"
    );

    // 2b. An unrelated `realtime.session.closed` targeting `dual_arm` from a DIFFERENT session_id
    //     MUST NOT release the active takeover owned by `robot_open.session.session_id`!
    harness
        .admin
        .signals()
        .emit(&SignalEmitRequest::new(
            "realtime.session.closed",
            json!({
                "session_id": "rt_unrelated_other_room",
                "room": "om-rt_unrelated_other_room",
                "kind": "robot",
                "owner_source_id": "cli:admin",
                "resource_key": "body:dual_arm",
                "reason": "closed_by_operator",
                "closed_at_ms": 1_796_738_000_005_i64
            }),
        ))
        .await?;
    harness.sync_custom_signals("test.sync.s12_2").await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("dual_arm")
            .await?
            .state,
        SessionState::PausedByHuman,
        "unrelated realtime.session.closed must not release another room's PausedByHuman hold"
    );

    // 3. Operator closes UI tab -> calls ONLY `realtime.session.leave` (no separate floor.release):
    //    realtime atomically releases Floor & emits `realtime.floor.changed`, returning `dual_arm`
    //    cleanly to `SafetyLocked`!
    let leave_resp = harness
        .admin
        .realtime_session_leave(&RealtimeSessionLeaveRequest {
            session_id: robot_open.session.session_id.clone(),
            participant_identity: teleop_join.participant_identity.clone(),
        })
        .await?;
    assert!(leave_resp.left_now);
    assert!(leave_resp.floor_released);
    assert_eq!(leave_resp.floor.state, RealtimeFloorState::AgentOwned);
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("dual_arm")
                .await
                .is_ok_and(|s| s.state == SessionState::SafetyLocked)
        })
        .await,
        "realtime.session.leave auto-releasing floor must return safety-locked body from PausedByHuman to SafetyLocked"
    );

    // 4. Hardware `EmergencyHold` MUST NEVER be downgraded to `PausedByHuman` by a realtime floor
    //    acquisition!
    body.send_event(BodyEvent::Emergency {
        code: "collision_detected".to_owned(),
        summary: "joint torque limit".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("dual_arm")
                .await
                .is_ok_and(|s| s.state == SessionState::EmergencyHold)
        })
        .await
    );
    let teleop_join_2 = harness
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest::new(
            &robot_open.session.session_id,
            RealtimeJoinRole::Controller,
        ))
        .await?;
    let _ = harness
        .admin
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: robot_open.session.session_id.clone(),
            participant_identity: teleop_join_2.participant_identity,
            lease_secs: Some(60),
            force: false,
        })
        .await?;
    harness.sync_custom_signals("test.sync.s12_3").await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("dual_arm")
            .await?
            .state,
        SessionState::EmergencyHold,
        "realtime.floor.acquire must never overwrite hardware EmergencyHold"
    );

    rt_shutdown.cancel();
    rt_manager.shutdown().await;
    let _ = rt_task.await;
    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}
