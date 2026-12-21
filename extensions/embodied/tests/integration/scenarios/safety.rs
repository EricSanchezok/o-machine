// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyControlMode, BodyEvent, BodySafetyLockRequest, BodyTransportSpec,
    BodyUpsertRequest, CerebellumProtocol, CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP,
    EmbodiedControlClient as _, EmbodiedRuntimeConfig, HysteresisDecisionKind,
    SessionEmergencyStopRequest, SessionState, SessionTraceRequest, TOOL_ATTACH, TOOL_OBSERVE,
    TOOL_SET_DIRECTIVE,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::{simple_perception, standard_options};

/// Scenario 3: Explicit `require_safety_unlock = true`, operator `unlock`/`lock`,
/// and operator `emergency_stop` (`PausedByHuman`).
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_3_safety_unlock_kill_switch_and_realtime_floor_control() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "arm_safe".to_owned(),
            display_name: Some("6-DOF Manipulator".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("arm_safe").await?;
    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "arm_safe",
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
                .embodied_body_get("arm_safe")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );

    // Bot attaches -> SafetyLocked -> set_directive MUST fail with [safety_locked]!
    harness.oracle.push_turn(vec![
        CapabilityCall::new("c1", cap_attach, json!({ "body_id": "arm_safe" })),
        CapabilityCall::new("c2", cap_dir.clone(), json!({ "intent": "Move joints" })),
    ]);

    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("arm-operator", "Control arm_safe")
                .with_parts(vec![Part::text("Attach and try moving.")]),
        )
        .await?;
    let events = harness.wait_bot_idle(&bot.id).await?;
    let saw_safety_locked = events.iter().any(|e| {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
            ..
        } = &e.kind
        {
            call_id == "c2"
                && *is_error
                && parts
                    .iter()
                    .any(|p| matches!(p, Part::Text { text } if text.contains("safety_locked")))
        } else {
            false
        }
    });
    assert!(
        saw_safety_locked,
        "set_directive must be blocked while SafetyLocked"
    );

    let snap = harness.admin.embodied_session_inspect("arm_safe").await?;
    assert_eq!(snap.state, SessionState::SafetyLocked);
    assert!(snap.safety_locked);

    // Operator explicitly unlocks -> ReadyIdle -> set_directive succeeds!
    let unlocked = harness
        .admin
        .embodied_body_unlock(&BodySafetyLockRequest {
            body_id: "arm_safe".to_owned(),
            reason: Some("workcell clear".to_owned()),
        })
        .await?;
    assert_eq!(unlocked.state, SessionState::ReadyIdle);
    assert!(!unlocked.safety_locked);
    assert!(
        wait_until(Duration::from_secs(2), || async {
            body.controls
                .lock()
                .await
                .iter()
                .any(|cmd| cmd.mode == BodyControlMode::Release)
        })
        .await
    );

    harness.oracle.push_turn(vec![CapabilityCall::new(
        "c3",
        cap_dir,
        json!({ "intent": "Pick cube cleanly" }),
    )]);
    harness
        .admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Unlocked, set directive now.")],
            priority: proto::event::Priority::Normal,
            idempotency_key: None,
        })
        .await?;
    let events2 = harness.wait_bot_idle(&bot.id).await?;
    assert!(events2.iter().any(|e| matches!(
        &e.kind,
        EventKind::CapabilityResult { call_id, is_error: false, .. } if call_id == "c3"
    )));

    // Operator global kill-switch -> PausedByHuman + body.control(EmergencyHold)!
    let stop_resp = harness
        .admin
        .embodied_session_emergency_stop(&SessionEmergencyStopRequest {
            body_id: Some("arm_safe".to_owned()),
            reason: Some("e-stop button pressed".to_owned()),
        })
        .await?;
    assert_eq!(stop_resp.stopped_bodies, vec!["arm_safe".to_owned()]);
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.controls
                .lock()
                .await
                .iter()
                .any(|s| s.mode == BodyControlMode::EmergencyHold)
        })
        .await
    );

    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 15:
/// - Superseding reconnect resets per-connection perception sequence & slot immediately (no deafness).
/// - Operator safety lock cannot be cleared by `BodyEvent::SafetyLockChanged(false)`.
/// - `EmergencyHold` cannot be cleared by `BodyEvent::HumanTakeover(false)` and rejects `set_directive`.
/// - `observe` omits S1 `options[]` and truncates oversized `state` into valid JSON.
/// - `BodyProjectionTopic` drives urgency + `halt_cerebellum` -> `HaltedByEscalation` + operator safety lock.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_15_hardening_invariants_supersede_safety_lock_topics_and_observe() -> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        default_max_rate_hz: 20,
        default_switch_margin: 0.0,
        default_min_commit_ms: 0,
        escalation_confirm_ticks: 1,
        ..EmbodiedRuntimeConfig::default()
    };
    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;
    let cereb_cfg = MockCerebellumConfig::default();
    let mock_cereb = MockCerebellumServer::start(cereb_cfg.clone()).await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "djev_s15".to_owned(),
            display_name: Some("S15 DJev".to_owned()),
            protocol: CerebellumProtocol::DecisionEvaluate,
            endpoint: Some(mock_cereb.base_url.clone()),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("s15-secret".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: Some(ActionMode::DiscreteChoice),
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "hard_bot".to_owned(),
            display_name: Some("Hardening Bot".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("djev_s15".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: true,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("hard_bot").await?;
    let mut hs = make_handshake(
        "hard_bot",
        true,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.supports_projection_context = true;
    let body1 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("hard_bot")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    // Attach first (starts SafetyLocked because require_safety_unlock=true),
    // then operator unlocks, then Bot sets directive.
    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    let cap_observe =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_OBSERVE);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s15_a",
        cap_attach,
        json!({ "body_id": "hard_bot" }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("s15-bot", "Hardening test bot")
                .with_parts(vec![Part::text("Attach hard_bot.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    harness
        .admin
        .embodied_body_unlock(&BodySafetyLockRequest {
            body_id: "hard_bot".to_owned(),
            reason: Some("start test".to_owned()),
        })
        .await?;

    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s15_d",
        cap_dir.clone(),
        json!({ "body_id": "hard_bot", "intent": "Patrol perimeter" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Start patrolling.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 1. Send seq=10 on conn1 -> executes.
    let mut p10 = simple_perception(10, "conn1 frame 10", None);
    let rev1 = harness
        .admin
        .embodied_session_inspect("hard_bot")
        .await?
        .directive_revision;
    p10.projection = Some(om_ext_embodied::contract::BodyProjection {
        directive_revision: rev1,
        decision_axes: Vec::new(),
        topics: BTreeMap::new(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    body1.send_perception(p10).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body1.executes.lock().await.is_empty()
        })
        .await,
        "conn1 seq=10 should execute"
    );

    // 2. Superseding reconnect WITHOUT closing body1 first:
    //    resets connection state (CerebellumActive -> ReadyIdle, last_perception_sequence -> 0)
    //    so a fresh directive + seq=1 perception on conn2 executes immediately (no deafness!).
    let body2 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("hard_bot")
                .await
                .is_ok_and(|s| {
                    s.state == SessionState::ReadyIdle && s.last_perception_sequence == 0
                })
        })
        .await,
        "superseding reconnect must reset state to ReadyIdle and last_perception_sequence to 0"
    );
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s15_d2",
        cap_dir.clone(),
        json!({ "body_id": "hard_bot", "intent": "Resume patrol on conn2" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Resume patrol on conn2.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    let rev2 = harness
        .admin
        .embodied_session_inspect("hard_bot")
        .await?
        .directive_revision;
    let mut p1 = simple_perception(1, "conn2 fresh frame 1", None);
    p1.state = json!({ "huge": "z".repeat(12_000), "seq": 1 });
    p1.projection = Some(om_ext_embodied::contract::BodyProjection {
        directive_revision: rev2,
        decision_axes: Vec::new(),
        topics: BTreeMap::new(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    body2.send_perception(p1).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body2.executes.lock().await.is_empty()
        })
        .await,
        "superseding conn2 seq=1 must NOT be dropped by conn1's last_perception_sequence=10"
    );

    // 3. `observe` must omit S1 `options[]` and cleanly truncate oversized state into valid JSON.
    //    Configure `body2`'s live `body.sense` response with >16KB state + non-empty S1 options[].
    *body2.sense_override.lock().await = Some((
        json!({ "huge": "z".repeat(20_000), "seq": 1 }),
        standard_options(),
    ));
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s15_obs",
        cap_observe,
        json!({ "body_id": "hard_bot" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Observe now")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let events = harness.wait_bot_call_idle(&bot.id, "s15_obs").await?;
    let obs_text = events
        .iter()
        .find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult { call_id, parts, .. } if call_id == "s15_obs" => {
                parts.iter().find_map(|p| p.as_text())
            }
            _ => None,
        })
        .ok_or("missing s15_obs capability result")?;
    assert!(
        obs_text.starts_with("<untrusted_body_telemetry body=\"hard_bot\">\n"),
        "observe output must be wrapped in untrusted_body_telemetry: {obs_text}"
    );
    let state_line = obs_text
        .lines()
        .find_map(|line| line.strip_prefix("state: "))
        .ok_or("missing state line in observe output")?;
    let state_json: serde_json::Value = serde_json::from_str(state_line)?;
    assert_eq!(
        state_json["truncated"],
        json!(true),
        "oversized state (>16KB) must be cleanly truncated into valid JSON: {state_json}"
    );
    assert_eq!(
        state_json["fields"]["seq"],
        json!(1),
        "non-oversized sibling keys must be preserved in truncated state: {state_json}"
    );
    assert!(
        state_json["omitted_keys"]
            .as_array()
            .is_some_and(|keys| keys.iter().any(|k| k == "huge")),
        "oversized key must be listed in omitted_keys: {state_json}"
    );
    assert!(
        !obs_text.contains("\noptions:") && !obs_text.contains("\"opt_a\""),
        "observe must omit S1 discrete options[] from Brain context: {obs_text}"
    );

    // 4. Operator safety lock MUST NOT be bypassed by BodyEvent::SafetyLockChanged(false).
    harness
        .admin
        .embodied_body_lock(&BodySafetyLockRequest {
            body_id: "hard_bot".to_owned(),
            reason: Some("operator lock".to_owned()),
        })
        .await?;
    body2
        .send_event(BodyEvent::SafetyLockChanged {
            locked: true,
            reason: "body interlock engaged".to_owned(),
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("hard_bot")
                .await
                .is_ok_and(|s| s.body_safety_locked)
        })
        .await,
        "body SafetyLockChanged(true) must propagate to body_safety_locked"
    );
    body2
        .send_event(BodyEvent::SafetyLockChanged {
            locked: false,
            reason: "body claims unlocked".to_owned(),
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("hard_bot")
                .await
                .is_ok_and(|s| !s.body_safety_locked)
        })
        .await,
        "body SafetyLockChanged(false) must clear only body_safety_locked"
    );
    let locked_snap = harness.admin.embodied_session_inspect("hard_bot").await?;
    assert!(locked_snap.safety_locked);
    assert!(locked_snap.operator_safety_locked);
    assert!(!locked_snap.body_safety_locked);

    // 5. Operator emergency_stop MUST NOT be bypassed by BodyEvent::HumanTakeover(false);
    //    and EmergencyHold (from BodyEvent::Emergency) MUST reject set_directive.
    harness
        .admin
        .embodied_session_emergency_stop(&SessionEmergencyStopRequest {
            body_id: Some("hard_bot".to_owned()),
            reason: Some("e-stop".to_owned()),
        })
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    body2
        .send_event(BodyEvent::HumanTakeover {
            active: false,
            holder: None,
        })
        .await?;
    // Queue a sentinel Dialogue on the same per-Body FIFO slow worker to prove
    // HumanTakeover(false) completed before asserting PausedByHuman remains latched.
    body2
        .send_event(BodyEvent::Dialogue {
            batch_id: "takeover_fifo_sentinel".to_owned(),
            lines: vec![om_ext_embodied::Utterance {
                sequence: 1,
                received_at_ms: 1_765_559_708_000,
                channel: om_ext_embodied::DialogueChannel::Public,
                peer: None,
                speaker: "sentinel".to_owned(),
                text: "confirm takeover fifo".to_owned(),
                relevant: true,
                scene: json!({}),
            }],
            pending: false,
        })
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    let paused_snap = harness.admin.embodied_session_inspect("hard_bot").await?;
    assert_eq!(paused_snap.state, SessionState::PausedByHuman);

    // BodyEvent::Emergency transitions to EmergencyHold and rejects set_directive.
    body2
        .send_event(BodyEvent::Emergency {
            code: "thermal_fault".to_owned(),
            summary: "Motor overheated".to_owned(),
            frame_id: None,
            frame: None,
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("hard_bot")
                .await
                .is_ok_and(|s| s.state == SessionState::EmergencyHold)
        })
        .await,
        "expected EmergencyHold after BodyEvent::Emergency"
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;

    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s15_dir_reject",
        cap_dir,
        json!({ "body_id": "hard_bot", "intent": "Try to bypass emergency hold" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Try directive during emergency hold")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let events2 = harness
        .wait_bot_call_idle(&bot.id, "s15_dir_reject")
        .await?;
    let reject_err = events2.iter().find_map(|ev| match &ev.kind {
        EventKind::CapabilityResult {
            call_id, is_error, ..
        } if call_id == "s15_dir_reject" => Some(*is_error),
        _ => None,
    });
    assert_eq!(
        reject_err,
        Some(true),
        "set_directive must be rejected while in EmergencyHold"
    );

    // 6. Structured BodyProjectionTopic { urgency: Urgent, halt_cerebellum: true }
    //    records HaltedByEscalation and engages operator_safety_locked on require_safety_unlock.
    harness
        .admin
        .embodied_body_unlock(&BodySafetyLockRequest {
            body_id: "hard_bot".to_owned(),
            reason: Some("resume for topic test".to_owned()),
        })
        .await?;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s15_dir_resume",
        encode_remote_capability_name(
            &harness.ext_source,
            DEFAULT_EMBODIED_GROUP,
            TOOL_SET_DIRECTIVE,
        ),
        json!({ "body_id": "hard_bot", "intent": "Check reactor" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Resume")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness
        .wait_bot_call_idle(&bot.id, "s15_dir_resume")
        .await?;
    let rev_resume = harness
        .admin
        .embodied_session_inspect("hard_bot")
        .await?
        .directive_revision;
    *cereb_cfg
        .escalation_code
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("reactor_overheat".to_owned());
    let mut p_esc = simple_perception(2, "reactor alert", None);
    p_esc.projection = Some(om_ext_embodied::contract::BodyProjection {
        directive_revision: rev_resume,
        decision_axes: Vec::new(),
        topics: [(
            "reactor_overheat".to_owned(),
            om_ext_embodied::contract::BodyProjectionTopic::new(
                "Core temperature exceeded threshold",
                om_ext_embodied::EscalationUrgency::Urgent,
                true,
            ),
        )]
        .into(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    body2.send_perception(p_esc).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("hard_bot")
                .await
                .is_ok_and(|s| s.state == SessionState::EmergencyHold && s.operator_safety_locked)
        })
        .await,
        "Urgent BodyProjectionTopic with halt_cerebellum must enter EmergencyHold and engage operator_safety_locked"
    );
    let trace = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "hard_bot".to_owned(),
            limit: Some(20),
            after_step_sequence: None,
        })
        .await?;
    assert!(
        trace
            .entries
            .iter()
            .any(|e| e.disposition == HysteresisDecisionKind::HaltedByEscalation),
        "expected HaltedByEscalation trace entry, got {:?}",
        trace.entries
    );

    body1.disconnect().await;
    body2.disconnect().await;
    mock_cereb.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
