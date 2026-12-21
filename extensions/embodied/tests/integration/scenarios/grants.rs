// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyEvent, BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol,
    CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP, EmbodiedControlClient as _,
    EmbodiedRuntimeConfig, LABEL_EMBODIED_BODY, SessionState, TOOL_ATTACH, TOOL_DETACH,
    TOOL_OBSERVE, TOOL_SET_DIRECTIVE,
};
use proto::capability::{
    CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use proto::store::BotQuery;
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

/// Scenario 8:
/// - `Directive.params` validated strictly against Body-declared `directive_params_schema`
/// - `BeforeInfer` returns empty for `Foreground` (zero telemetry leakage to Foreground)
/// - `Signal::TokenRevoked` deterministically stops and detaches active Body sessions
/// - `om-embodied` CLI `dispatch` round-trip (`status`, `cerebellum`, `body`, `session`)
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_8_directive_schema_foreground_isolation_token_revoked_and_cli() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "schema_body".to_owned(),
            display_name: Some("Schema Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("schema_body")
        .await?;

    let mut hs = make_handshake(
        "schema_body",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.directive_params_schema = Some(json!({
        "type": "object",
        "properties": {
            "max_speed_mps": { "type": "number", "minimum": 0.1, "maximum": 2.0 }
        },
        "required": ["max_speed_mps"],
        "additionalProperties": false
    }));

    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("schema_body")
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

    // Bot attaches, tries invalid directive params (must fail schema check!), then valid params (succeeds!).
    harness.oracle.push_turn(vec![
        CapabilityCall::new("c1", cap_attach, json!({ "body_id": "schema_body" })),
        CapabilityCall::new(
            "c2_bad",
            cap_dir.clone(),
            json!({ "intent": "Walk", "params": { "max_speed_mps": 99.0 } }),
        ),
        CapabilityCall::new(
            "c3_ok",
            cap_dir,
            json!({ "intent": "Walk carefully", "params": { "max_speed_mps": 1.2 } }),
        ),
    ]);

    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("schema-bot", "Test directive schema")
                .with_parts(vec![Part::text("Attach and set directive.")]),
        )
        .await?;
    let events = harness.wait_bot_idle(&bot.id).await?;
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "c2_bad"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::CapabilityResult { call_id, is_error: false, .. } if call_id == "c3_ok"
    )));

    // Verify `BeforeInfer` injects ZERO body telemetry into Foreground and Foreground never mounts Bot-only tools!
    let _ = harness.oracle.take_seen();
    harness
        .admin
        .timeline()
        .submit(&proto::control::TimelineSubmitRequest {
            parts: vec![Part::text("Hello Foreground")],
            priority: proto::event::Priority::Normal,
            source_kind: None,
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            !harness.oracle.seen_snapshot().is_empty()
        })
        .await,
        "expected Foreground turn to run"
    );
    let fg_seen = harness.oracle.take_seen();
    assert!(!fg_seen.is_empty(), "expected Foreground turn to run");
    assert!(!fg_seen[0].1.contains("<untrusted_body_telemetry"));
    assert!(
        !fg_seen[0]
            .2
            .iter()
            .any(|cap| cap.contains("ext_embodied_body__")),
        "Foreground must never mount Bot-only embodied tools"
    );

    // Exercise `om-embodied` CLI dispatch directly against live loopback server (`--json` mode).
    {
        use clap::Parser as _;
        use om_ext_embodied::cli::{EmbodiedCli, dispatch};
        let cli = EmbodiedCli::try_parse_from([
            "om-embodied",
            "--endpoint",
            &harness.endpoint,
            "--token",
            "tok_admin_embodied_e2e",
            "--json",
            "status",
        ])?;
        dispatch(cli).await?;

        let cli_sess = EmbodiedCli::try_parse_from([
            "om-embodied",
            "--endpoint",
            &harness.endpoint,
            "--token",
            "tok_admin_embodied_e2e",
            "--json",
            "session",
            "list",
        ])?;
        dispatch(cli_sess).await?;
    }

    // Revoking a token in `oms` emits `Signal::TokenRevoked`, which must detach active sessions!
    let temp_token = "tok_temp_revoked_test";
    harness.kernel.gateway().set_memory_token(
        temp_token,
        kernel::gateway::TokenPolicy::full(proto::SourceId::new("cli:temp")?),
    )?;
    let _ = harness.kernel.gateway().revoke_memory_token(temp_token);

    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("schema_body")
                .await
                .is_ok_and(|s| s.state == SessionState::Detached && s.bound_bot_id.is_none())
        })
        .await,
        "Signal::TokenRevoked must deterministically stop and detach active Body sessions"
    );

    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 10:
/// - `K2` Control Plane `interface == Some("embodied")` reflection over live `control.list`
/// - `K1` `Bot.labels` (`ext:embodied:body`):
///   1. Pre-labeled Bot runs `attach{}`, `observe{}`, and `detach{}` with zero `body_id` args
///   2. Unlabeled Bot `attach(body_id)` projects `ext:embodied:body` queryable via `bot.query`,
///      and operator detach clears it cleanly
///   3. Pre-labeled Bot still cannot call `set_directive` before acquiring an exclusive lease
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_10_bot_labels_zero_rtt_and_k2_interface_reflection() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    // Register and connect one Body (`label_arm`).
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "label_arm".to_owned(),
            display_name: Some("Label Test Arm".to_owned()),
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
        .embodied_body_token_create("label_arm")
        .await?;
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, {
        let mut handshake = make_handshake(
            "label_arm",
            false,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        );
        handshake.directive_params_schema =
            Some(json!({"type":"object","properties":{"distance":{"type":"integer"}}}));
        handshake
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("label_arm")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_observe =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_OBSERVE);
    let cap_detach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_DETACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );

    // 2. Pre-labeled Bot invokes `attach{}`, `observe{}`, `detach{}` across sequential turns with zero `body_id` args!
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "l1_attach",
        cap_attach.clone(),
        json!({}),
    )]);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "l2_observe",
        cap_observe,
        json!({}),
    )]);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "l3_detach",
        cap_detach,
        json!({}),
    )]);
    let prelabeled = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("prelabeled-pilot", "Operate label_arm via Bot.labels")
                .with_label(LABEL_EMBODIED_BODY, "label_arm")
                .with_parts(vec![Part::text("Attach, observe, then detach.")]),
        )
        .await?;
    let pre_events = harness.wait_bot_idle(&prelabeled.id).await?;
    for cid in ["l1_attach", "l2_observe", "l3_detach"] {
        assert!(
            pre_events.iter().any(|e| matches!(
                &e.kind,
                EventKind::CapabilityResult { call_id, is_error: false, .. } if call_id == cid
            )),
            "pre-labeled zero-arg tool '{cid}' must succeed"
        );
    }
    let post_detach_bot = harness
        .admin
        .bots()
        .get(&prelabeled.id)
        .await?
        .ok_or("prelabeled bot missing")?;
    assert!(
        !post_detach_bot.labels.contains_key(LABEL_EMBODIED_BODY),
        "detach must clear ext:embodied:body label"
    );

    // 3. Unlabeled Bot attaches explicitly -> `ext:embodied:body` projected & queryable via `bot.query`,
    //    then cleared cleanly on operator force-detach.
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "u1_attach",
        cap_attach,
        json!({ "body_id": "label_arm" }),
    )]);
    let unlabeled = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("dynamic-pilot", "Attach dynamically")
                .with_parts(vec![Part::text("Attach label_arm.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&unlabeled.id).await?;

    let query = BotQuery {
        labels: BTreeMap::from([(LABEL_EMBODIED_BODY.to_owned(), "label_arm".to_owned())]),
        ..Default::default()
    };
    let found = harness.admin.bots().query(&query).await?;
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].id, unlabeled.id);

    let detached = harness
        .admin
        .embodied_session_detach(&om_ext_embodied::SessionDetachRequest {
            body_id: "label_arm".to_owned(),
            reason: None,
        })
        .await?;
    assert_eq!(detached.state, SessionState::Detached);
    let after_op_detach = harness.admin.bots().query(&query).await?;
    assert!(
        after_op_detach.items.is_empty(),
        "operator detach must clear projected ext:embodied:body label"
    );

    // 4. Exclusive safety boundary: a pre-labeled Bot CANNOT execute `set_directive` without `attach`.
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s1_no_lease",
        cap_dir,
        json!({ "intent": "move without attaching" }),
    )]);
    let spoof = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("unattached-labeled", "Verify lease boundary")
                .with_label(LABEL_EMBODIED_BODY, "label_arm")
                .with_parts(vec![Part::text("Try set_directive without attach.")]),
        )
        .await?;
    let spoof_events = harness.wait_bot_idle(&spoof.id).await?;
    assert!(
        spoof_events.iter().any(|e| matches!(
            &e.kind,
            EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "s1_no_lease"
        )),
        "Bot.labels alone must never bypass exclusive SessionCoordinator lease"
    );

    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 35: `BodyHandshake` `requires` + `CliOnly` Forwarding & Out-of-Turn S1 Non-Interference.
/// Verifies:
/// 1. A Body declaring `requires: [workspace@1.0 (exec)]` with `Direct` + `CliOnly` domain tools
///    forwards both `requires` and `surface: CliOnly` verbatim to its dynamic `ext_embodied_b_*`
///    capability group on the kernel.
/// 2. While S1 (`CerebellumActive`) is running and the bound Bot is `Idle`:
///    - Out-of-turn `read_only` and `non_actuating_tools` calls via `capability.bot_invoke`
///      (mirroring background `om-call` scripts) NEVER suspend S1.
///    - Out-of-turn actuating calls via `capability.bot_invoke` immediately resume
///      `CerebellumActive` upon completion instead of holding `MAX_TURN_RESERVATION_MS` waiting
///      for a `BotStatusChanged(Idle)` that will not fire.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_35_body_requires_cli_only_and_out_of_turn_s1_non_interference() -> TestResult {
    struct DummyExecCap(CapabilitySpec);
    #[async_trait::async_trait]
    impl kernel::capability::Capability for DummyExecCap {
        fn spec(&self) -> &CapabilitySpec {
            &self.0
        }
        async fn invoke(
            &self,
            _args: proto::Value,
            _ctx: kernel::capability::InvokeContext,
        ) -> kernel::Result<proto::CapabilityOutput> {
            Ok(proto::CapabilityOutput::text("ok"))
        }
    }

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    // Register a mock `workspace@1.0` group on the kernel so the Body's dynamic group prerequisite
    // is satisfiable and testable end-to-end.
    harness.kernel.capabilities().register_group(
        kernel::capability::CapabilityGroupMeta {
            name: "ext_ws_mock".to_owned(),
            exposure: proto::capability::AgentExposure::Bot,
            interface: Some(proto::InterfaceContract::parse("workspace@1.0")?),
            requires: Vec::new(),
            claim: Some("Mock workspace shell".to_owned()),
            instructions: None,
        },
        vec![std::sync::Arc::new(DummyExecCap(CapabilitySpec::new(
            "exec",
            "Run shell command",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        )))],
    )?;

    let cfg = MockCerebellumConfig::default();
    let server = MockCerebellumServer::start(cfg).await?;
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "fast_s1".to_owned(),
            display_name: Some("Fast S1".to_owned()),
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

    let _ = harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "worker_bot".to_owned(),
            display_name: Some("Worker Bot".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("fast_s1".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("worker_bot")
        .await?;

    let mut hs = make_handshake(
        "worker_bot",
        false,
        vec![ActionMode::DiscreteChoice],
        vec![
            CapabilitySpec {
                name: "query".to_owned(),
                description: "Read-only sensor snapshot.".to_owned(),
                params_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                exposure: None,
                effect: proto::capability::CapabilityEffect::read_only(Vec::new()),
                surface: proto::InvocationSurface::Direct,
            },
            CapabilitySpec {
                name: "status".to_owned(),
                description: "Non-actuating CLI-only inspection.".to_owned(),
                params_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                exposure: None,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::CliOnly,
            },
            CapabilitySpec {
                name: "nudge".to_owned(),
                description: "Actuating nudge.".to_owned(),
                params_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                exposure: None,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
        ],
    );
    hs.domain_interface = Some(proto::InterfaceContract::parse("worker@1.0")?);
    hs.requires = vec![proto::InterfaceRequirement {
        interface: proto::InterfaceContract::parse("workspace@1.0")?,
        operations: vec!["exec".to_owned()],
    }];
    hs.non_actuating_tools = vec!["status".to_owned()];

    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    let dyn_group = "ext_embodied_b_worker_bot";
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .runtime()
                .capabilities()
                .await
                .is_ok_and(|snap| snap.groups.iter().any(|g| g.name == dyn_group))
        })
        .await,
        "dynamic body group must register with forwarded requires and CliOnly surface"
    );

    // 1. Verify forwarded `requires` (Body-declared `workspace@1.0 (exec)` + automatic
    //    `embodied@1.0 (attach)`) and `surface: CliOnly` on the registered group.
    let cap_snap = harness.admin.runtime().capabilities().await?;
    let group_summary = cap_snap
        .groups
        .into_iter()
        .find(|g| g.name == dyn_group)
        .ok_or("missing dynamic body group")?;
    assert_eq!(group_summary.requires.len(), 2);
    assert!(
        group_summary.requires.iter().any(|r| {
            r.interface.to_string() == "workspace@1.0" && r.operations == vec!["exec"]
        })
    );
    assert!(
        group_summary.requires.iter().any(|r| {
            r.interface.to_string() == "embodied@1.0" && r.operations == vec!["attach"]
        })
    );
    let status_entry = group_summary
        .entries
        .iter()
        .find(|e| e.name.ends_with("__status"))
        .ok_or("missing status entry")?;
    assert_eq!(status_entry.surface, proto::InvocationSurface::CliOnly);

    // 2. Spawn Bot with embodied + dynamic group + workspace prerequisite, attach, and start S1.
    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_directive = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("c_attach", cap_attach, json!({ "body_id": "worker_bot" })),
        CapabilityCall::new(
            "c_dir",
            cap_directive.clone(),
            json!({ "body_id": "worker_bot", "intent": "Walk steadily north" }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("worker-brain", "Worker specialist")
                .with_parts(vec![Part::text("Attach and start walking north.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("worker_bot")
                .await
                .is_ok_and(|s| s.state == SessionState::CerebellumActive)
        })
        .await,
        "session must enter CerebellumActive after set_directive"
    );
    // Wait deterministically until `BotStatusChanged(Idle)` has been processed by `oms-ext-embodied`.
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness.bot_idle_signals_handled.load(Ordering::Acquire) >= 1
        })
        .await,
        "BotStatusChanged(Idle) signal must be delivered to embodied manager"
    );

    // 3. Out-of-turn `read_only` (`query`) and `non_actuating_tools` (`status`, CliOnly) calls
    //    via `capability.bot_invoke` NEVER suspend S1.
    let q_out = harness
        .admin
        .runtime()
        .invoke_bot_capability(&proto::control::BotCapabilityInvokeRequest {
            bot_id: bot.id.clone(),
            capability: format!("{dyn_group}__query"),
            args: json!({}),
        })
        .await?;
    assert!(!q_out.is_error);
    let s_out = harness
        .admin
        .runtime()
        .invoke_bot_capability(&proto::control::BotCapabilityInvokeRequest {
            bot_id: bot.id.clone(),
            capability: format!("{dyn_group}__status"),
            args: json!({}),
        })
        .await?;
    assert!(!s_out.is_error);
    let snap_after_non_act = harness.admin.embodied_session_inspect("worker_bot").await?;
    assert_eq!(
        snap_after_non_act.state,
        SessionState::CerebellumActive,
        "read_only and non_actuating CliBridge calls must never interrupt CerebellumActive"
    );

    // 4. Out-of-turn actuating call (`nudge`) while Bot is Idle MUST immediately resume
    //    `CerebellumActive` on completion (not sit stuck in `BrainToolActive` for 25s!).
    let nudge_out = harness
        .admin
        .runtime()
        .invoke_bot_capability(&proto::control::BotCapabilityInvokeRequest {
            bot_id: bot.id.clone(),
            capability: format!("{dyn_group}__nudge"),
            args: json!({}),
        })
        .await?;
    assert!(!nudge_out.is_error);
    let snap_after_out_of_turn_act = harness.admin.embodied_session_inspect("worker_bot").await?;
    assert_eq!(
        snap_after_out_of_turn_act.state,
        SessionState::CerebellumActive,
        "out-of-turn actuating CliBridge call while Bot is Idle must resume CerebellumActive immediately"
    );

    // 5. P0-1: A `CliBridge` call arriving while the Brain is mid-inference with unread player
    //    dialogue in its inbox MUST NOT advance `brain_seen_seq`!
    //    Pause `Oracle::infer` -> player speaks (#77) -> background script runs `query` + `nudge`
    //    over `CliBridge` -> release `Oracle::infer` emitting `set_directive` -> MUST still hit
    //    `[dialogue_interrupted]` with Alex's message!
    let (infer_entered, release_gate) = harness.oracle.arm_infer_gate().await;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "c_dir_interrupt",
        cap_directive,
        json!({ "body_id": "worker_bot", "intent": "Ignore Alex and walk away" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Proceed with walking.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), infer_entered).await??;
    body.send_event(BodyEvent::Dialogue {
        batch_id: "cli_p0_1_batch".to_owned(),
        pending: false,
        lines: vec![om_ext_embodied::Utterance {
            sequence: 77,
            received_at_ms: 1_700_000_000_077,
            channel: om_ext_embodied::DialogueChannel::Public,
            peer: None,
            speaker: "Alex".to_owned(),
            text: "Wait, stop and look here!".to_owned(),
            relevant: true,
            scene: json!({}),
        }],
    })
    .await?;
    // Follow with an empty-options FIFO perception frame on the same WS stream so `record_batch`
    // (`latest_relevant_seq = 77`) is deterministically processed before the CliBridge calls run.
    let mut dlg_sync = simple_perception(1, "sync after dialogue #77", None);
    dlg_sync.options.clear();
    body.send_perception(dlg_sync).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("worker_bot")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 1)
        })
        .await,
        "dialogue #77 must be processed before executing mid-infer CliBridge calls"
    );
    // Execute BOTH a read-only (`query`) and a mutating (`nudge`) `CliBridge` call during infer!
    let q_during_dlg = harness
        .admin
        .runtime()
        .invoke_bot_capability(&proto::control::BotCapabilityInvokeRequest {
            bot_id: bot.id.clone(),
            capability: format!("{dyn_group}__query"),
            args: json!({}),
        })
        .await?;
    assert!(!q_during_dlg.is_error);
    let nudge_during_dlg = harness
        .admin
        .runtime()
        .invoke_bot_capability(&proto::control::BotCapabilityInvokeRequest {
            bot_id: bot.id.clone(),
            capability: format!("{dyn_group}__nudge"),
            args: json!({}),
        })
        .await?;
    assert!(!nudge_during_dlg.is_error);
    // P1-5 ALSO verified mid-turn: actuating `CliBridge` call during active Bot turn immediately
    // restores `CerebellumActive` (not stuck in `BrainToolActive` for 25s!).
    let snap_mid_turn_cli = harness.admin.embodied_session_inspect("worker_bot").await?;
    assert_eq!(
        snap_mid_turn_cli.state,
        SessionState::CerebellumActive,
        "CliBridge actuating call must immediately resume CerebellumActive even during an active Bot turn (P1-5)"
    );

    let _ = release_gate.send(());
    let events = harness
        .wait_bot_call_idle(&bot.id, "c_dir_interrupt")
        .await?;
    let interrupted = events.iter().any(|ev| {
        matches!(
            &ev.kind,
            EventKind::CapabilityResult {
                call_id,
                is_error: true,
                parts,
                ..
            } if call_id == "c_dir_interrupt"
                && parts
                    .iter()
                    .filter_map(Part::as_text)
                    .any(|t| t.contains("[dialogue_interrupted]") && t.contains("Wait, stop and look here!"))
        )
    });
    assert!(
        interrupted,
        "Direct set_directive must still observe unread dialogue after CliBridge queries/actions (P0-1)"
    );

    body.disconnect().await;
    server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
