// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared action barriers and the simulated Body used by control and lease tests.

use super::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};
use kernel::{bot::BotSender, capability::Caller};
use om_ext_embodied::{
    ActionMode, ActiveExecution, BodyControlMode, BodyEvent, BodyPerceptionFrame,
    BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol, CerebellumUpsertRequest,
    DEFAULT_EMBODIED_GROUP, DiscreteOption, EmbodiedControlClient as _, EmbodiedRuntimeConfig,
    SessionState, TOOL_ATTACH, TOOL_SET_DIRECTIVE, TOOL_STOP,
};
use proto::{
    capability::{CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name},
    control::BotSpawnRequest,
    event::Part,
};
use serde_json::{Map, json};
use std::time::Duration;
use tempfile::tempdir;
use tokio::sync::oneshot;

pub(crate) struct Coordination {
    _tmp: tempfile::TempDir,
    server: MockCerebellumServer,
    pub(crate) controller: MockCerebellumConfig,
    pub(crate) harness: EmbodiedHarness,
    pub(crate) body: MockWsBody,
    pub(crate) bot_id: proto::BotId,
    pub(crate) assign: String,
    pub(crate) act: String,
    pub(crate) stop: String,
    pub(crate) speak: String,
    pub(crate) inspect: String,
    pub(crate) attach: String,
    pub(crate) revision: u64,
}

pub(crate) fn standard_options() -> Vec<DiscreteOption> {
    vec![
        DiscreteOption {
            id: "opt_a".to_owned(),
            label: "Option A".to_owned(),
            tags: Vec::new(),
            target_ref: None,
            interruptible: true,
            preempt_hysteresis: false,
            estimated_duration_ms: Some(500),
        },
        DiscreteOption {
            id: "opt_b".to_owned(),
            label: "Option B".to_owned(),
            tags: Vec::new(),
            target_ref: None,
            interruptible: true,
            preempt_hysteresis: false,
            estimated_duration_ms: Some(500),
        },
        DiscreteOption {
            id: "opt_escape".to_owned(),
            label: "Emergency Escape".to_owned(),
            tags: Vec::new(),
            target_ref: None,
            interruptible: true,
            preempt_hysteresis: true,
            estimated_duration_ms: Some(200),
        },
    ]
}

pub(crate) fn simple_perception(
    seq: u64,
    summary: &str,
    active: Option<ActiveExecution>,
) -> BodyPerceptionFrame {
    BodyPerceptionFrame {
        projection: None,
        control_revision: 0,
        sequence: seq,
        timestamp_ms: 1_796_738_000_000 + i64::try_from(seq).unwrap_or(0) * 50,
        summary_text: summary.to_owned(),
        state: json!({ "seq": seq }),
        tensors: Vec::new(),
        frames: Vec::new(),
        cues: Vec::new(),
        active_execution: active,
        options: standard_options(),
    }
}

pub(crate) fn intervention_frame(
    seq: u64,
    rev: u64,
) -> Result<BodyPerceptionFrame, serde_json::Error> {
    let mut frame = simple_perception(seq, "reachable intervention", None);
    frame.timestamp_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or_default();
    frame.projection = Some(serde_json::from_value(json!({
        "directive_revision": rev,
        "request_directive_resume": true
    }))?);
    frame.options.truncate(1);
    Ok(frame)
}

impl Coordination {
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn start(with_expiry: bool) -> TestResult<Self> {
        let tmp = tempdir()?;
        let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

        let controller = MockCerebellumConfig::default();
        let server = MockCerebellumServer::start(controller.clone()).await?;
        harness
            .admin
            .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
                id: "openrouter_s21".to_owned(),
                display_name: None,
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
                body_id: "coord_bot".to_owned(),
                display_name: Some("Coordination Test Body".to_owned()),
                transport: BodyTransportSpec::ReverseWs,
                default_cerebellum_id: Some("openrouter_s21".to_owned()),
                cerebellum_disabled: false,
                force_require_safety_unlock: false,
                hysteresis_override: None,
                max_rate_hz_override: Some(20),
                ..Default::default()
            })
            .await?;
        let tok = harness
            .admin
            .embodied_body_token_create("coord_bot")
            .await?;

        let inspect_tool = CapabilitySpec {
            name: "inspect_state".to_owned(),
            description: "Pure read-only world sensor snapshot".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            exposure: None,
            effect: proto::capability::CapabilityEffect::ReadOnly { reads: Vec::new() },
            surface: proto::InvocationSurface::Direct,
        };
        let speak_tool = CapabilitySpec {
            name: "speak_note".to_owned(),
            description: "Non-actuating social / memory tool".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "additionalProperties": false
            }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            exposure: None,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        };
        let act_tool = CapabilitySpec {
            name: "act_phys".to_owned(),
            description: "Physical motor tool".to_owned(),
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

        let mut hs = make_handshake(
            "coord_bot",
            false,
            vec![ActionMode::DiscreteChoice],
            vec![inspect_tool, speak_tool, act_tool],
        );
        hs.supports_projection_context = true;
        hs.decision_axes = Vec::new();
        hs.escalation_codes = Vec::new();
        hs.non_actuating_tools = vec!["speak_note".to_owned()];

        if with_expiry {
            hs.default_activity = Some("Free exploration.".to_owned());
        }
        let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
        assert!(
            wait_until(Duration::from_secs(10), || async {
                harness
                    .admin
                    .embodied_body_get("coord_bot")
                    .await
                    .is_ok_and(|b| b.online && b.dynamic_group_name.is_some())
            })
            .await
        );
        let raw_group = harness
            .admin
            .embodied_body_get("coord_bot")
            .await?
            .dynamic_group_name
            .ok_or("missing dynamic group")?;

        let cap_attach =
            encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
        let cap_dir = encode_remote_capability_name(
            &harness.ext_source,
            DEFAULT_EMBODIED_GROUP,
            TOOL_SET_DIRECTIVE,
        );
        let cap_stop =
            encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_STOP);
        let cap_inspect =
            encode_remote_capability_name(&harness.ext_source, &raw_group, "inspect_state");
        let cap_speak =
            encode_remote_capability_name(&harness.ext_source, &raw_group, "speak_note");
        let cap_act = encode_remote_capability_name(&harness.ext_source, &raw_group, "act_phys");

        // 1. Attach must emit `BodyControlMode::Release` when unlocked.
        //    When `with_expiry` is true, `default_activity` is declared on the handshake so
        //    the caller can install a bounded `ttl_secs` directive right before blocking its
        //    physical tool without racing a short TTL across harness setup.
        harness.oracle.push_turn(vec![
            CapabilityCall::new(
                "s21_attach",
                cap_attach.clone(),
                json!({ "body_id": "coord_bot" }),
            ),
            CapabilityCall::new(
                "s21_dir",
                cap_dir.clone(),
                json!({"intent":"Patrol smoothly."}),
            ),
        ]);
        let bot = harness
            .kernel
            .bots()
            .spawn(
                &BotSender::Agent(Caller::Foreground),
                BotSpawnRequest::new("coord-bot", "Coordinate embodied body")
                    .with_parts(vec![Part::text("Attach and patrol.")]),
            )
            .await?;
        let _ = harness.wait_bot_idle(&bot.id).await?;
        assert!(
            wait_until(Duration::from_secs(10), || async {
                body.controls
                    .lock()
                    .await
                    .iter()
                    .any(|c| c.mode == BodyControlMode::Release)
            })
            .await,
            "attach on unlocked body must send BodyControlMode::Release"
        );

        let revision = harness
            .admin
            .embodied_session_inspect("coord_bot")
            .await?
            .directive_revision;
        Ok(Self {
            _tmp: tmp,
            server,
            controller,
            harness,
            body,
            bot_id: bot.id,
            assign: cap_dir,
            act: cap_act,
            stop: cap_stop,
            speak: cap_speak,
            inspect: cap_inspect,
            attach: cap_attach,
            revision,
        })
    }

    pub(crate) async fn shutdown(self) {
        self.body.disconnect().await;
        self.server.shutdown().await;
        self.harness.shutdown().await;
    }

    pub(crate) async fn block_physical_tool(&self, id: &str) -> TestResult<oneshot::Sender<()>> {
        let (entered, release) = self.body.arm_tool_gate().await;
        self.harness
            .oracle
            .push_turn(vec![CapabilityCall::new(id, self.act.clone(), json!({}))]);
        self.harness
            .kernel
            .bots()
            .talk(
                &BotSender::Agent(Caller::Foreground),
                &self.bot_id,
                vec![Part::text("Take a step.")],
                proto::event::Priority::Normal,
                None,
            )
            .await?;
        tokio::time::timeout(Duration::from_secs(5), entered).await??;
        assert_eq!(
            self.harness
                .admin
                .embodied_session_inspect("coord_bot")
                .await?
                .state,
            SessionState::BrainToolActive
        );
        Ok(release)
    }

    pub(crate) async fn block_after_tool(&self, id: &str) -> TestResult<oneshot::Sender<()>> {
        let release = self.block_physical_tool(id).await?;
        let (reading, finish) = self.harness.oracle.arm_infer_gate().await;
        let _ = release.send(());
        tokio::time::timeout(Duration::from_secs(5), reading).await??;
        Ok(finish)
    }

    pub(crate) fn saved_key(&self) -> String {
        format!("{}:work:coord_bot", self.harness.ext_source)
    }

    pub(crate) async fn install_new_assignment_before_pause_ack(
        &self,
    ) -> TestResult<oneshot::Sender<()>> {
        let body = &self.body;
        let harness = &self.harness;
        let finish = self.block_after_tool("first").await?;
        let rev = harness
            .admin
            .embodied_session_inspect("coord_bot")
            .await?
            .directive_revision;
        let (started, ack) = body.arm_control_ack_gate().await;
        body.send_event(BodyEvent::Alert {
            code: "cancel_test".into(),
            urgency: om_ext_embodied::EscalationUrgency::High,
            halt_cerebellum: true,
            cooldown_secs: None,
            summary: "End stage".into(),
            frame_id: None,
            frame: None,
        })
        .await?;
        tokio::time::timeout(Duration::from_secs(10), started).await??;
        harness.oracle.push_turn(vec![CapabilityCall::new(
            "s21_fresh",
            self.assign.clone(),
            json!({"intent":"Fresh area."}),
        )]);
        let _ = finish.send(());
        let key = self.saved_key();
        let stored = wait_until(Duration::from_secs(10), || async {
            harness
                .bundle
                .state
                .get(&key)
                .await
                .ok()
                .flatten()
                .is_some_and(|record| record["directive"]["intent"] == "Fresh area.")
        })
        .await;
        let snap = harness.admin.embodied_session_inspect("coord_bot").await?;
        assert!(stored);
        assert!(snap.directive_revision > rev);

        let _ = harness.wait_bot_idle(&self.bot_id).await?;
        Ok(ack)
    }
}
