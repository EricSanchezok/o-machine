// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyBindCerebellumRequest, BodyPerceptionFrame, BodyTransportSpec,
    BodyUpsertRequest, CerebellumProtocol, CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP,
    DiscreteOption, EmbodiedControlClient as _, EmbodiedRuntimeConfig, HysteresisDecisionKind,
    MediaFrameHeader, SessionTraceRequest, TOOL_ATTACH, TOOL_LIST_BODIES, TOOL_SET_DIRECTIVE,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TINY_JPEG, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

/// Scenario 14: Official `TypeSafe` `SystemOne` (`/v1/systemone`), `OpenRouter` Decisions
/// (`/api/alpha/decisions`), and graceful empty-`options[]` Lobby skip in `DiscreteChoice`.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_14_typesafe_systemone_dialect_and_empty_options_lobby_skip() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    let cereb_cfg = MockCerebellumConfig::default();
    let cereb_server = MockCerebellumServer::start(cereb_cfg.clone()).await?;

    // 1. Register first-class TypeSafe SystemOne using `/v1` base prefix
    //    (verifies no `/v1/v1/systemone` double-path regression) and verify live `cerebellum.test`.
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "typesafe_jev".to_owned(),
            display_name: Some("TypeSafe Jev".to_owned()),
            protocol: CerebellumProtocol::TypeSafeSystemOne,
            endpoint: Some(format!("{}/v1", cereb_server.base_url)),
            model: Some("jev-latest".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("apikey_mock_typesafe".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    let probe = harness
        .admin
        .embodied_cerebellum_test("typesafe_jev")
        .await?;
    assert!(probe.ok, "TypeSafe SystemOne probe failed: {probe:?}");

    // Also verify first-class OpenRouter Decisions using `/api/alpha` base prefix
    // (verifies no `/api/alpha/api/alpha/decisions` double-path regression and `choices` parsing).
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "openrouter_jev".to_owned(),
            display_name: Some("OpenRouter Decisions".to_owned()),
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(format!("{}/api/alpha", cereb_server.base_url)),
            model: Some("~typesafe/jev-latest".to_owned()),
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
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;
    let or_probe = harness
        .admin
        .embodied_cerebellum_test("openrouter_jev")
        .await?;
    assert!(
        or_probe.ok,
        "OpenRouter Decisions probe failed: {or_probe:?}"
    );

    // Clear probe requests before testing the Body control loop.
    cereb_cfg.step_requests.lock().await.clear();

    // 2. Register Body bound to `typesafe_jev`, attach Bot, set directive.
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "mc_lobby".to_owned(),
            display_name: Some("Minecraft Lobby Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("typesafe_jev".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("mc_lobby").await?;
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, {
        let mut hello = make_handshake(
            "mc_lobby",
            false,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        );
        hello.supports_projection_context = true;
        hello.default_activity = Some("Observe the world".into());
        hello
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("mc_lobby")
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
        CapabilityCall::new("s14_attach", cap_attach, json!({ "body_id": "mc_lobby" })),
        CapabilityCall::new(
            "s14_dir",
            cap_dir,
            json!({ "body_id": "mc_lobby", "intent": "Gather oak logs when connected" }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("mc-bot", "Drive mc_lobby")
                .with_parts(vec![Part::text("Attach and drive mc_lobby.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 3. Emit Lobby perception frames with empty `options: []` (seq 1..=3) and an unprojected
    //    frame (seq 4) immediately before connected projected frame (seq 5). FIFO WebSocket order
    //    proves seq 1..=4 were all skipped cleanly without invoking remote Cerebellum!
    for seq in 1..=3 {
        body.send_perception(BodyPerceptionFrame {
            projection: None,
            control_revision: 0,
            sequence: seq,
            timestamp_ms: 1_796_738_000_000 + i64::try_from(seq).unwrap_or(0) * 100,
            summary_text: "Lobby (not connected to any server)".to_owned(),
            state: json!({ "connected": false }),
            tensors: Vec::new(),
            frames: Vec::new(),
            cues: Vec::new(),
            active_execution: None,
            options: Vec::new(),
        })
        .await?;
    }
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("mc_lobby")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 3)
        })
        .await,
        "empty-options Lobby frames 1..=3 must reach session"
    );
    let session_lobby = harness.admin.embodied_session_inspect("mc_lobby").await?;

    // 4. Send unprojected seq 4 followed by projected seq 5 (`fresh`) -> TypeSafe SystemOne fires
    //    exclusively for seq 5 with `state` + object `questions` (`action`, `axis:pace`, `escalation`)!
    body.send_perception(simple_perception(4, "Obsolete task", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("mc_lobby")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 4)
        })
        .await,
        "unprojected frame seq=4 must reach session before seq=5"
    );
    let mut fresh = simple_perception(5, "Connected in forest biome", None);
    fresh.projection = Some(om_ext_embodied::contract::BodyProjection {
        directive_revision: session_lobby.directive_revision,
        decision_axes: vec![om_ext_embodied::contract::DecisionAxisSpec {
            name: "speed_mode".into(),
            instructions: "Choose a pace".into(),
            choices: [("walk".into(), "Walk".into()), ("run".into(), "Run".into())].into(),
            min_hold_ms: None,
            switch_margin: None,
        }],
        topics: [(
            "notice".into(),
            om_ext_embodied::contract::BodyProjectionTopic::new(
                "Ask about the route",
                om_ext_embodied::EscalationUrgency::Normal,
                false,
            ),
        )]
        .into(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    let mut dense = fresh.clone();
    dense.sequence += 1;
    let template = &fresh.options[0];
    dense.options = (0..320)
        .map(|index| DiscreteOption {
            id: format!("object_{index:03}"),
            label: format!("Inspect object {index}"),
            ..template.clone()
        })
        .collect();
    body.send_perception(fresh).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            !body.executes.lock().await.is_empty()
        })
        .await,
        "expected Body to receive execute command once options[] became non-empty"
    );
    {
        let execs = body.executes.lock().await;
        assert_eq!(execs.len(), 1);
        assert_eq!(
            execs[0].source_perception_sequence, 5,
            "frames 1..=4 (empty options / missing projection) must be skipped cleanly"
        );
    }
    let cb_status = harness
        .admin
        .embodied_cerebellum_get("typesafe_jev")
        .await?;
    assert_eq!(cb_status.consecutive_failures, 0);
    assert!(!cb_status.circuit_open);
    let trace_after_first = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "mc_lobby".to_owned(),
            limit: Some(10),
            after_step_sequence: None,
        })
        .await?;
    assert!(
        !trace_after_first
            .entries
            .iter()
            .any(|e| e.disposition == HysteresisDecisionKind::StepFailed),
        "empty options[] / unprojected ticks must not emit StepFailed trace entries: {:?}",
        trace_after_first.entries
    );
    let session_connected = harness.admin.embodied_session_inspect("mc_lobby").await?;
    assert_eq!(
        session_connected.total_steps, 1,
        "first connected tick after Lobby skip must be recorded as total_steps == 1"
    );

    let captured = cereb_cfg.step_requests.lock().await;
    assert_eq!(captured.len(), 1);
    let first_payload = &captured[0];
    assert_eq!(
        first_payload
            .get("model")
            .and_then(serde_json::Value::as_str),
        Some("jev-latest")
    );
    assert!(
        first_payload
            .get("state")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| s.contains("Gather oak logs") && s.contains("forest biome")),
        "TypeSafe SystemOne payload must combine prefix + suffix into 'state'"
    );
    assert!(
        first_payload
            .pointer("/questions/action/criteria/opt_a")
            .is_some()
            && first_payload
                .pointer("/questions/axis:speed_mode/criteria")
                .is_some()
            && first_payload
                .pointer("/questions/escalation/criteria/none")
                .is_some(),
        "TypeSafe SystemOne payload must use object questions with criteria maps: {first_payload}"
    );
    drop(captured);

    body.send_perception(dense).await?;
    assert!(
        wait_until(Duration::from_secs(4), || async {
            body.executes.lock().await.len() == 2
        })
        .await,
        "a dense menu must execute a concrete choice"
    );
    let commands = body.executes.lock().await;
    let issued = serde_json::to_value(&commands[1])?;
    assert_eq!(
        issued.pointer("/payload/option_id"),
        Some(&json!("object_000"))
    );
    drop(commands);
    let requests = cereb_cfg.step_requests.lock().await;
    let questions = &requests[1]["questions"];
    assert_eq!(
        questions["group0"]["criteria"]
            .as_object()
            .map(serde_json::Map::len),
        Some(255)
    );
    assert!(questions["group1"]["criteria"]["object_319"].is_string());
    drop(requests);

    body.disconnect().await;
    cereb_server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 17:
/// - `<ns>.cerebellum.catalog` returns all 8 first-class protocols, canonical defaults, and curated models.
/// - `<ns>.cerebellum.discover_models` supports live `OpenRouter` discovery, 5-min TTL caching,
///   `vision_only` / `free_only` / `query` / `refresh` filtering, and rejects custom `endpoint`
///   from non-Control actors fail-closed.
/// - `<ns>.cerebellum.test` probes unsaved drafts (ephemeral `api_key` AND `reuse_secret_from_id`)
///   without persisting anything to the registry or vault.
/// - `<ns>.cerebellum.patch` supports switching `protocol` and `clear_default_for_mode`.
/// - Live multimodal ticks across `openrouter_decisions`, `typesafe_systemone`, `gemini_decisions`
///   (both wrapped `answers` and flat top-level responses), and `open_ai_decisions` verify every
///   wire format, multimodal payload, auth header (`x-goog-api-key`, `TypeSafe-Danger-Zone-Images`,
///   `Authorization`), and `extra` pass-through.
/// - Bot surface (`list_bodies` / `attach` / `set_directive`) exposes `autonomous_control: bool`,
///   omits `active_cerebellum_id`, and rejects removed `cerebellum_id` / `cerebellum_override`.
async fn send_visual_tick(body: &MockWsBody, seq: u64, frame_id: &str) -> TestResult {
    let fid = frame_id.to_owned();
    let hdr = MediaFrameHeader {
        stream_id: "primary_rgb".to_owned(),
        frame_id: fid.clone(),
        sequence: seq,
        mime: "image/jpeg".to_owned(),
        width: Some(64),
        height: Some(64),
        timestamp_ms: 1_796_738_000_000 + i64::try_from(seq).unwrap_or(0) * 100,
    };
    body.send_media_frame(&hdr, TINY_JPEG).await?;
    let mut perc = simple_perception(seq, &format!("visual tick {seq}"), None);
    perc.frames.push(om_ext_embodied::MediaFrameRef {
        stream_id: "primary_rgb".to_owned(),
        frame_id: fid,
        mime: "image/jpeg".to_owned(),
        width: Some(64),
        height: Some(64),
        data_base64: None,
    });
    body.send_perception(perc).await
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_17_first_class_decision_protocols_catalog_discovery_draft_probe_and_bot_surface()
-> TestResult {
    use om_ext_embodied::{
        CerebellumDiscoverModelsRequest, CerebellumDraftSpec, CerebellumPatchRequest,
    };
    use sdk::{ClientConfig, OMachineClient};

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;
    let cereb_cfg = MockCerebellumConfig::default();
    let mock_cereb = MockCerebellumServer::start(cereb_cfg.clone()).await?;

    // 1. `<ns>.cerebellum.catalog` returns first-class protocols with accurate defaults & curated models.
    let catalog = harness.admin.embodied_cerebellum_catalog().await?;
    assert!(!catalog.protocols.is_empty());
    let or_desc = catalog
        .protocols
        .iter()
        .find(|p| p.protocol == CerebellumProtocol::OpenRouterDecisions)
        .ok_or("missing openrouter_decisions in catalog")?;
    assert!(or_desc.requires_model);
    assert!(or_desc.supports_live_model_discovery);
    assert!(or_desc.supports_vision_by_default);
    assert!(!or_desc.recommended_models.is_empty());
    let gem_desc = catalog
        .protocols
        .iter()
        .find(|p| p.protocol == CerebellumProtocol::GeminiDecisions)
        .ok_or("missing gemini_decisions in catalog")?;
    assert_eq!(
        gem_desc.default_auth_header.as_deref(),
        Some("x-goog-api-key")
    );
    assert_eq!(gem_desc.default_model.as_deref(), Some("gemini-decision-1"));

    // 2. `<ns>.cerebellum.discover_models`: live fetch -> TTL cache hit -> filters -> refresh + SSRF guard.
    let disc_live = harness
        .admin
        .embodied_cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(mock_cereb.base_url.clone()),
            query: None,
            vision_only: false,
            free_only: false,
            refresh: false,
        })
        .await?;
    assert!(!disc_live.cached);
    assert_eq!(disc_live.models.len(), 3);
    assert_eq!(cereb_cfg.models_fetch_count.load(Ordering::Relaxed), 1);

    let disc_vision = harness
        .admin
        .embodied_cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(mock_cereb.base_url.clone()),
            query: None,
            vision_only: true,
            free_only: false,
            refresh: false,
        })
        .await?;
    assert!(disc_vision.cached);
    assert_eq!(disc_vision.models.len(), 2);
    assert_eq!(cereb_cfg.models_fetch_count.load(Ordering::Relaxed), 1);

    let disc_free = harness
        .admin
        .embodied_cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(mock_cereb.base_url.clone()),
            query: None,
            vision_only: false,
            free_only: true,
            refresh: false,
        })
        .await?;
    assert!(disc_free.cached);
    assert_eq!(disc_free.models.len(), 1);
    assert_eq!(disc_free.models[0].id, "openrouter/free-text-decision");

    let disc_query = harness
        .admin
        .embodied_cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(mock_cereb.base_url.clone()),
            query: Some("liquid".to_owned()),
            vision_only: false,
            free_only: false,
            refresh: false,
        })
        .await?;
    assert_eq!(disc_query.models.len(), 1);
    assert_eq!(disc_query.models[0].id, "liquid/d1.3-ultra");

    let disc_refresh = harness
        .admin
        .embodied_cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(mock_cereb.base_url.clone()),
            query: None,
            vision_only: false,
            free_only: false,
            refresh: true,
        })
        .await?;
    assert!(!disc_refresh.cached);
    assert_eq!(cereb_cfg.models_fetch_count.load(Ordering::Relaxed), 2);

    // Non-Control actor passing a custom endpoint must be rejected fail-closed (SSRF boundary).
    let ext_as_caller =
        OMachineClient::new(ClientConfig::new(&harness.endpoint, &harness.ext_token))?;
    assert!(
        ext_as_caller
            .embodied_cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
                protocol: CerebellumProtocol::OpenRouterDecisions,
                endpoint: Some(mock_cereb.base_url.clone()),
                query: None,
                vision_only: false,
                free_only: false,
                refresh: false,
            })
            .await
            .is_err(),
        "non-Control caller must not override discover_models upstream endpoint"
    );

    // 3. Draft probe with ephemeral `api_key` leaves zero persisted records.
    cereb_cfg.step_requests.lock().await.clear();
    cereb_cfg.step_headers.lock().await.clear();
    let draft_or = harness
        .admin
        .embodied_cerebellum_test_draft(&CerebellumDraftSpec {
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(format!("{}/api/alpha/decisions", mock_cereb.base_url)),
            model: Some("liquid/d1.3-ultra".to_owned()),
            supported_action_modes: Vec::new(),
            supports_vision: true,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            api_key: Some("sk-or-ephemeral-probe".to_owned()),
            reuse_secret_from_id: None,
            auth_header_name: None,
            extra: Map::new(),
        })
        .await?;
    assert!(draft_or.ok, "draft OpenRouter probe failed: {draft_or:?}");
    assert_eq!(draft_or.cerebellum_id, None);
    assert_eq!(
        draft_or.resolved_model.as_deref(),
        Some("liquid/d1.3-ultra")
    );
    assert_eq!(
        cereb_cfg
            .step_headers
            .lock()
            .await
            .last()
            .and_then(|h| h.get("authorization"))
            .map(String::as_str),
        Some("Bearer sk-or-ephemeral-probe")
    );
    let list_after_draft = harness
        .admin
        .embodied_cerebellum_list(&om_ext_embodied::CerebellumListRequest::default())
        .await?;
    assert!(
        list_after_draft.cerebellums.is_empty(),
        "draft probe must not persist cerebellum records"
    );

    // 4. Register all 4 cloud decision protocols + test `reuse_secret_from_id` + `patch(protocol, clear_default_for_mode)`.
    let mut or_extra = Map::new();
    or_extra.insert("provider".to_owned(), json!({ "sort": "latency" }));
    // Reserved key `model` in extra must NEVER clobber the explicit spec.model!
    or_extra.insert("model".to_owned(), json!("evil/override"));
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "c_openrouter".to_owned(),
            display_name: Some("OpenRouter Liquid".to_owned()),
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(format!("{}/api/alpha/decisions", mock_cereb.base_url)),
            model: Some("liquid/d1.3-ultra".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: true,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("sk-or-saved".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: or_extra,
            set_default_for_mode: Some(ActionMode::DiscreteChoice),
        })
        .await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "c_typesafe".to_owned(),
            display_name: Some("TypeSafe SystemOne".to_owned()),
            protocol: CerebellumProtocol::TypeSafeSystemOne,
            endpoint: Some(format!("{}/v1/systemone", mock_cereb.base_url)),
            model: None, // defaults to jev-latest
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: true,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("ts-key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "c_gemini".to_owned(),
            display_name: Some("Gemini Decisions".to_owned()),
            protocol: CerebellumProtocol::GeminiDecisions,
            endpoint: Some(format!("{}/v1beta/decisions", mock_cereb.base_url)),
            model: None, // defaults to gemini-decision-1
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: true,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("gem-vault-secret".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    // Draft probe reusing Gemini vault secret without transmitting plaintext api_key!
    cereb_cfg.step_headers.lock().await.clear();
    let draft_gem = harness
        .admin
        .embodied_cerebellum_test_draft(&CerebellumDraftSpec {
            protocol: CerebellumProtocol::GeminiDecisions,
            endpoint: Some(format!("{}/v1beta/decisions", mock_cereb.base_url)),
            model: None,
            supported_action_modes: Vec::new(),
            supports_vision: true,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            api_key: None,
            reuse_secret_from_id: Some("c_gemini".to_owned()),
            auth_header_name: None,
            extra: Map::new(),
        })
        .await?;
    assert!(
        draft_gem.ok,
        "draft Gemini reuse_secret probe failed: {draft_gem:?}"
    );
    assert_eq!(
        draft_gem.resolved_model.as_deref(),
        Some("gemini-decision-1")
    );
    assert_eq!(
        cereb_cfg
            .step_headers
            .lock()
            .await
            .last()
            .and_then(|h| h.get("x-goog-api-key"))
            .map(String::as_str),
        Some("gem-vault-secret")
    );

    // Register OpenAI Decisions via `patch` switching a placeholder from `decision_evaluate` -> `open_ai_decisions`
    // AND verify `clear_default_for_mode` clears `c_openrouter` as global default.
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "c_openai".to_owned(),
            display_name: Some("OpenAI Decisions".to_owned()),
            protocol: CerebellumProtocol::DecisionEvaluate,
            endpoint: Some(format!("{}/api/evaluate", mock_cereb.base_url)),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: true,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("oai-dec-key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;
    let patched_oai = harness
        .admin
        .embodied_cerebellum_patch(&CerebellumPatchRequest {
            id: "c_openai".to_owned(),
            protocol: Some(CerebellumProtocol::OpenAiDecisions),
            endpoint: Some(format!("{}/v1/decisions", mock_cereb.base_url)),
            ..Default::default()
        })
        .await?;
    assert_eq!(
        patched_oai.spec.protocol,
        CerebellumProtocol::OpenAiDecisions
    );

    let cleared_default = harness
        .admin
        .embodied_cerebellum_patch(&CerebellumPatchRequest {
            id: "c_openrouter".to_owned(),
            clear_default_for_mode: Some(ActionMode::DiscreteChoice),
            ..Default::default()
        })
        .await?;
    assert_eq!(cleared_default.spec.id, "c_openrouter");
    let listed = harness
        .admin
        .embodied_cerebellum_list(&om_ext_embodied::CerebellumListRequest::default())
        .await?;
    assert!(
        !listed
            .mode_defaults
            .contains_key(&ActionMode::DiscreteChoice)
    );

    // 5. Connect Body, attach Bot, verify zero-cognitive-load Bot receipts & rejected legacy args.
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "proto_body".to_owned(),
            display_name: Some("Protocol Test Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("c_openrouter".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("proto_body")
        .await?;
    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "proto_body",
            false,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        ),
    )
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("proto_body")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_list = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_LIST_BODIES,
    );
    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );

    harness.oracle.push_turn(vec![
        CapabilityCall::new("s17_list", cap_list, json!({})),
        CapabilityCall::new("s17_attach", cap_attach, json!({ "body_id": "proto_body" })),
        CapabilityCall::new("s17_dir", cap_dir, json!({ "intent": "Explore visually" })),
    ]);

    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("proto-bot", "Verify multimodal decision protocols")
                .with_parts(vec![Part::text("List, attach, and start exploring.")]),
        )
        .await?;
    let bot_events = harness.wait_bot_call_idle(&bot.id, "s17_dir").await?;

    let mut saw_list_ok = false;
    let mut saw_attach_ok = false;
    for ev in &bot_events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
            ..
        } = &ev.kind
        {
            let text: String = parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            match call_id.as_str() {
                "s17_list" => {
                    assert!(!is_error, "list_bodies failed: {text}");
                    assert!(
                        text.contains("\"autonomous_control\":true")
                            || text.contains("\"autonomous_control\": true")
                    );
                    assert!(!text.contains("active_cerebellum_id"));
                    assert!(!text.contains("c_openrouter"));
                    saw_list_ok = true;
                }
                "s17_attach" => {
                    assert!(!is_error, "attach failed: {text}");
                    assert!(
                        text.contains("\"autonomous_control\":true")
                            || text.contains("\"autonomous_control\": true")
                    );
                    assert!(!text.contains("active_cerebellum_id"));
                    assert!(!text.contains("c_openrouter"));
                    saw_attach_ok = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_list_ok && saw_attach_ok,
        "expected clean list_bodies & attach receipts"
    );

    // 6. Drive live multimodal ticks across OpenRouter -> TypeSafe -> Gemini (wrapped & flat) -> OpenAI!
    // 6a. OpenRouter Decisions multimodal tick.
    cereb_cfg.step_requests.lock().await.clear();
    cereb_cfg.step_headers.lock().await.clear();
    send_visual_tick(&body, 1, "frm_or").await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body.executes.lock().await.is_empty()
        })
        .await
    );
    {
        let reqs = cereb_cfg.step_requests.lock().await;
        let last = reqs.last().ok_or("missing OpenRouter request")?;
        assert_eq!(last["model"], "liquid/d1.3-ultra");
        assert_eq!(last["provider"], json!({ "sort": "latency" }));
        assert!(
            last["state"].is_array(),
            "multimodal OpenRouter state must be array: {last}"
        );
        assert!(
            last["state"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|p| p["type"] == "image_url")),
            "OpenRouter state must include image_url part"
        );
        assert!(
            last.pointer("/questions/action/options").is_none(),
            "OpenRouter question must not send redundant options alongside criteria"
        );
    }

    // 6b. Live hot-rebind -> TypeSafe SystemOne multimodal tick.
    harness
        .admin
        .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
            body_id: "proto_body".to_owned(),
            cerebellum_id: Some("c_typesafe".to_owned()),
        })
        .await?;
    cereb_cfg.step_requests.lock().await.clear();
    cereb_cfg.step_headers.lock().await.clear();
    send_visual_tick(&body, 2, "frm_ts").await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.len() >= 2
        })
        .await
    );
    {
        let reqs = cereb_cfg.step_requests.lock().await;
        let last = reqs.last().ok_or("missing TypeSafe request")?;
        assert_eq!(last["model"], "jev-latest");
        assert!(last["images"].is_array());
        let hdrs = cereb_cfg.step_headers.lock().await;
        assert_eq!(
            hdrs.last()
                .and_then(|h| h.get("typesafe-danger-zone-images"))
                .map(String::as_str),
            Some("true")
        );
    }

    // 6c. Live hot-rebind -> Gemini Decisions (wrapped `answers` AND flat top-level response).
    harness
        .admin
        .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
            body_id: "proto_body".to_owned(),
            cerebellum_id: Some("c_gemini".to_owned()),
        })
        .await?;
    for (seq, fid, flat) in [
        (3_u64, "frm_gem_wrapped", false),
        (4_u64, "frm_gem_flat", true),
    ] {
        cereb_cfg
            .gemini_flat_response
            .store(flat, Ordering::Relaxed);
        cereb_cfg.step_requests.lock().await.clear();
        cereb_cfg.step_headers.lock().await.clear();
        let before = body.executes.lock().await.len();
        send_visual_tick(&body, seq, fid).await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                body.executes.lock().await.len() > before
            })
            .await,
            "Gemini tick (flat={flat}) must execute cleanly"
        );
        let reqs = cereb_cfg.step_requests.lock().await;
        let last = reqs.last().ok_or("missing Gemini request")?;
        assert_eq!(last["model"], "gemini-decision-1");
        assert!(
            last["input"].as_array().is_some_and(|arr| arr
                .iter()
                .any(|p| p["type"] == "image" && p["mime_type"] == "image/jpeg")),
            "Gemini input must contain typed raw-base64 image part: {last}"
        );
        let hdrs = cereb_cfg.step_headers.lock().await;
        assert_eq!(
            hdrs.last()
                .and_then(|h| h.get("x-goog-api-key"))
                .map(String::as_str),
            Some("gem-vault-secret")
        );
    }

    // 6d. Live hot-rebind -> OpenAI Decisions multimodal tick.
    harness
        .admin
        .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
            body_id: "proto_body".to_owned(),
            cerebellum_id: Some("c_openai".to_owned()),
        })
        .await?;
    cereb_cfg.step_requests.lock().await.clear();
    cereb_cfg.step_headers.lock().await.clear();
    let before_oai = body.executes.lock().await.len();
    send_visual_tick(&body, 5, "frm_oai").await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.len() > before_oai
        })
        .await
    );
    {
        let reqs = cereb_cfg.step_requests.lock().await;
        let last = reqs.last().ok_or("missing OpenAI Decisions request")?;
        assert_eq!(last["model"], "gpt-6-luna");
        assert!(last["questions"].is_array());
        assert!(
            last["input"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|msg| msg["content"].as_array())
                .is_some_and(|c| c.iter().any(|p| p["type"] == "input_image")),
            "OpenAI Decisions multimodal input must contain input_image part: {last}"
        );
        let hdrs = cereb_cfg.step_headers.lock().await;
        assert_eq!(
            hdrs.last()
                .and_then(|h| h.get("authorization"))
                .map(String::as_str),
            Some("Bearer oai-dec-key")
        );
    }

    body.disconnect().await;
    mock_cereb.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
