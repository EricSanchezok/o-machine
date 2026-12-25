// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyEvent, BodyPerceptionFrame, BodySkillFileSpec, BodySkillSpec,
    BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol, CerebellumUpsertRequest,
    DEFAULT_EMBODIED_GROUP, DiscreteOption, EmbodiedControlClient as _, EmbodiedRuntimeConfig,
    SessionState, TOOL_ATTACH, TOOL_SET_DIRECTIVE, body_dynamic_group_name,
};
use proto::capability::{
    CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

use super::count_bot_text_events;

fn directive_receipt_from_events(
    events: &[proto::event::Event],
    call_id: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    let text = events
        .iter()
        .find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id: cid,
                parts,
                is_error: false,
            } if cid == call_id => parts.iter().find_map(Part::as_text),
            _ => None,
        })
        .ok_or_else(|| format!("missing non-error CapabilityResult for '{call_id}'"))?;
    Ok(serde_json::from_str(text)?)
}

/// Scenario 34: Explicit Brain stage directive (`ttl_secs`) expiring on a Body with
/// `default_activity` MUST smoothly resume `default_activity` (never freezing the body) AND
/// dispatch a non-halting `directive_expired` wakeup to the bound Brain Bot, while surfacing
/// `directive_mode=default` in `BeforeInfer`.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_34_stage_ttl_expiry_resumes_default_and_wakes_brain() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;
    let cfg = MockCerebellumConfig::default();
    let server = MockCerebellumServer::start(cfg.clone()).await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "openrouter_ttl".to_owned(),
            display_name: Some("TTL OpenRouter".to_owned()),
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(format!("{}/api/alpha/decisions", server.base_url)),
            model: Some("liquid/d1.3-ultra".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("or_test_key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "ttl_bot".to_owned(),
            display_name: Some("TTL Stage Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("openrouter_ttl".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(50),
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("ttl_bot").await?;

    let mut hs = make_handshake(
        "ttl_bot",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.supports_projection_context = true;
    hs.default_activity = Some("Enjoy life freely while awaiting guidance.".to_owned());
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;

    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_body_get("ttl_bot")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_directive = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("ttl_att", cap_attach, json!({ "body_id": "ttl_bot" })),
        CapabilityCall::new(
            "ttl_dir",
            cap_directive,
            json!({
                "body_id": "ttl_bot",
                "intent": "Stay inside shelter and sort chests for 3s stage.",
                "ttl_secs": 3
            }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("ttl-brain", "Test stage directive TTL wakeup")
                .with_parts(vec![Part::text("Attach and run a 3s stage directive.")]),
        )
        .await?;
    let initial_events = harness.wait_bot_call_idle(&bot.id, "ttl_dir").await?;

    // Capture installed state & revision directly from `ttl_dir`'s receipt so CI pauses
    // can never shift `stage_rev` past expiry.
    let receipt = directive_receipt_from_events(&initial_events, "ttl_dir")?;
    assert_eq!(
        serde_json::from_value::<SessionState>(receipt["state"].clone())?,
        SessionState::CerebellumActive
    );
    let stage_rev = receipt["directive_revision"]
        .as_u64()
        .ok_or("missing directive_revision in ttl_dir receipt")?;

    // Emit an active non-empty-options perception frame and wait for the 3s stage TTL timer to fire.
    body.send_perception(BodyPerceptionFrame {
        projection: Some(om_ext_embodied::BodyProjection {
            directive_revision: stage_rev,
            decision_axes: Vec::new(),
            topics: BTreeMap::new(),
            suppress_confidence_escalation: true,
            request_directive_resume: false,
        }),
        control_revision: 0,
        sequence: 1,
        timestamp_ms: 1_796_741_000_000,
        summary_text: "MC night pos=(10,64,10) hp=20/20 food=20/20 | no exposed hostiles"
            .to_owned(),
        state: json!({ "connected": true }),
        tensors: Vec::new(),
        frames: Vec::new(),
        cues: Vec::new(),
        active_execution: None,
        options: vec![
            DiscreteOption {
                id: "opt_hold".to_owned(),
                label: "Stay here".to_owned(),
                tags: vec!["rest".to_owned()],
                target_ref: None,
                interruptible: true,
                preempt_hysteresis: false,
                estimated_duration_ms: None,
            },
            DiscreteOption {
                id: "opt_walk".to_owned(),
                label: "Walk east".to_owned(),
                tags: vec!["move".to_owned()],
                target_ref: None,
                interruptible: true,
                preempt_hysteresis: false,
                estimated_duration_ms: None,
            },
        ],
    })
    .await?;

    // 1. Session must advance revision, stay CerebellumActive (smooth fallback to default_activity),
    //    and record the non-halting `directive_expired` escalation.
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .admin
                .embodied_session_inspect("ttl_bot")
                .await
                .is_ok_and(|s| {
                    s.directive_revision > stage_rev
                        && s.state == SessionState::CerebellumActive
                        && s.total_escalations >= 1
                })
        })
        .await,
        "expired stage directive must smoothly resume default_activity and dispatch directive_expired"
    );

    // 2. Bound Brain Bot must wake up with a non-halting `directive_expired` [Body update].
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness.bot_events(&bot.id).await.is_ok_and(|events| {
                events.iter().any(|e| {
                    if let EventKind::User { parts } = &e.kind {
                        parts.iter().any(|p| {
                            matches!(
                                p,
                                Part::Text { text }
                                    if text.contains("[Body update]")
                                        && text.contains("code: directive_expired")
                                        && text.contains("motion_paused: false")
                            )
                        })
                    } else {
                        false
                    }
                })
            })
        })
        .await,
        "Brain Bot must receive non-halting directive_expired wakeup even when default_activity resumes"
    );
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .admin
                .bots()
                .get(&bot.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.status == kernel::store::BotStatus::Idle)
        })
        .await
    );

    // 3. BeforeInfer on the wakeup turn must expose `directive_mode=default`.
    let seen = harness.oracle.take_seen();
    let saw_default_mode = seen.iter().any(|(_, items, _)| {
        items.contains("<embodied_session body=\"ttl_bot\">")
            && items.contains("directive_mode=default")
    });
    assert!(
        saw_default_mode,
        "BeforeInfer must surface directive_mode=default after stage fallback"
    );

    // 4. Empty-options inactive Body (e.g. offline Lobby / docked standby): an expiring `ttl_secs`
    //    directive MUST retire silently to default standby without dispatching `directive_expired`
    //    or waking the Brain Bot. Enter empty-options Lobby state BEFORE setting the 1s TTL so
    //    CI pauses can never cause premature expiry while options are non-empty.
    body.send_perception(BodyPerceptionFrame {
        projection: None,
        control_revision: 0,
        sequence: 2,
        timestamp_ms: 1_796_741_002_000,
        summary_text: "Offline Lobby (not connected; no actionable options).".to_owned(),
        state: json!({ "connected": false, "lobby": true }),
        tensors: Vec::new(),
        frames: Vec::new(),
        cues: Vec::new(),
        active_execution: None,
        options: Vec::new(),
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("ttl_bot")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 2)
        })
        .await,
        "empty-options Lobby frame must arrive before arming 1s lobby directive"
    );

    let esc_before_lobby_expiry = harness
        .admin
        .embodied_session_inspect("ttl_bot")
        .await?
        .total_escalations;
    let cap_directive_again = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "ttl_lobby_dir",
        cap_directive_again,
        json!({
            "body_id": "ttl_bot",
            "intent": "Stay offline in lobby until summoned.",
            "ttl_secs": 2
        }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Set a 2s lobby directive.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let lobby_events = harness.wait_bot_call_idle(&bot.id, "ttl_lobby_dir").await?;
    let _ = harness.oracle.take_seen();

    let lobby_receipt = directive_receipt_from_events(&lobby_events, "ttl_lobby_dir")?;
    let lobby_stage_rev = lobby_receipt["directive_revision"]
        .as_u64()
        .ok_or("missing directive_revision in ttl_lobby_dir receipt")?;

    // Wait directly for the 2s per-directive TTL timer to retire silently and publish default projection.
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .admin
                .embodied_session_inspect("ttl_bot")
                .await
                .is_ok_and(|s| s.directive_revision > lobby_stage_rev)
        })
        .await,
        "expired directive on empty-options inactive body must still retire to default standby"
    );
    assert!(
        wait_until(Duration::from_secs(10), || async {
            body.projection_contexts
                .lock()
                .await
                .iter()
                .any(|ctx| ctx.directive_revision > lobby_stage_rev)
        })
        .await,
        "retired lobby directive must publish fallback default projection context"
    );
    // Run a sentinel Brain turn after retirement to prove no `directive_expired` wakeup was queued.
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Confirm silent lobby expiry sentinel.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let events_after_lobby = harness.wait_bot_idle(&bot.id).await?;
    let after_lobby_expiry = harness.admin.embodied_session_inspect("ttl_bot").await?;
    assert_eq!(
        after_lobby_expiry.total_escalations, esc_before_lobby_expiry,
        "inactive empty-options body expiry must not emit directive_expired escalation"
    );
    let expired_wakeup_count = events_after_lobby
        .iter()
        .filter(|e| {
            matches!(
                &e.kind,
                EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("code: directive_expired")))
            )
        })
        .count();
    assert_eq!(
        expired_wakeup_count, 1,
        "inactive empty-options body expiry must not queue a second directive_expired wakeup"
    );
    assert_eq!(
        harness.oracle.take_seen().len(),
        1,
        "only the explicit sentinel turn should have executed after silent lobby expiry"
    );

    body.disconnect().await;
    server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 38:
/// - Per-directive `ttl_secs` timer expires during complete perception silence & Brain-only mode
/// - `DialogueWatermarkState::end_brain_call` does NOT advance `brain_seen_seq` to `last_accepted_by_inbox_seq`
///   (only `on_before_infer` promotes inbox acceptance into `brain_seen_seq`)
/// - Stale/superseded connections preserve grace-retained & newer-connection mounts, and
///   `set_enabled(false)` / `body.remove` cleanly reap per-Body slow workers
/// - Reverse-WS `accept_hdr_async` honors cancellation on shutdown despite slowloris TCP clients
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_38_ttl_silence_brain_only_dialogue_watermark_ws_hardening_and_activity()
-> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        disconnect_grace_secs: 60,
        ..EmbodiedRuntimeConfig::default()
    };
    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;

    // Brain-only Body (`cerebellum_disabled = true`, no `default_activity`) with a locked mutating
    // tool (`arm_step`) + remote skill so we can verify TTL timer, dialogue watermark, reconnect
    // mount preservation, and activity scrubbing in one cohesive run.
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "brain_only_body".to_owned(),
            display_name: Some("Brain-Only Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(10),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("brain_only_body")
        .await?;

    let make_body_hs = || {
        let mut hs = make_handshake(
            "brain_only_body",
            false,
            vec![ActionMode::DiscreteChoice],
            vec![CapabilitySpec {
                name: "arm_step".to_owned(),
                description: "Serialized actuating step".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": { "step": { "type": "string" } },
                    "additionalProperties": false
                }),
                locks: vec!["exclusive_arm".to_owned()],
                interrupt_policy: InterruptPolicy::Cancel,
                exposure: None,
                effect: proto::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            }],
        );
        hs.skills = vec![BodySkillSpec {
            name: "brain-only-manual".to_owned(),
            description: "Operational manual".to_owned(),
            content: "# Manual\nUse arm_step carefully.".to_owned(),
            files: vec![BodySkillFileSpec {
                path: "notes.md".to_owned(),
                content: "extra note".to_owned(),
                executable: false,
            }],
            requires: Vec::new(),
        }];
        hs
    };

    let body1 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, make_body_hs()).await?;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .admin
                .embodied_body_get("brain_only_body")
                .await
                .is_ok_and(|b| b.online && b.dynamic_group_name.is_some())
        })
        .await
    );

    // Supersede body1 immediately with body2 and disconnect body1 -> body2's dynamic group and
    // skills must remain mounted (stale disconnect must not unmount newer connection).
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, make_body_hs()).await?;
    body1.disconnect().await;
    // Confirm the new connection can still update safety state and answer a live sense RPC
    // after the old connection leaves. Safety admission does not wait for background I/O.
    body.send_event(BodyEvent::SafetyLockChanged {
        locked: true,
        reason: "supersede sentinel".to_owned(),
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("brain_only_body")
                .await
                .is_ok_and(|s| s.body_safety_locked)
        })
        .await
    );
    body.send_event(BodyEvent::SafetyLockChanged {
        locked: false,
        reason: "clear supersede sentinel".to_owned(),
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("brain_only_body")
                .await
                .is_ok_and(|s| !s.body_safety_locked)
        })
        .await
    );
    let _ = harness
        .admin
        .embodied_body_sense(&om_ext_embodied::BodySenseRpcRequest {
            body_id: "brain_only_body".to_owned(),
            include_media: false,
            stream_ids: Vec::new(),
        })
        .await?;
    let after_supersede = harness.admin.embodied_body_get("brain_only_body").await?;
    assert!(after_supersede.online);
    assert_eq!(
        after_supersede.dynamic_group_name.as_deref(),
        Some(body_dynamic_group_name("brain_only_body").as_str())
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    let dyn_group = body_dynamic_group_name("brain_only_body");
    let cap_arm = encode_remote_capability_name(&harness.ext_source, &dyn_group, "arm_step");

    // 1. Brain-only mode + complete perception silence: `ttl_secs: 2` MUST fire via the per-directive
    //    timer without receiving any perception frames!
    harness.oracle.push_turn(vec![
        CapabilityCall::new("b1", cap_attach, json!({ "body_id": "brain_only_body" })),
        CapabilityCall::new(
            "b2",
            cap_dir,
            json!({
                "body_id": "brain_only_body",
                "intent": "Timed brain-only phase",
                "ttl_secs": 2
            }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("brain-only-bot", "Test Brain-only TTL and watermark")
                .with_parts(vec![Part::text("Attach and set timed directive.")]),
        )
        .await?;
    let b2_events = harness.wait_bot_call_idle(&bot.id, "b2").await?;

    let b2_receipt = directive_receipt_from_events(&b2_events, "b2")?;
    assert_eq!(
        serde_json::from_value::<SessionState>(b2_receipt["state"].clone())?,
        SessionState::ReadyIdle
    );
    assert_eq!(
        b2_receipt["directive_intent"].as_str(),
        Some("Timed brain-only phase")
    );
    let ttl_rev = b2_receipt["directive_revision"]
        .as_u64()
        .ok_or("missing directive_revision in b2 receipt")?;

    // Wait with ZERO perceptions sent; timer must expire directive and wake Brain with `directive_expired`.
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .admin
                .embodied_session_inspect("brain_only_body")
                .await
                .is_ok_and(|s| {
                    s.directive_revision > ttl_rev
                        && s.directive.is_none()
                        && s.total_escalations >= 1
                })
        })
        .await,
        "per-directive ttl_secs timer must fire during perception silence and Brain-only mode"
    );
    assert!(
        wait_until(Duration::from_secs(10), || async {
            count_bot_text_events(&harness, &bot.id, "code: directive_expired")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await,
        "Brain Bot must receive directive_expired wakeup after Brain-only TTL expiry"
    );
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .admin
                .bots()
                .get(&bot.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.status == kernel::store::BotStatus::Idle)
        })
        .await
    );

    // 2. Dialogue watermark: two lock-serialized direct calls in ONE LLM step (zero BeforeInfer
    //    between them). Dialogue #55 arrives while call 1 is held on a deterministic tool barrier
    //    (`dialogue_watermark: Some(0)`). `end_brain_call()` must NOT advance `brain_seen_seq` to
    //    `last_accepted_by_inbox_seq` (55), so call 2 must still receive `dialogue_watermark == Some(0)`, while
    //    call 3 on the next turn (after `BeforeInfer` runs at turn start) receives `Some(55)`.
    body.tool_calls.lock().await.clear();
    let (w1_entered, w1_release) = body.arm_tool_gate().await;
    harness.oracle.push_turn(vec![
        CapabilityCall::new("w1", cap_arm.clone(), json!({ "step": "first" })),
        CapabilityCall::new("w2", cap_arm.clone(), json!({ "step": "second" })),
    ]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Run serialized arm steps.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), w1_entered).await??;
    // Inject relevant dialogue while call 1 is deterministically held on `tool_gate`.
    body.send_event(BodyEvent::Dialogue {
        batch_id: "end_brain_call_guard".to_owned(),
        pending: false,
        lines: vec![om_ext_embodied::Utterance {
            sequence: 55,
            received_at_ms: 1_797_100_000_055,
            channel: om_ext_embodied::DialogueChannel::Public,
            peer: None,
            speaker: "Operator".to_owned(),
            text: "Hold on before step two!".to_owned(),
            relevant: true,
            scene: json!({}),
        }],
    })
    .await?;
    // Sync on a follow-up perception frame so `Dialogue #55` has deterministically entered
    // `record_batch` and been handed to the dialogue worker while call 1 is still held.
    let mut dlg55_sync = simple_perception(1, "sync after dialogue #55", None);
    dlg55_sync.options.clear();
    body.send_perception(dlg55_sync).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("brain_only_body")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 1)
        })
        .await
    );
    let _ = w1_release.send(());
    let _ = harness.wait_bot_call_idle(&bot.id, "w2").await?;
    // Ensure Dialogue #55's queued wakeup turn has also completed on `Timeline::Bot` so
    // `last_accepted_by_inbox_seq = 55` is deterministically visible to `BeforeInfer` on the next turn.
    assert!(
        wait_until(Duration::from_secs(5), || async {
            count_bot_text_events(&harness, &bot.id, "Hold on before step two!")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await,
        "Dialogue #55 must be delivered to Bot before starting w3"
    );
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .bots()
                .get(&bot.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.status == kernel::store::BotStatus::Idle)
        })
        .await
    );

    // Start a fresh turn so `BeforeInfer` fires at turn start and advances `brain_seen_seq` to 55.
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "w3",
        cap_arm,
        json!({ "step": "third_after_before_infer" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Run third step after BeforeInfer.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    let _ = harness.wait_bot_call_idle(&bot.id, "w3").await?;
    {
        let calls = body.tool_calls.lock().await;
        assert_eq!(calls.len(), 3, "expected all 3 arm_step invocations");
        assert_eq!(calls[0].dialogue_watermark, Some(0));
        assert_eq!(
            calls[1].dialogue_watermark,
            Some(0),
            "end_brain_call must not advance brain_seen_seq to last_accepted_by_inbox_seq (55) before BeforeInfer"
        );
        assert_eq!(
            calls[2].dialogue_watermark,
            Some(55),
            "next turn after BeforeInfer must advance brain_seen_seq to last_accepted_by_inbox_seq (55)"
        );
    }

    // 3. Slowloris raw TCP socket stalling inside `accept_hdr_async` must not block shutdown or
    //    prevent clean disable/remove slow-worker reaping.
    let _stalled_tcp = tokio::net::TcpStream::connect(harness.ws_addr).await?;
    let disabled = harness
        .admin
        .embodied_body_set_enabled("brain_only_body", false)
        .await?;
    assert!(!disabled.spec.enabled);
    assert!(!disabled.online);
    let removed = harness
        .admin
        .embodied_body_remove("brain_only_body")
        .await?;
    assert!(removed.removed);

    body.disconnect().await;
    tokio::time::timeout(Duration::from_secs(10), harness.shutdown())
        .await
        .map_err(|_| "harness.shutdown hung on stalled reverse-WS handshake")?;
    Ok(())
}
