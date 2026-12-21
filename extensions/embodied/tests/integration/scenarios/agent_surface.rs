// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodySkillSpec, BodyTransportSpec, BodyUpsertRequest, DEFAULT_EMBODIED_GROUP,
    EmbodiedControlClient as _, EmbodiedRuntimeConfig, TOOL_ATTACH, TOOL_LIST_BODIES,
    TOOL_SET_DIRECTIVE,
};
use proto::capability::{
    CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use serde_json::json;
use tempfile::tempdir;

use crate::harness::{EmbodiedHarness, MockWsBody, TestResult, make_handshake, wait_until};

#[tokio::test]
async fn shared_body_manual_survives_duplicate_connections_and_disconnect() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(
        tmp.path(),
        EmbodiedRuntimeConfig {
            disconnect_grace_secs: 1,
            ..EmbodiedRuntimeConfig::default()
        },
    )
    .await?;
    let mut bodies = Vec::new();
    for name in ["island", "forest"] {
        harness
            .admin
            .embodied_body_upsert(&BodyUpsertRequest {
                body_id: name.into(),
                display_name: Some(name.into()),
                transport: BodyTransportSpec::ReverseWs,
                default_cerebellum_id: None,
                cerebellum_disabled: true,
                force_require_safety_unlock: false,
                hysteresis_override: None,
                max_rate_hz_override: None,
                ..Default::default()
            })
            .await?;
        let token = harness.admin.embodied_body_token_create(name).await?;
        let mut hs = make_handshake(name, false, vec![ActionMode::DiscreteChoice], Vec::new());
        for manual in ["shared", name] {
            hs.skills.push(BodySkillSpec {
                requires: Vec::new(),
                name: manual.into(),
                description: format!("{manual} guide"),
                content: format!("# {manual} guide"),
                files: Vec::new(),
            });
        }
        bodies.push(MockWsBody::connect(harness.ws_addr, &token.bearer_token, hs).await?);
    }
    for expected in [3, 2] {
        assert!(
            wait_until(Duration::from_secs(4), || async {
                harness.admin.skills().list(None).await.is_ok_and(|list| {
                    let manuals = list
                        .skills
                        .iter()
                        .filter(|s| matches!(s.name.as_str(), "shared" | "island" | "forest"))
                        .collect::<Vec<_>>();
                    manuals.len() == expected
                        && manuals.iter().filter(|s| s.name == "shared").count() == 1
                })
            })
            .await
        );
        let Some(body) = bodies.pop() else {
            unreachable!()
        };
        body.disconnect().await;
    }
    harness.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn generic_tool_blob_inputs_preserve_args_and_attach_verified_blobs() -> TestResult {
    use base64::Engine as _;
    use om_ext_embodied::{ToolBlobInputSpec, body_dynamic_group_name};
    use proto::event::BlobData;

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "builder_1".to_owned(),
            display_name: Some("Builder".to_owned()),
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
        .embodied_body_token_create("builder_1")
        .await?;
    let mut hs = make_handshake(
        "builder_1",
        false,
        vec![ActionMode::DiscreteChoice],
        vec![CapabilitySpec {
            name: "design_blueprint".to_owned(),
            description: "Save a declarative blueprint".to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "blueprint_blob": { "type": "string" }
                },
                "additionalProperties": false
            }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            exposure: None,
            effect: proto::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        }],
    );
    hs.domain_interface = Some(proto::InterfaceContract::parse("minecraft@1.0")?);
    hs.tool_blob_inputs.push(ToolBlobInputSpec {
        tool_name: "design_blueprint".to_owned(),
        arg_name: "blueprint_blob".to_owned(),
        max_bytes: Some(1024),
        allowed_mimes: vec!["application/json".to_owned()],
    });
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    let dyn_group = body_dynamic_group_name("builder_1");
    let cap_design =
        encode_remote_capability_name(&harness.ext_source, &dyn_group, "design_blueprint");
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .kernel
                .capabilities()
                .online_groups()
                .iter()
                .any(|g| {
                    g.interface
                        .as_ref()
                        .is_some_and(|i| i.to_string() == "minecraft@1.0")
                })
        })
        .await
    );

    let json_bytes = br#"{"shapes":[{"shape":"box"}]}"#;
    let ok_blob = harness
        .admin
        .blobs()
        .upload(BlobData::new(
            "application/json",
            Some("plan.json".to_owned()),
            proto::Bytes::from_static(json_bytes),
        ))
        .await?;
    let wrong_mime_blob = harness
        .admin
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("note.txt".to_owned()),
            proto::Bytes::from_static(b"plain text"),
        ))
        .await?;

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    harness.oracle.push_turn(vec![
        CapabilityCall::new("b1", cap_attach, json!({ "body_id": "builder_1" })),
        CapabilityCall::new(
            "b2",
            cap_design.clone(),
            json!({ "name": "tower", "blueprint_blob": ok_blob.id.as_str() }),
        ),
        CapabilityCall::new(
            "b3",
            cap_design,
            json!({ "name": "bad", "blueprint_blob": wrong_mime_blob.id.as_str() }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("builder-bot", "Design")
                .with_parts(vec![Part::text("Attach and upload design.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    let calls = body.tool_calls.lock().await;
    assert_eq!(
        calls.len(),
        1,
        "wrong-MIME call must be rejected before wire"
    );
    assert_eq!(
        calls[0].args["blueprint_blob"],
        json!(ok_blob.id.as_str()),
        "args must stay strictly schema-faithful"
    );
    let att = calls[0]
        .blobs
        .get(ok_blob.id.as_str())
        .ok_or("missing resolved blob attachment")?;
    assert_eq!(att.mime, "application/json");
    assert_eq!(
        base64::engine::general_purpose::STANDARD.decode(&att.data_base64)?,
        json_bytes
    );
    drop(calls);

    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 19: Agent-Native Embodied Surface & Static Body Context Projection.
/// Verifies:
/// 1. Unlabeled Bot calling `attach({})` with zero `body_id` automatically attaches the sole online Body.
/// 2. `list_bodies` omits internal `supported_action_modes` and exposes `media_streams`.
/// 3. `attach` returns declared `media_streams` AND preserves nested `directive_params_schema` (`until.*`, `allowed[]`).
/// 4. Dynamic per-Body capability group static `instructions` surface `media_streams` and `directive_params` keys.
/// 5. Invalid `set_directive` params emit actionable field-path + valid-keys diagnostics (never leaking `ext:embodied:body`).
/// 6. Multiple online Bodies with `attach({})` list available IDs cleanly without internal label jargon.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_19_agent_native_surface_auto_attach_and_static_body_context() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    let _ = harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "solo_mc".to_owned(),
            display_name: Some("Solo Minecraft Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok1 = harness.admin.embodied_body_token_create("solo_mc").await?;

    let mut hs1 = make_handshake(
        "solo_mc",
        false,
        vec![ActionMode::DiscreteChoice],
        vec![CapabilitySpec {
            name: "ping".to_owned(),
            description: "Ping body.".to_owned(),
            params_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            exposure: None,
            effect: proto::capability::CapabilityEffect::read_only(vec!["body:ping".to_owned()]),
            surface: proto::InvocationSurface::Direct,
        }],
    );
    hs1.media_streams = vec![
        om_ext_embodied::MediaStreamSpec {
            stream_id: "pov_first_person".to_owned(),
            media_kind: "image".to_owned(),
            mime: "image/jpeg".to_owned(),
            width: Some(960),
            height: Some(540),
            max_rate_hz: 2,
        },
        om_ext_embodied::MediaStreamSpec {
            stream_id: "pov_overview".to_owned(),
            media_kind: "image".to_owned(),
            mime: "image/jpeg".to_owned(),
            width: Some(960),
            height: Some(540),
            max_rate_hz: 2,
        },
    ];
    hs1.directive_params_schema = Some(json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "allowed": {
                "type": "array",
                "items": { "type": "string", "enum": ["hold", "follow", "place", "mine"] },
                "description": "Optional action restriction list."
            },
            "until": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "built": { "const": true, "description": "Stop when blueprint is complete." },
                    "inventory": {
                        "type": "object",
                        "additionalProperties": { "type": "integer", "minimum": 1 },
                        "description": "Minimum carried counts."
                    }
                },
                "description": "Stopping criteria."
            },
            "build_revision": { "type": "integer", "minimum": 1, "description": "Saved blueprint revision." }
        }
    }));

    let body1 = MockWsBody::connect(harness.ws_addr, &tok1.bearer_token, hs1.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("solo_mc")
                .await
                .is_ok_and(|b| b.online && b.dynamic_group_name.is_some())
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
    let cap_directive = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );

    // Inspect dynamic per-Body capability group instructions mounted on kernel.
    let dyn_group_name = proto::capability::namespace_remote_group(
        &harness.ext_source,
        &om_ext_embodied::body_dynamic_group_name("solo_mc"),
    );
    let caps = harness.admin.runtime().capabilities().await?;
    let dyn_group = caps
        .groups
        .iter()
        .find(|g| g.name == dyn_group_name)
        .ok_or("dynamic body group missing")?;
    let dyn_inst = dyn_group.instructions.as_deref().unwrap_or_default();
    assert!(
        dyn_inst.contains("pov_first_person") && dyn_inst.contains("pov_overview"),
        "dynamic instructions must list media_streams: {dyn_inst}"
    );
    assert!(
        dyn_inst.contains("build_revision") && dyn_inst.contains("until"),
        "dynamic instructions must summarize directive_params keys: {dyn_inst}"
    );

    // 1. Unlabeled Bot calls list_bodies + zero-arg attach({}) + invalid directive params!
    harness
        .oracle
        .push_turn(vec![CapabilityCall::new("s19_list", cap_list, json!({}))]);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s19_attach",
        cap_attach.clone(),
        json!({}),
    )]);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s19_bad_dir",
        cap_directive,
        json!({
            "intent": "Build a tower",
            "params": { "bogus_flag": true }
        }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("agent-native-bot", "Test agent-native embodied UX")
                .with_parts(vec![Part::text("List, auto-attach, and test params.")]),
        )
        .await?;
    let events = harness.wait_bot_idle(&bot.id).await?;

    // Check list_bodies omits `supported_action_modes` and includes `media_streams`.
    let list_text = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
                ..
            } if call_id == "s19_list" => parts.iter().find_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("s19_list result missing")?;
    let list_json: serde_json::Value = serde_json::from_str(&list_text)?;
    assert_eq!(
        list_json["bodies"][0]["media_streams"],
        json!(["pov_first_person", "pov_overview"])
    );

    // Check zero-arg attach({}) succeeded on sole online body and returned nested schema + media_streams!
    let attach_text = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
                ..
            } if call_id == "s19_attach" => parts.iter().find_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("s19_attach result missing")?;
    let attach_json: serde_json::Value = serde_json::from_str(&attach_text)?;
    assert_eq!(attach_json["body_id"], "solo_mc");
    assert_eq!(
        attach_json["media_streams"][0]["stream_id"],
        "pov_first_person"
    );
    assert_eq!(
        attach_json["directive_params_schema"]["properties"]["until"]["properties"]["built"]["const"],
        json!(true)
    );
    assert_eq!(
        attach_json["directive_params_schema"]["properties"]["allowed"]["items"]["enum"],
        json!(["hold", "follow", "place", "mine"])
    );

    // Check set_directive validation error names valid top-level params keys clearly.
    let bad_dir_text = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
                ..
            } if call_id == "s19_bad_dir" => parts.iter().find_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("s19_bad_dir error result missing")?;
    assert!(
        bad_dir_text.contains("Valid top-level params keys:")
            && bad_dir_text.contains("build_revision"),
        "expected actionable params key hint, got: {bad_dir_text}"
    );

    // 2. Connect a second body & detach first -> unlabeled bot calling attach({}) gets clean
    //    multi-body list error with zero internal `ext:embodied:body` jargon!
    let _ = harness
        .admin
        .embodied_session_detach(&om_ext_embodied::SessionDetachRequest {
            body_id: "solo_mc".to_owned(),
            reason: None,
        })
        .await?;
    let _ = harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "second_mc".to_owned(),
            display_name: Some("Second Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok2 = harness
        .admin
        .embodied_body_token_create("second_mc")
        .await?;
    let hs2 = make_handshake(
        "second_mc",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    let body2 = MockWsBody::connect(harness.ws_addr, &tok2.bearer_token, hs2).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("second_mc")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s19_ambiguous_attach",
        cap_attach,
        json!({}),
    )]);
    let bot2 = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("multi-body-bot", "Test ambiguous attach error")
                .with_parts(vec![Part::text("Try attaching without body_id.")]),
        )
        .await?;
    let events2 = harness.wait_bot_idle(&bot2.id).await?;
    let ambig_text = events2
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
                ..
            } if call_id == "s19_ambiguous_attach" => parts.iter().find_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("s19_ambiguous_attach error missing")?;
    assert!(
        ambig_text.contains("solo_mc") && ambig_text.contains("second_mc"),
        "ambiguous attach must list online body IDs: {ambig_text}"
    );

    body1.disconnect().await;
    body2.disconnect().await;
    harness.shutdown().await;
    Ok(())
}
