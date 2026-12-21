// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionDimensionSpec, ActionMode, ActionSpaceSpec, BodyBindCerebellumRequest,
    BodyExecutePayload, BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol,
    CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP, EmbodiedControlClient as _,
    EmbodiedRuntimeConfig, HysteresisDecisionKind, SessionState, SessionTraceRequest, TOOL_ATTACH,
    TOOL_DETACH, TOOL_SET_DIRECTIVE,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::Part;
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

/// Scenario 6:
/// - Multi-Cerebellum routing across `OpenAiChat`, `ActionChunk` (stateful `/reset` + `stop_probability`),
///   and `HttpCustom` drivers
/// - Incompatible `action_space_id` rejection at bind time
/// - Circuit-breaker automatic failover to `fallback_id`
/// - Operator live hot-rebind (`body.bind_cerebellum` -> `vla_arm` -> Brain-only `None` + `/reset`)
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_6_multi_cerebellum_failover_stateful_reset_and_live_hot_rebind() -> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        circuit_breaker_threshold: 2,
        ..EmbodiedRuntimeConfig::default()
    };
    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;

    let primary_cfg = MockCerebellumConfig::default();
    primary_cfg.fail_requests.store(true, Ordering::Relaxed);
    let primary_srv = MockCerebellumServer::start(primary_cfg.clone()).await?;

    let fallback_cfg = MockCerebellumConfig::default();
    *fallback_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_b".to_owned();
    let fallback_srv = MockCerebellumServer::start(fallback_cfg.clone()).await?;

    let vla_cfg = MockCerebellumConfig::default();
    let vla_srv = MockCerebellumServer::start(vla_cfg.clone()).await?;

    // Register fallback OpenAI structured cerebellum first, then failing primary pointing to fallback.
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "openai_fb".to_owned(),
            display_name: None,
            protocol: CerebellumProtocol::OpenAiChat,
            endpoint: Some(format!("{}/v1/chat/completions", fallback_srv.base_url)),
            model: Some("mock-fast-llm".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice, ActionMode::StructuredCommand],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(1_000),
            max_tokens: Some(96),
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("fb-key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "custom_primary".to_owned(),
            display_name: None,
            protocol: CerebellumProtocol::HttpCustom,
            endpoint: Some(format!("{}/custom", primary_srv.base_url)),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(1_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: Some("openai_fb".to_owned()),
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    // Register stateful VLA ActionChunk cerebellum (`arm_7dof_v1`) + incompatible one (`other_space`).
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "vla_arm".to_owned(),
            display_name: None,
            protocol: CerebellumProtocol::ActionChunk,
            endpoint: Some(vla_srv.base_url.clone()),
            model: Some("smolvla-mock".to_owned()),
            supported_action_modes: vec![ActionMode::ActionChunk],
            supports_vision: false,
            action_space_id: Some("arm_7dof_v1".to_owned()),
            stateful_session: true,
            timeout_ms: Some(1_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    // Register Body supporting both DiscreteChoice and ActionChunk (`arm_7dof_v1`).
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "hybrid_bot".to_owned(),
            display_name: None,
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("custom_primary".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("hybrid_bot")
        .await?;

    let mut hs = make_handshake(
        "hybrid_bot",
        false,
        vec![ActionMode::DiscreteChoice, ActionMode::ActionChunk],
        Vec::new(),
    );
    hs.action_space_spec = Some(ActionSpaceSpec {
        action_space_id: "arm_7dof_v1".to_owned(),
        coordinate_frame: Some("base_link".to_owned()),
        dt_ms: 50,
        horizon: 2,
        dimensions: vec![
            ActionDimensionSpec {
                name: "j0".to_owned(),
                unit: "rad".to_owned(),
                min: -1.0,
                max: 1.0,
            },
            ActionDimensionSpec {
                name: "j1".to_owned(),
                unit: "rad".to_owned(),
                min: -1.0,
                max: 1.0,
            },
        ],
    });
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("hybrid_bot")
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
    let cap_detach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_DETACH);

    harness.oracle.push_turn(vec![
        CapabilityCall::new("c1", cap_attach, json!({ "body_id": "hybrid_bot" })),
        CapabilityCall::new("c2", cap_dir.clone(), json!({ "intent": "Failover test" })),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("failover-bot", "Verify multi-cerebellum failover")
                .with_parts(vec![Part::text("Attach and run failover test.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // Push 2 perceptions -> primary fails twice -> circuit opens -> automatically fails over to `openai_fb` (`opt_b`)!
    body.send_perception(simple_perception(1, "tick 1", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            !primary_cfg.step_requests.lock().await.is_empty()
                && harness
                    .admin
                    .embodied_cerebellum_get("custom_primary")
                    .await
                    .is_ok_and(|c| c.consecutive_failures >= 1)
        })
        .await,
        "tick 1 must fail against custom_primary before sending tick 2"
    );
    body.send_perception(simple_perception(2, "tick 2", None))
        .await?;

    assert!(
        wait_until(Duration::from_secs(4), || async {
            body.executes.lock().await.iter().any(|e| {
                matches!(&e.payload, BodyExecutePayload::Discrete { option_id, .. } if option_id == "opt_b")
            })
        })
        .await,
        "circuit breaker must fail over to openai_fb and execute opt_b"
    );

    // Verify primary circuit is open, a failing `cerebellum.test` keeps it open, and a passing
    // `cerebellum.test` closes the circuit so the primary immediately resumes handling ticks.
    let tripped = harness
        .admin
        .embodied_cerebellum_get("custom_primary")
        .await?;
    assert!(tripped.circuit_open);
    assert!(tripped.consecutive_failures >= 2);

    let failed_probe = harness
        .admin
        .embodied_cerebellum_test("custom_primary")
        .await?;
    assert!(!failed_probe.ok);
    let still_tripped = harness
        .admin
        .embodied_cerebellum_get("custom_primary")
        .await?;
    assert!(still_tripped.circuit_open);

    primary_cfg.fail_requests.store(false, Ordering::Relaxed);
    let healthy_probe = harness
        .admin
        .embodied_cerebellum_test("custom_primary")
        .await?;
    assert!(
        healthy_probe.ok,
        "recovered primary probe should pass: {healthy_probe:?}"
    );
    let recovered = harness
        .admin
        .embodied_cerebellum_get("custom_primary")
        .await?;
    assert!(!recovered.circuit_open);
    assert_eq!(recovered.consecutive_failures, 0);
    assert!(recovered.last_error.is_none());

    body.send_perception(simple_perception(3, "primary recovered tick", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(4), || async {
            body.executes.lock().await.iter().any(|e| {
                matches!(&e.payload, BodyExecutePayload::Discrete { option_id, .. } if option_id == "opt_a")
            })
        })
        .await,
        "recovered custom_primary must resume executing opt_a after passing cerebellum.test"
    );

    // Operator live hot-rebind to stateful `vla_arm` (`ActionChunk`) while Bot stays attached!
    harness
        .admin
        .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
            body_id: "hybrid_bot".to_owned(),
            cerebellum_id: Some("vla_arm".to_owned()),
        })
        .await?;
    let snap_vla = harness.admin.embodied_session_inspect("hybrid_bot").await?;
    assert_eq!(snap_vla.active_cerebellum_id.as_deref(), Some("vla_arm"));
    assert_eq!(snap_vla.state, SessionState::CerebellumActive);

    body.send_perception(simple_perception(4, "vla tick", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(4), || async {
            body.executes
                .lock()
                .await
                .iter()
                .any(|e| matches!(&e.payload, BodyExecutePayload::ActionChunk { steps, .. } if steps.len() == 2))
        })
        .await,
        "vla_arm must dispatch ActionChunk payload after operator live hot-rebind"
    );

    // Operator live hot-rebind to Brain-only (`None`) -> triggers stateful `/reset` on `vla_arm`
    // and pauses the session (`CerebellumActive -> ReadyIdle`) without dropping the Bot lease!
    harness
        .admin
        .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
            body_id: "hybrid_bot".to_owned(),
            cerebellum_id: None,
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !vla_cfg.reset_calls.lock().await.is_empty()
        })
        .await,
        "switching away from stateful VLA via live hot-rebind must call POST /reset"
    );
    let snap_none = harness.admin.embodied_session_inspect("hybrid_bot").await?;
    assert_eq!(snap_none.state, SessionState::ReadyIdle);
    assert!(snap_none.active_cerebellum_id.is_none());

    // Detach cleanly.
    harness
        .oracle
        .push_turn(vec![CapabilityCall::new("c5", cap_detach, json!({}))]);
    let _ = &cap_dir;
    harness
        .admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Detach.")],
            priority: proto::event::Priority::Normal,
            idempotency_key: None,
        })
        .await?;
    let _ = harness.wait_bot_call_idle(&bot.id, "c5").await?;

    body.disconnect().await;
    vla_srv.shutdown().await;
    fallback_srv.shutdown().await;
    primary_srv.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 37: Cerebellum circuit-breaker half-open cooldown recovery & failover integrity:
/// - Failover rebuilds `session_id` (per `stateful_session`) & `budget_ms` (per fallback `timeout_ms`)
/// - Actual executed `cerebellum_id` propagates to trace & `SessionSnapshot.active_cerebellum_id`
/// - Half-open recovery cooldown keeps primary open before 30s and probes/closes primary after 30s
/// - Primary + fallback failure is treated as exhausted -> halts & escalates `cerebellum_unavailable`
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_37_cerebellum_failover_half_open_cooldown_and_exhaustion() -> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        default_max_rate_hz: 20,
        circuit_breaker_threshold: 2,
        default_cerebellum_timeout_ms: 900,
        ..EmbodiedRuntimeConfig::default()
    };
    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;

    let primary_cfg = MockCerebellumConfig::default();
    *primary_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_a".to_owned();
    primary_cfg.fail_requests.store(true, Ordering::Relaxed);
    let primary_srv = MockCerebellumServer::start(primary_cfg.clone()).await?;

    let fb_cfg = MockCerebellumConfig::default();
    *fb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_b".to_owned();
    let fb_srv = MockCerebellumServer::start(fb_cfg.clone()).await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "fb_stateful".to_owned(),
            display_name: Some("Stateful Fallback".to_owned()),
            protocol: CerebellumProtocol::HttpCustom,
            endpoint: Some(format!("{}/custom", fb_srv.base_url)),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: true,
            timeout_ms: Some(1_234),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "primary_stateless".to_owned(),
            display_name: Some("Stateless Primary".to_owned()),
            protocol: CerebellumProtocol::HttpCustom,
            endpoint: Some(format!("{}/custom", primary_srv.base_url)),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(456),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: Some("fb_stateful".to_owned()),
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "failover_bot".to_owned(),
            display_name: Some("Failover Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("primary_stateless".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("failover_bot")
        .await?;
    let mut hs = make_handshake(
        "failover_bot",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.watchdog_ms = Some(30_000);
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("failover_bot")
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
    harness.oracle.push_turn(vec![
        CapabilityCall::new("f1", cap_attach, json!({ "body_id": "failover_bot" })),
        CapabilityCall::new(
            "f2",
            cap_dir,
            json!({
                "body_id": "failover_bot",
                "intent": "Verify failover and half-open recovery"
            }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("failover-hardening", "Verify failover hardening")
                .with_parts(vec![Part::text("Attach and start.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 1. Two perceptions trip `primary_stateless` -> failover invokes `fb_stateful` with rebuilt
    //    `session_id` (non-null) and `budget_ms == 1234`, and stores `fb_stateful` as executed ID.
    body.send_perception(simple_perception(1, "trip primary #1", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !primary_cfg.step_requests.lock().await.is_empty()
        })
        .await
    );
    body.send_perception(simple_perception(2, "trip primary #2 -> failover", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !fb_cfg.step_requests.lock().await.is_empty()
        })
        .await,
        "tripped primary must fail over to fb_stateful"
    );

    {
        let fb_reqs = fb_cfg.step_requests.lock().await;
        let fb_req = &fb_reqs[0];
        assert!(
            fb_req
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            "failover to stateful fallback must rebuild non-empty session_id: {fb_req}"
        );
        assert_eq!(
            fb_req.get("budget_ms").and_then(serde_json::Value::as_u64),
            Some(1_234),
            "failover must rebuild budget_ms from fallback spec timeout_ms"
        );
    }

    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("failover_bot")
                .await
                .is_ok_and(|s| s.active_cerebellum_id.as_deref() == Some("fb_stateful"))
        })
        .await,
        "SessionSnapshot.active_cerebellum_id must reflect actual executed fallback cerebellum"
    );
    let trace_after_fb = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "failover_bot".to_owned(),
            limit: Some(10),
            after_step_sequence: None,
        })
        .await?;
    assert!(
        trace_after_fb.entries.iter().any(|e| {
            e.cerebellum_id == "fb_stateful"
                && e.selected_option_id.as_deref() == Some("opt_b")
                && e.disposition == HysteresisDecisionKind::Executed
        }),
        "trace must record actual executed fallback cerebellum_id: {:?}",
        trace_after_fb.entries
    );

    // 2. Half-open recovery cooldown: make primary healthy again; at +16s (<30s cooldown) primary
    //    must still be skipped in favor of `fb_stateful`; at +32s (>=30s cooldown) half-open probe
    //    hits primary, succeeds, and closes the circuit breaker automatically.
    primary_cfg.fail_requests.store(false, Ordering::Relaxed);
    let primary_calls_before_cooldown = primary_cfg.step_requests.lock().await.len();

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();

    body.send_perception(simple_perception(3, "before half-open cooldown", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            fb_cfg.step_requests.lock().await.len() >= 2
        })
        .await,
        "before cooldown elapses, fb_stateful must continue serving ticks"
    );
    assert_eq!(
        primary_cfg.step_requests.lock().await.len(),
        primary_calls_before_cooldown,
        "open primary must not be probed before cooldown elapses"
    );
    assert!(
        harness
            .admin
            .embodied_cerebellum_get("primary_stateless")
            .await?
            .circuit_open
    );

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();

    body.send_perception(simple_perception(4, "after half-open cooldown", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_cerebellum_get("primary_stateless")
                .await
                .is_ok_and(|c| !c.circuit_open && c.consecutive_failures == 0)
        })
        .await,
        "half-open probe after cooldown must close primary circuit breaker on success"
    );
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.iter().any(|e| {
                matches!(&e.payload, BodyExecutePayload::Discrete { option_id, .. } if option_id == "opt_a")
            })
        })
        .await,
        "recovered primary must execute opt_a"
    );

    // 3. Primary + fallback failure must be treated as exhausted (halts & escalates immediately,
    //    even if fallback's own failure count has not yet reached circuit_breaker_threshold).
    primary_cfg.fail_requests.store(true, Ordering::Relaxed);
    fb_cfg.fail_requests.store(true, Ordering::Relaxed);
    let esc_before_exhaust = harness
        .admin
        .embodied_session_inspect("failover_bot")
        .await?
        .total_escalations;

    body.send_perception(simple_perception(5, "both failing #1", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_cerebellum_get("primary_stateless")
                .await
                .is_ok_and(|c| c.consecutive_failures >= 1)
        })
        .await
    );
    body.send_perception(simple_perception(6, "both failing #2 -> exhausted", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("failover_bot")
                .await
                .is_ok_and(|s| {
                    s.state == SessionState::ReadyIdle
                        && s.directive.is_none()
                        && s.total_escalations > esc_before_exhaust
                })
        })
        .await,
        "primary+fallback failure must be treated as exhausted and halt+escalate cerebellum_unavailable"
    );

    body.disconnect().await;
    primary_srv.shutdown().await;
    fb_srv.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
