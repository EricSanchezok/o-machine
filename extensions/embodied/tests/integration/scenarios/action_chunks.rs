// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionDimensionSpec, ActionMode, ActionSpaceSpec, BodyControlMode, BodyEvent,
    BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol, CerebellumUpsertRequest,
    DEFAULT_EMBODIED_GROUP, EmbodiedControlClient as _, EmbodiedRuntimeConfig,
    HysteresisDecisionKind, SessionState, SessionTraceRequest, TOOL_ATTACH, TOOL_SET_DIRECTIVE,
};
use proto::capability::{
    CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::control::BotSpawnRequest;
use proto::event::Part;
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

/// Scenario 9:
/// - Normal succeeding Body domain tool (`ping_sensor`) releases `BrainToolActive` cleanly via
///   `ToolLeaseGuard` so an immediately following `set_directive` transitions into
///   `CerebellumActive` and dispatches live `body.execute` commands.
/// - Consecutive `ActionChunk` ticks transmit non-empty RTC `chunk_spec.rtc_frozen_prefix`
///   derived from the previously dispatched trajectory.
/// - `ForwardWsTransport` dials out to a LAN WebSocket Body server, completes `body.handshake`,
///   and brings the Body online.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_9_normal_domain_tool_resumes_s1_action_chunk_rtc_and_forward_ws() -> TestResult {
    use futures_util::{SinkExt as _, StreamExt as _};
    use om_ext_embodied::contract::{BodyInboundEnvelope, BodyOutboundEnvelope};
    use serde_json::Value;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    // 1. Register ActionChunk Cerebellum (for RTC frozen-prefix verification) + DJev Cerebellum.
    let chunk_cfg = MockCerebellumConfig::default();
    let chunk_server = MockCerebellumServer::start(chunk_cfg.clone()).await?;
    let djev_cfg = MockCerebellumConfig::default();
    let djev_server = MockCerebellumServer::start(djev_cfg.clone()).await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "djev_tool_resume".to_owned(),
            display_name: None,
            protocol: CerebellumProtocol::DecisionEvaluate,
            endpoint: Some(djev_server.base_url.clone()),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: serde_json::Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "vla_rtc".to_owned(),
            display_name: None,
            protocol: CerebellumProtocol::ActionChunk,
            endpoint: Some(chunk_server.base_url.clone()),
            model: None,
            supported_action_modes: vec![ActionMode::ActionChunk],
            supports_vision: false,
            action_space_id: Some("arm_2dof".to_owned()),
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: serde_json::Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    // --- Part A: Normal domain tool completion must NOT wedge `BrainToolActive` ---
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "tool_resume_body".to_owned(),
            display_name: Some("Tool Resume Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("djev_tool_resume".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok_a = harness
        .admin
        .embodied_body_token_create("tool_resume_body")
        .await?;

    let fast_tool = CapabilitySpec {
        name: "ping_sensor".to_owned(),
        description: "Fast sensor self-check".to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        exposure: None,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    };
    let hs_a = make_handshake(
        "tool_resume_body",
        false,
        vec![ActionMode::DiscreteChoice],
        vec![fast_tool],
    );
    let body_a = MockWsBody::connect(harness.ws_addr, &tok_a.bearer_token, hs_a).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("tool_resume_body")
                .await
                .is_ok_and(|b| b.online && b.dynamic_group_name.is_some())
        })
        .await
    );
    let raw_group_a = harness
        .admin
        .embodied_body_get("tool_resume_body")
        .await?
        .dynamic_group_name
        .ok_or("missing dynamic group for tool_resume_body")?;

    body_a
        .send_perception(simple_perception(1, "ready", None))
        .await?;

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    let cap_ping = encode_remote_capability_name(&harness.ext_source, &raw_group_a, "ping_sensor");

    // Attach + invoke normal succeeding domain tool + immediately call set_directive.
    harness.oracle.push_turn(vec![
        CapabilityCall::new(
            "a1",
            cap_attach.clone(),
            json!({ "body_id": "tool_resume_body" }),
        ),
        CapabilityCall::new("a2", cap_ping, json!({})),
        CapabilityCall::new(
            "a3",
            cap_dir.clone(),
            json!({ "body_id": "tool_resume_body", "intent": "Advance immediately" }),
        ),
    ]);

    let bot_a = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("tool-resume-bot", "Run domain tool then directive")
                .with_parts(vec![Part::text("Run ping_sensor then set_directive.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot_a.id).await?;

    let snap_a = harness
        .admin
        .embodied_session_inspect("tool_resume_body")
        .await?;
    assert_eq!(
        snap_a.state,
        SessionState::CerebellumActive,
        "session must enter CerebellumActive after normal domain tool completes"
    );

    body_a
        .send_perception(simple_perception(2, "moving", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body_a.executes.lock().await.is_empty()
        })
        .await,
        "remote Cerebellum must dispatch body.execute after normal domain tool completion"
    );
    body_a.disconnect().await;

    // --- Part B: ActionChunk real RTC frozen-prefix handoff across consecutive ticks ---
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "rtc_arm".to_owned(),
            display_name: Some("RTC Arm".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("vla_rtc".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok_b = harness.admin.embodied_body_token_create("rtc_arm").await?;
    let mut hs_b = make_handshake("rtc_arm", false, vec![ActionMode::ActionChunk], Vec::new());
    hs_b.action_space_spec = Some(ActionSpaceSpec {
        action_space_id: "arm_2dof".to_owned(),
        coordinate_frame: Some("base_link".to_owned()),
        dt_ms: 2_000,
        horizon: 4,
        dimensions: vec![
            ActionDimensionSpec {
                name: "j0".to_owned(),
                unit: "rad".to_owned(),
                min: -3.0,
                max: 3.0,
            },
            ActionDimensionSpec {
                name: "j1".to_owned(),
                unit: "rad".to_owned(),
                min: -3.0,
                max: 3.0,
            },
        ],
    });
    let body_b = MockWsBody::connect(harness.ws_addr, &tok_b.bearer_token, hs_b).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("rtc_arm")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    harness.oracle.push_turn(vec![
        CapabilityCall::new("b1", cap_attach, json!({ "body_id": "rtc_arm" })),
        CapabilityCall::new(
            "b2",
            cap_dir,
            json!({ "body_id": "rtc_arm", "intent": "Smooth reach" }),
        ),
    ]);
    let bot_b = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("rtc-bot", "Run RTC ActionChunk")
                .with_parts(vec![Part::text("Attach rtc_arm and start reach.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot_b.id).await?;

    body_b
        .send_perception(simple_perception(1, "pose_1", None))
        .await?;
    // Wait for trace entry #1 (recorded after `record_action_chunk_dispatch`) so `last_action_chunk`
    // is deterministically recorded before sending tick #2 within the 4 * 2_000ms = 8s horizon.
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_trace(&SessionTraceRequest {
                    body_id: "rtc_arm".to_owned(),
                    limit: Some(10),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| !t.entries.is_empty())
        })
        .await
    );
    body_b
        .send_perception(simple_perception(2, "pose_2", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body_b.executes.lock().await.len() >= 2
        })
        .await
    );
    let rtc_reqs = chunk_cfg.step_requests.lock().await;
    assert!(
        rtc_reqs.len() >= 2,
        "expected at least 2 ActionChunk requests"
    );
    let second_prefix = rtc_reqs[1]
        .pointer("/chunk_spec/rtc_frozen_prefix")
        .and_then(Value::as_array)
        .ok_or("missing rtc_frozen_prefix on second ActionChunk step")?;
    assert!(
        !second_prefix.is_empty(),
        "second ActionChunk step must include non-empty rtc_frozen_prefix from previous trajectory"
    );
    drop(rtc_reqs);
    body_b.disconnect().await;

    // --- Part C: Real `ForwardWsTransport` outbound connector ---
    let fwd_listener = TcpListener::bind("127.0.0.1:0").await?;
    let fwd_addr = fwd_listener.local_addr()?;
    let fwd_task = tokio::spawn(async move {
        if let Ok((stream, _)) = fwd_listener.accept().await
            && let Ok(ws) = accept_async(stream).await
        {
            let (mut sink, mut rx) = ws.split();
            let hs = make_handshake(
                "lan_fwd_body",
                false,
                vec![ActionMode::DiscreteChoice],
                Vec::new(),
            );
            if let Ok(text) = serde_json::to_string(&BodyInboundEnvelope::Handshake(Box::new(hs))) {
                let _ = sink.send(Message::Text(text.into())).await;
            }
            while let Some(Ok(msg)) = rx.next().await {
                if let Message::Text(t) = msg
                    && let Ok(BodyOutboundEnvelope::Ping { timestamp_ms }) =
                        serde_json::from_str::<BodyOutboundEnvelope>(t.as_str())
                    && let Ok(pong) =
                        serde_json::to_string(&BodyInboundEnvelope::Pong { timestamp_ms })
                {
                    let _ = sink.send(Message::Text(pong.into())).await;
                }
            }
        }
    });

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "lan_fwd_body".to_owned(),
            display_name: Some("LAN Forward WS Body".to_owned()),
            transport: BodyTransportSpec::ForwardWs {
                url: format!("ws://{fwd_addr}"),
            },
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;

    assert!(
        wait_until(Duration::from_secs(4), || async {
            harness
                .admin
                .embodied_body_get("lan_fwd_body")
                .await
                .is_ok_and(|b| b.online)
        })
        .await,
        "ForwardWsTransport must connect to LAN Body WS server and bring Body online"
    );

    let rm_fwd = harness.admin.embodied_body_remove("lan_fwd_body").await?;
    assert!(rm_fwd.removed);
    fwd_task.abort();

    chunk_server.shutdown().await;
    djev_server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 11 (regression for live LIBERO + `SmolVLA` findings):
/// - `ActionChunk` lock-step execution drops pre-dispatch keepalive perceptions received while the
///   remote VLA HTTP call is in flight so zero duplicate chunks double-drive the Body.
/// - `BodyEvent::Alert { halt_cerebellum: true }` soft-pauses `CerebellumActive -> ReadyIdle`
///   (never `EmergencyHold`), dispatches `SoftPause`, wakes the Bot, AND resets per-code cooldown
///   on a new `set_directive` so consecutive `subtask_succeeded` alerts never get swallowed.
/// - Failed remote Cerebellum steps record `HysteresisDecisionKind::StepFailed` (not
///   `DroppedStaleRevision`) in `session.trace`.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_11_action_chunk_lockstep_alert_halt_and_step_failed_trace() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    let chunk_cfg = MockCerebellumConfig::default();
    let chunk_server = MockCerebellumServer::start(chunk_cfg.clone()).await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "vla_lockstep".to_owned(),
            display_name: Some("Lockstep VLA".to_owned()),
            protocol: CerebellumProtocol::ActionChunk,
            endpoint: Some(chunk_server.base_url.clone()),
            model: Some("smolvla-test".to_owned()),
            supported_action_modes: vec![ActionMode::ActionChunk],
            supports_vision: false,
            action_space_id: Some("arm_2dof".to_owned()),
            stateful_session: true,
            timeout_ms: Some(1_500),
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
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "lockstep_arm".to_owned(),
            display_name: Some("Lockstep Arm".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("vla_lockstep".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;

    let tok = harness
        .admin
        .embodied_body_token_create("lockstep_arm")
        .await?;
    let mut hs = make_handshake(
        "lockstep_arm",
        false,
        vec![ActionMode::ActionChunk],
        Vec::new(),
    );
    hs.action_space_spec = Some(ActionSpaceSpec {
        action_space_id: "arm_2dof".to_owned(),
        coordinate_frame: Some("base_link".to_owned()),
        dt_ms: 50,
        horizon: 4,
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
                .embodied_body_get("lockstep_arm")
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

    // 1. Attach and start directive #1.
    harness.oracle.push_turn(vec![
        CapabilityCall::new("a1", cap_attach, json!({ "body_id": "lockstep_arm" })),
        CapabilityCall::new(
            "a2",
            cap_dir.clone(),
            json!({ "body_id": "lockstep_arm", "intent": "pick up bowl one" }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new(
                "lockstep-bot",
                "Verify lockstep action chunking and consecutive alert halts",
            )
            .with_parts(vec![Part::text("Attach lockstep_arm and run task 1.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // Hold perception #1 inside the remote VLA step on a barrier, then push stale keepalive
    // perception #2 DURING the in-flight HTTP call. Lock-step pruning must discard #2 before
    // dispatching chunk #1 so a follow-up sentinel (#3) is the next executed chunk (never #2)!
    let (step1_entered, step1_release) = chunk_cfg.arm_step_gate().await;
    body.send_perception(simple_perception(1, "pre_chunk_0", None))
        .await?;
    tokio::time::timeout(Duration::from_secs(5), step1_entered).await??;
    body.send_perception(simple_perception(2, "keepalive_same_state", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("lockstep_arm")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 2)
        })
        .await,
        "keepalive perception #2 must arrive while step #1 is in flight"
    );
    let _ = step1_release.send(());
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_trace(&SessionTraceRequest {
                    body_id: "lockstep_arm".to_owned(),
                    limit: Some(10),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| !t.entries.is_empty())
        })
        .await,
        "chunk #1 must finish lock-step dispatch"
    );
    body.send_perception(simple_perception(3, "post_chunk_sentinel", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            body.executes.lock().await.len() >= 2
        })
        .await,
        "post-chunk sentinel perception #3 must trigger second chunk"
    );
    {
        let execs = body.executes.lock().await;
        assert_eq!(
            execs.len(),
            2,
            "stale pre-execution keepalive frame #2 must not trigger an overlapping ActionChunk"
        );
        assert_eq!(execs[0].source_perception_sequence, 1);
        assert_eq!(
            execs[1].source_perception_sequence, 3,
            "keepalive frame #2 must have been pruned in favor of post-chunk sentinel #3"
        );
    }

    // 2. Emit `subtask_succeeded` with `halt_cerebellum = true`: must soft-pause to ReadyIdle
    //    (NOT EmergencyHold), send SoftPause, and wake the Bot cleanly.
    body.send_event(BodyEvent::Alert {
        code: "subtask_succeeded".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: true,
        cooldown_secs: None,
        summary: "Task 1 finished".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;

    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("lockstep_arm")
                .await
                .is_ok_and(|s| s.state == SessionState::ReadyIdle && s.total_escalations == 1)
        })
        .await,
        "halt_cerebellum Alert must transition CerebellumActive -> ReadyIdle and escalate once"
    );
    assert!(
        body.controls
            .lock()
            .await
            .iter()
            .any(|s| s.mode == BodyControlMode::SoftPause),
        "halt_cerebellum Alert must dispatch SoftPause to Body"
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 3. Immediately start directive #2 (well within the 15s default cooldown!) and emit the exact
    //    same `subtask_succeeded` alert code: cooldown reset on set_directive must deliver it!
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "a3",
        cap_dir,
        json!({ "body_id": "lockstep_arm", "intent": "pick up bowl two" }),
    )]);
    harness
        .admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Start task 2 now.")],
            priority: proto::event::Priority::Normal,
            idempotency_key: None,
        })
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    body.send_event(BodyEvent::Alert {
        code: "subtask_succeeded".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: true,
        cooldown_secs: None,
        summary: "Task 2 finished".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;

    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("lockstep_arm")
                .await
                .is_ok_and(|s| s.state == SessionState::ReadyIdle && s.total_escalations == 2)
        })
        .await,
        "second directive's subtask_succeeded alert must not be suppressed by task 1's cooldown"
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 4. Trigger a remote Cerebellum HTTP 500 failure and verify `session.trace` records
    //    `HysteresisDecisionKind::StepFailed` (never `DroppedStaleRevision`).
    chunk_cfg.fail_requests.store(true, Ordering::Relaxed);
    let cap_dir_3 = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "a4",
        cap_dir_3,
        json!({ "body_id": "lockstep_arm", "intent": "trigger step failure" }),
    )]);
    harness
        .admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Start task 3.")],
            priority: proto::event::Priority::Normal,
            idempotency_key: None,
        })
        .await?;
    let _ = harness.wait_bot_call_idle(&bot.id, "a4").await?;
    body.send_perception(simple_perception(4, "fail_tick", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_trace(&om_ext_embodied::SessionTraceRequest {
                    body_id: "lockstep_arm".to_owned(),
                    limit: Some(20),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| {
                    t.entries
                        .iter()
                        .any(|e| e.disposition == HysteresisDecisionKind::StepFailed)
                })
        })
        .await,
        "HTTP 500 step failure must be recorded with disposition StepFailed"
    );

    body.disconnect().await;
    chunk_server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
