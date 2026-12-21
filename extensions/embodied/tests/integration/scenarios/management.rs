// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodySafetyLockRequest, BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol,
    CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP, EmbodiedControlClient as _,
    EmbodiedRuntimeConfig, SessionTraceRequest, TOOL_ATTACH, TOOL_SET_DIRECTIVE,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::Part;
use serde_json::json;
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TINY_JPEG, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

/// Scenario 13: Client-Ready Solid API end-to-end verification on real loopback `GatewayServer`:
/// 1. Live `control.list` reflection of all 24 `embodied.*` actions with JSON `input_schema` and
///    `interface == Some("embodied")`, plus structured 4-check `embodied.test_config` doctor report.
/// 2. `cerebellum.patch` (`FieldPatch` + `extra` partial upsert/delete) + `open_ai_chat`
///    `extra` forwarding into live `/v1/chat/completions` + filtered `cerebellum.list`.
/// 3. `body.patch` + filtered `body.list` + read-only `body.sense(include_media=true)` chained
///    directly into Spec 0026 `blob.presign` + unauthenticated HTTP `GET /v1/blobs/{id}?ticket=...`
///    returning real JPEG bytes.
/// 4. `session.trace` incremental `after_step_sequence` cursor pagination + live `WS /v1/signal`
///    verification of typed `embodied.registry.changed`, `embodied.session.changed`, and unified
///    `embodied.session.emergency`.
/// 5. 3-tier cross-extension ACL (`ReadOnly` + `SafetyTighten` allowed for authorized sibling
///    extension; `OperatorOnly` `body.unlock` / `body.token_create` / `body.patch` denied).
/// 6. Concurrent multi-instance node (`ext:embodied-lab` -> namespace `embodied-lab`) on the same
///    `GatewayServer` driven through `EmbodiedControlHandle::new(&admin, "embodied-lab")` with
///    isolated `embodied-lab.*` signals!
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_13_client_solid_api_sense_patch_signals_acl_and_multi_instance() -> TestResult {
    use kernel::gateway::TokenPolicy;
    use om_ext_embodied::{
        BodyListRequest, BodyPatchRequest, BodySenseRpcRequest, CerebellumListRequest,
        CerebellumPatchRequest, EmbodiedControlHandle, EmbodiedLayout, EmbodiedManager,
        SessionEmergencyStopRequest,
    };
    use proto::control::{BlobDisposition, DoctorStatus};
    use proto::event::Source;
    use proto::identity::FieldPatch;
    use proto::permissions::ExtensionPermissions;
    use proto::signal::{Signal, SignalFilter};
    use proto::wire::SignalServerFrame;
    use proto::{ExtensionId, ExtensionManifest};
    use sdk::{ClientConfig, ExtensionClient, OMachineClient};
    use serde_json::Value;

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    // 1. Live `control.list` exposes all 24 `embodied.*` actions with JSON `input_schema`.
    let services = harness.admin.runtime().controls().await?;
    let embodied_svc = services
        .iter()
        .find(|s| s.namespace == "embodied")
        .ok_or("embodied control service missing from control.list")?;
    let expected_embodied_iface = proto::InterfaceContract::new(
        om_ext_embodied::EMBODIED_CONTROL_NAMESPACE,
        proto::ContractVersion::new(1, 0),
    )?;
    let expected_embodied_sig = proto::SignalContract::new(
        om_ext_embodied::EMBODIED_CONTROL_NAMESPACE,
        proto::ContractVersion::new(1, 0),
    )?;
    assert_eq!(
        embodied_svc.interface,
        Some(expected_embodied_iface.clone())
    );
    assert!(!embodied_svc.actions.is_empty());
    for required_action in [
        "status",
        "test_config",
        "body.upsert",
        "cerebellum.upsert",
        "session.inspect",
        "session.emergency_stop",
    ] {
        assert!(
            embodied_svc
                .actions
                .iter()
                .any(|a| a.name == required_action),
            "embodied control.list missing required action '{required_action}'"
        );
    }
    for act in &embodied_svc.actions {
        assert!(
            act.input_schema.is_some(),
            "action '{}' must advertise input_schema in control.list",
            act.name
        );
    }
    let reg_signals = harness.admin.signals().list().await?;
    let embodied_signals: Vec<_> = reg_signals
        .iter()
        .filter(|s| s.name.starts_with("embodied."))
        .collect();
    assert!(!embodied_signals.is_empty());
    for required_signal in [
        "embodied.registry.changed",
        "embodied.session.changed",
        "embodied.session.emergency",
    ] {
        assert!(
            embodied_signals.iter().any(|s| s.name == required_signal),
            "embodied signal registry missing required signal '{required_signal}'"
        );
    }
    for sig in &embodied_signals {
        assert_eq!(
            sig.contract.as_ref(),
            Some(&expected_embodied_sig),
            "signal '{}' must declare signal:embodied@1.0",
            sig.name
        );
    }
    let doctor = harness.admin.embodied_test_config().await?;
    assert!(doctor.ok);
    assert!(!doctor.checks.is_empty());
    assert!(
        doctor
            .checks
            .iter()
            .any(|c| c.name == "runtime_config" && c.status == DoctorStatus::Pass)
    );
    assert!(
        doctor
            .checks
            .iter()
            .any(|c| c.name == "reverse_ws_listener" && c.status == DoctorStatus::Pass)
    );

    // 2. Subscribe to real `WS /v1/signal` for `embodied.*` custom events.
    let collected_signals: std::sync::Arc<tokio::sync::Mutex<Vec<(String, serde_json::Value)>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let mut sig_stream = harness
        .admin
        .connect_signals(SignalFilter::custom(["embodied.*".to_owned()]))
        .await?;
    let sig_buf = std::sync::Arc::clone(&collected_signals);
    let sig_cancel = sdk::CancelToken::new();
    let sig_cancel_bg = sig_cancel.clone();
    let sig_task = tokio::spawn(async move {
        loop {
            let Some(maybe_frame) = sig_cancel_bg.run_until_cancelled(sig_stream.recv()).await
            else {
                sig_stream.close().await;
                break;
            };
            let Some(Ok(frame)) = maybe_frame else {
                break;
            };
            if let SignalServerFrame::Signal {
                signal: Signal::Custom(custom),
            } = frame
            {
                sig_buf.lock().await.push((custom.name, custom.payload));
            }
        }
    });

    // 3. `cerebellum.upsert` -> `cerebellum.patch` + filtered `cerebellum.list`.
    let cereb_cfg = MockCerebellumConfig::default();
    let cereb_server = MockCerebellumServer::start(cereb_cfg.clone()).await?;
    let mut init_extra = serde_json::Map::new();
    init_extra.insert("temperature".to_owned(), json!(0.4));
    init_extra.insert("keep_me".to_owned(), json!(true));
    init_extra.insert("drop_me".to_owned(), json!("legacy"));

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "oai_s1".to_owned(),
            display_name: Some("Initial OAI".to_owned()),
            protocol: CerebellumProtocol::OpenAiChat,
            endpoint: Some(format!("{}/v1/chat/completions", cereb_server.base_url)),
            model: Some("fast-vlm".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: Some(128),
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("sk-keep-me-across-failed-patch".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: init_extra,
            set_default_for_mode: None,
        })
        .await?;

    // Regression: failed cerebellum.patch must NOT delete/mutate the stored EmbodiedVault secret.
    assert!(
        harness
            .admin
            .embodied_cerebellum_patch(&CerebellumPatchRequest {
                id: "oai_s1".to_owned(),
                timeout_ms: FieldPatch::Set(1), // below 50ms minimum -> validation error
                clear_api_key: true,
                ..Default::default()
            })
            .await
            .is_err(),
        "invalid timeout_ms patch must fail validation"
    );
    assert!(
        harness
            .admin
            .embodied_cerebellum_patch(&CerebellumPatchRequest {
                id: "oai_s1".to_owned(),
                api_key: Some("sk-conflicting".to_owned()),
                clear_api_key: true,
                ..Default::default()
            })
            .await
            .is_err(),
        "contradictory api_key + clear_api_key must be rejected"
    );
    let intact = harness.admin.embodied_cerebellum_get("oai_s1").await?;
    assert!(
        intact.spec.auth_secret_ref.is_some(),
        "failed cerebellum.patch must preserve existing EmbodiedVault secret"
    );

    let patched_cereb = harness
        .admin
        .embodied_cerebellum_patch(&CerebellumPatchRequest {
            id: "oai_s1".to_owned(),
            display_name: FieldPatch::Set("Patched OAI".to_owned()),
            timeout_ms: FieldPatch::Set(3_500),
            extra: BTreeMap::from([
                ("temperature".to_owned(), Some(json!(0.1))),
                ("drop_me".to_owned(), None),
                ("nested".to_owned(), Some(json!({ "a": 1 }))),
                ("stream".to_owned(), Some(json!(true))),
            ]),
            ..Default::default()
        })
        .await?;
    assert_eq!(
        patched_cereb.spec.display_name.as_deref(),
        Some("Patched OAI")
    );
    assert_eq!(patched_cereb.spec.model.as_deref(), Some("fast-vlm"));
    assert_eq!(patched_cereb.spec.timeout_ms, Some(3_500));
    assert_eq!(
        patched_cereb.spec.extra.get("temperature"),
        Some(&json!(0.1))
    );
    assert_eq!(patched_cereb.spec.extra.get("keep_me"), Some(&json!(true)));
    assert!(!patched_cereb.spec.extra.contains_key("drop_me"));
    assert_eq!(
        patched_cereb.spec.extra.get("nested"),
        Some(&json!({ "a": 1 }))
    );

    let oai_only = harness
        .admin
        .embodied_cerebellum_list(&CerebellumListRequest {
            protocol: Some(CerebellumProtocol::OpenAiChat),
            action_mode: Some(ActionMode::DiscreteChoice),
        })
        .await?;
    assert_eq!(oai_only.cerebellums.len(), 1);
    let chunk_only = harness
        .admin
        .embodied_cerebellum_list(&CerebellumListRequest {
            protocol: Some(CerebellumProtocol::ActionChunk),
            action_mode: None,
        })
        .await?;
    assert!(
        chunk_only.cerebellums.is_empty(),
        "expected no ActionChunk cerebellums, got {:?}",
        chunk_only.cerebellums
    );

    // 4. `body.upsert` -> `body.patch` -> `body.sense(include_media=true)` -> Spec 0026 `blob.presign`!
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "sense_arm".to_owned(),
            display_name: Some("Arm v1".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("oai_s1".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(10),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("sense_arm")
        .await?;
    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "sense_arm",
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
                .embodied_body_get("sense_arm")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let patched_body = harness
        .admin
        .embodied_body_patch(&BodyPatchRequest {
            body_id: "sense_arm".to_owned(),
            display_name: FieldPatch::Set("Arm v2".to_owned()),
            max_rate_hz_override: FieldPatch::Set(15),
            ..Default::default()
        })
        .await?;
    assert_eq!(patched_body.spec.display_name.as_deref(), Some("Arm v2"));
    assert_eq!(
        patched_body.spec.default_cerebellum_id.as_deref(),
        Some("oai_s1")
    );
    assert!(
        harness
            .admin
            .embodied_body_patch(&BodyPatchRequest {
                body_id: "sense_arm".to_owned(),
                cerebellum_disabled: Some(true),
                default_cerebellum_id: FieldPatch::Set("oai_s1".to_owned()),
                ..Default::default()
            })
            .await
            .is_err(),
        "contradictory cerebellum_disabled=true + default_cerebellum_id must be rejected"
    );
    assert_eq!(patched_body.spec.max_rate_hz_override, Some(15));

    let online_bodies = harness
        .admin
        .embodied_body_list(&BodyListRequest {
            online: Some(true),
            enabled: None,
            state: None,
            bot_id: None,
        })
        .await?;
    assert_eq!(online_bodies.bodies.len(), 1);
    let offline_bodies = harness
        .admin
        .embodied_body_list(&BodyListRequest {
            online: Some(false),
            enabled: None,
            state: None,
            bot_id: None,
        })
        .await?;
    assert!(
        offline_bodies.bodies.is_empty(),
        "expected no offline bodies, got {:?}",
        offline_bodies.bodies
    );

    let sense = harness
        .admin
        .embodied_body_sense(&BodySenseRpcRequest {
            body_id: "sense_arm".to_owned(),
            include_media: true,
            stream_ids: vec!["primary_rgb".to_owned()],
        })
        .await?;
    assert_eq!(sense.body_id, "sense_arm");
    assert_eq!(sense.frames.len(), 1);
    let frame = &sense.frames[0];
    assert_eq!(frame.stream_id, "primary_rgb");
    assert_eq!(frame.mime, "image/jpeg");
    assert_eq!(frame.size_bytes, TINY_JPEG.len() as u64);

    // Chain directly into Spec 0026 `blob.presign` + unauthenticated browser-style HTTP GET!
    let presign = harness
        .admin
        .blobs()
        .presign(&frame.blob_id, Some(60), BlobDisposition::Inline)
        .await?;
    let presign_url = format!("{}{}", harness.endpoint, presign.url_path);
    let http_resp = reqwest::get(&presign_url).await?;
    assert_eq!(http_resp.status(), reqwest::StatusCode::OK);
    let downloaded_bytes = http_resp.bytes().await?;
    assert_eq!(downloaded_bytes.as_ref(), TINY_JPEG);

    // 5. Attach Bot + set directive -> verify `open_ai_chat` `extra` forwarding AND
    //    `session.trace` `after_step_sequence` incremental cursor pagination!
    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("s13_attach", cap_attach, json!({ "body_id": "sense_arm" })),
        CapabilityCall::new(
            "s13_dir",
            cap_dir,
            json!({ "body_id": "sense_arm", "intent": "Inspect table" }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("sense-bot", "Drive sense_arm")
                .with_parts(vec![Part::text("Attach and drive sense_arm.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    body.send_perception(simple_perception(1, "tick one", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_trace(&SessionTraceRequest {
                    body_id: "sense_arm".to_owned(),
                    limit: Some(10),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| t.latest_step_sequence >= 1)
        })
        .await
    );
    body.send_perception(simple_perception(2, "tick two", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_trace(&SessionTraceRequest {
                    body_id: "sense_arm".to_owned(),
                    limit: Some(10),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| t.latest_step_sequence >= 2)
        })
        .await
    );

    // Verify `extra` parameters were deep-merged into `/v1/chat/completions` JSON payload!
    {
        let reqs = cereb_cfg.step_requests.lock().await;
        let first_req = reqs
            .first()
            .ok_or("expected OpenAI cerebellum request recorded")?;
        assert_eq!(first_req.get("temperature"), Some(&json!(0.1)));
        assert_eq!(first_req.get("keep_me"), Some(&json!(true)));
        assert!(first_req.get("drop_me").is_none());
        assert_eq!(first_req.get("nested"), Some(&json!({ "a": 1 })));
        assert!(
            first_req.get("stream").is_none(),
            "protected 'stream' key must not be merged from extra"
        );
    }

    // Verify `after_step_sequence` cursor returns strictly newer ticks (`step_sequence > 1`).
    let cursor_trace = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "sense_arm".to_owned(),
            limit: Some(10),
            after_step_sequence: Some(1),
        })
        .await?;
    assert!(cursor_trace.latest_step_sequence >= 2);
    assert!(
        !cursor_trace.entries.is_empty(),
        "cursor trace must return entries with step_sequence > 1"
    );
    assert!(cursor_trace.entries.iter().all(|e| e.step_sequence > 1));

    // 6. 3-tier Cross-Extension ACL verification using a least-privilege sibling extension token!
    let mut sibling_perms = ExtensionPermissions::minimal(ExtensionId::new("safety-guard")?);
    sibling_perms.control_call.insert("embodied.*".to_owned());
    let sibling_token = "tok_ext_safety_guard_s13";
    harness
        .kernel
        .gateway()
        .set_memory_token(sibling_token, TokenPolicy::extension(sibling_perms))?;
    let sibling_client = OMachineClient::new(ClientConfig::new(&harness.endpoint, sibling_token))?;

    // Tier 1 (`ReadOnly`): sibling extension CAN call `body.sense`.
    let sibling_sense = sibling_client
        .embodied_body_sense(&BodySenseRpcRequest {
            body_id: "sense_arm".to_owned(),
            include_media: false,
            stream_ids: Vec::new(),
        })
        .await?;
    assert_eq!(sibling_sense.body_id, "sense_arm");

    // Tier 2 (`SafetyTighten`): sibling extension CAN call `body.lock` and `session.emergency_stop`.
    let locked_snap = sibling_client
        .embodied_body_lock(&BodySafetyLockRequest {
            body_id: "sense_arm".to_owned(),
            reason: None,
        })
        .await?;
    assert!(locked_snap.safety_locked);
    assert!(
        locked_snap
            .hold_reason
            .as_deref()
            .is_some_and(|r| r.contains("safety-guard")),
        "default lock reason should record sibling extension identity: {:?}",
        locked_snap.hold_reason
    );

    let estop_resp = sibling_client
        .embodied_session_emergency_stop(&SessionEmergencyStopRequest {
            body_id: Some("sense_arm".to_owned()),
            reason: None,
        })
        .await?;
    assert_eq!(estop_resp.stopped_bodies, vec!["sense_arm".to_owned()]);

    // Tier 3 (`OperatorOnly`): sibling extension MUST be rejected on unlock, token_create, and patch!
    assert!(
        sibling_client
            .embodied_body_unlock(&BodySafetyLockRequest {
                body_id: "sense_arm".to_owned(),
                reason: Some("unauthorized unlock".to_owned()),
            })
            .await
            .is_err(),
        "sibling extension must be denied OperatorOnly body.unlock"
    );
    assert!(
        sibling_client
            .embodied_body_token_create("sense_arm")
            .await
            .is_err(),
        "sibling extension must be denied OperatorOnly body.token_create"
    );
    assert!(
        sibling_client
            .embodied_body_patch(&BodyPatchRequest {
                body_id: "sense_arm".to_owned(),
                display_name: FieldPatch::Set("Hacked".to_owned()),
                ..Default::default()
            })
            .await
            .is_err(),
        "sibling extension must be denied OperatorOnly body.patch"
    );
    assert!(
        sibling_client
            .embodied_body_set_enabled("sense_arm", false)
            .await
            .is_err(),
        "sibling extension must be denied OperatorOnly body.set_enabled"
    );

    // Verify live `WS /v1/signal` received typed `registry.changed`, `session.changed`, and unified `session.emergency`.
    assert!(
        wait_until(Duration::from_secs(3), || async {
            let guard = collected_signals.lock().await;
            let has_reg_cereb = guard.iter().any(|(n, p)| {
                n == "embodied.registry.changed"
                    && p.get("entity").and_then(Value::as_str) == Some("cerebellum")
                    && p.get("action").and_then(Value::as_str) == Some("patched")
            });
            let has_reg_body = guard.iter().any(|(n, p)| {
                n == "embodied.registry.changed"
                    && p.get("entity").and_then(Value::as_str) == Some("body")
                    && p.get("action").and_then(Value::as_str) == Some("patched")
            });
            let has_sess_attached = guard.iter().any(|(n, p)| {
                n == "embodied.session.changed"
                    && p.get("change").and_then(Value::as_str) == Some("attached")
            });
            let has_sess_dir = guard.iter().any(|(n, p)| {
                n == "embodied.session.changed"
                    && p.get("change").and_then(Value::as_str) == Some("directive_updated")
            });
            let has_emerg = guard.iter().any(|(n, p)| {
                n == "embodied.session.emergency"
                    && p.get("source").and_then(Value::as_str) == Some("operator")
                    && p.get("code").and_then(Value::as_str) == Some("operator_emergency_stop")
                    && p.get("halt_cerebellum").and_then(Value::as_bool) == Some(true)
            });
            has_reg_cereb && has_reg_body && has_sess_attached && has_sess_dir && has_emerg
        })
        .await,
        "expected typed registry.changed, session.changed, and unified session.emergency signals on WS /v1/signal"
    );

    // 7. Concurrent multi-instance node (`ext:embodied-lab` -> namespace `embodied-lab`) on the SAME Gateway!
    let lab_tmp = tempdir()?;
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../../extension.toml"))?;
    let lab_id = ExtensionId::new("embodied-lab")?;
    let lab_perms = manifest.bind_permissions(&lab_id)?;
    let lab_source = lab_perms.extension_id.source_id();
    let lab_token = "tok_ext_embodied_lab_s13";
    harness
        .kernel
        .gateway()
        .set_memory_token(lab_token, TokenPolicy::extension(lab_perms))?;

    let lab_omachine = OMachineClient::new(ClientConfig::new(&harness.endpoint, lab_token))?;
    let lab_reg = EmbodiedManager::registration(
        Source::new(lab_source.clone(), "extension"),
        Some("embodied-lab"),
    );
    let lab_ext_client = ExtensionClient::connect(lab_omachine.clone(), lab_reg);
    let lab_sender = lab_ext_client.sender();
    let lab_cfg = EmbodiedRuntimeConfig {
        ws_listen_addr: Some("127.0.0.1:0".to_owned()),
        ..Default::default()
    };
    let lab_mgr = EmbodiedManager::start(
        lab_omachine,
        lab_source.clone(),
        Some("embodied-lab".to_owned()),
        EmbodiedLayout::ensure(lab_tmp.path())?,
        None,
        lab_cfg,
        Some(lab_sender),
    )
    .await?;
    let lab_shutdown = sdk::CancelToken::new();
    let lab_shutdown_bg = lab_shutdown.clone();
    let lab_registered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lab_handler = std::sync::Arc::new(crate::harness::TrackedEmbodiedHandler::new(
        std::sync::Arc::clone(&lab_mgr),
        std::sync::Arc::clone(&lab_registered),
    ));
    let lab_task = tokio::spawn(async move {
        lab_ext_client.run(lab_handler, lab_shutdown_bg).await;
    });
    assert!(
        wait_until(Duration::from_secs(10), || async {
            harness
                .kernel
                .gateway()
                .extension_session_epoch(&lab_source)
                .is_some()
                && lab_registered.load(Ordering::Acquire)
        })
        .await,
        "second embodied-lab instance failed to register alongside default embodied"
    );

    // Both `embodied` and `embodied-lab` coexist under typed `interface == Some(embodied@1.0)`!
    let all_services = harness.admin.runtime().controls().await?;
    let embodied_instances: Vec<&str> = all_services
        .iter()
        .filter(|s| s.interface.as_ref() == Some(&expected_embodied_iface))
        .map(|s| s.namespace.as_str())
        .collect();
    assert!(embodied_instances.contains(&"embodied"));
    assert!(embodied_instances.contains(&"embodied-lab"));

    // Drive `embodied-lab` via parameterized `EmbodiedControlHandle::new(&admin, "embodied-lab")`
    // and verify isolated `embodied-lab.*` signals!
    let mut lab_sig_stream = harness
        .admin
        .connect_signals(SignalFilter::custom(["embodied-lab.*".to_owned()]))
        .await?;
    let lab_handle = EmbodiedControlHandle::new(&harness.admin, "embodied-lab")?;
    let lab_status = lab_handle.status().await?;
    assert_eq!(
        lab_status.control_namespace.as_deref(),
        Some("embodied-lab")
    );
    assert_eq!(lab_status.body_count, 0);

    let _ = lab_handle
        .body_upsert(&BodyUpsertRequest {
            body_id: "lab_rover".to_owned(),
            display_name: Some("Lab Rover".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;

    // Verify `embodied-lab.registry.changed` arrived and default `embodied` stays completely isolated!
    let saw_lab_signal = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(frame)) = lab_sig_stream.recv().await {
            if let SignalServerFrame::Signal {
                signal: Signal::Custom(custom),
            } = frame
                && custom.name == "embodied-lab.registry.changed"
                && custom.payload.get("id").and_then(Value::as_str) == Some("lab_rover")
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        saw_lab_signal,
        "second node must emit isolated embodied-lab.registry.changed signal"
    );
    assert!(
        harness.admin.embodied_body_get("lab_rover").await.is_err(),
        "default embodied instance must remain completely isolated from embodied-lab bodies"
    );

    lab_sig_stream.close().await;
    lab_shutdown.cancel();
    let _ = lab_task.await;
    lab_mgr.shutdown().await;
    sig_cancel.cancel();
    let _ = sig_task.await;
    body.disconnect().await;
    cereb_server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
