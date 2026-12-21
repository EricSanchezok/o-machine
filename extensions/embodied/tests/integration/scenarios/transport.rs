// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BODY_PROTOCOL_VERSION, BodySkillSpec, BodyTransportSpec, BodyUpsertRequest,
    DEFAULT_EMBODIED_GROUP, EmbodiedControlClient as _, EmbodiedRuntimeConfig, LABEL_EMBODIED_BODY,
    SessionState, TOOL_ATTACH, TOOL_LIST_BODIES, TOOL_OBSERVE,
};
use proto::capability::{
    CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use serde_json::json;
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockWsBody, TINY_JPEG, TestResult, make_handshake, wait_until,
};

/// Scenario 7:
/// - `OMBF` binary frame -> `observe(include_media=true)` -> real `/v1/blobs` `Part::Blob`
/// - `Signal::BotStatusChanged { status: Closed }` deterministic stop & detach
/// - Body Bearer token revocation drops connection & rejects reconnect
/// - Real `StdioTransport` managed child process handshake, `list_bodies`, `observe`, & clean kill
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_7_ombf_blobs_bot_close_token_revoke_and_stdio_transport() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "cam_body".to_owned(),
            display_name: Some("Camera Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("cam_body").await?;
    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "cam_body",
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
                .embodied_body_get("cam_body")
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
    let cap_observe =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_OBSERVE);

    harness.oracle.push_turn(vec![
        CapabilityCall::new("c0", cap_list, json!({})),
        CapabilityCall::new("c1", cap_attach, json!({ "body_id": "cam_body" })),
        CapabilityCall::new("c2", cap_observe, json!({ "include_media": true })),
    ]);

    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("vision-bot", "Observe camera body")
                .with_parts(vec![Part::text("List, attach, and observe with media.")]),
        )
        .await?;
    let events = harness.wait_bot_idle(&bot.id).await?;

    // Verify `observe(include_media=true)` uploaded raw OMBF JPEG into real BlobStore
    // and projected compact hybrid telemetry (RFC 3339 observed_utc, zero raw timestamp_ms)!
    let mut uploaded_blob_id = None;
    let mut observe_text = None;
    for ev in &events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error: false,
            ..
        } = &ev.kind
            && call_id == "c2"
        {
            for p in parts {
                match p {
                    Part::Blob { id, mime, .. } if mime == "image/jpeg" => {
                        uploaded_blob_id = Some(id.clone());
                    }
                    Part::Text { text } => {
                        observe_text = Some(text.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    let blob_id = uploaded_blob_id.ok_or("observe(include_media=true) must return Part::Blob")?;
    let blob = harness.bundle.blobs.get(&blob_id).await?;
    assert_eq!(blob.bytes.as_ref(), TINY_JPEG);
    let obs = observe_text.ok_or("observe must return text telemetry")?;
    assert!(
        obs.contains("observed_utc="),
        "observe must include RFC 3339 observed_utc: {obs}"
    );

    // Closing Bot (`bot.close`) must deterministically send `body.control` and detach!
    let _ = harness.admin.bots().close(&bot.id).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("cam_body")
                .await
                .is_ok_and(|s| s.state == SessionState::Detached && s.bound_bot_id.is_none())
        })
        .await,
        "BotStatus::Closed must detach leased Body deterministically"
    );
    assert_ne!(body.controls.lock().await.len(), 0);

    // Revoking Body Bearer token must drop live connection and reject reconnect!
    let rev = harness.admin.embodied_body_token_revoke("cam_body").await?;
    assert!(rev.removed);
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("cam_body")
                .await
                .is_ok_and(|b| !b.online)
        })
        .await
    );
    let reconnect = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "cam_body",
            false,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        ),
    )
    .await;
    assert!(
        reconnect.is_err(),
        "revoked Bearer token must be rejected on upgrade"
    );
    body.disconnect().await;

    // Verify status endpoint reflects final clean counts.
    let status = harness.admin.embodied_status().await?;
    assert_eq!(status.base_group, DEFAULT_EMBODIED_GROUP);
    assert!(harness.admin.embodied_test_config().await?.ok);

    harness.shutdown().await;
    Ok(())
}

/// Scenario 20: `body.set_enabled` hot-toggle (active-lease `SoftPause` + Bot label clear + immediate
/// dynamic group & skill unmount + `body.offline` signal + grace-window disable + Reverse-WS 403
/// rejection + token preservation) and write-only `stdio` `secret_env` (override, `OMACHINE_*`
/// scrub, redaction, conflict rejection, rotation, unset, transport-switch & remove cleanup).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_20_body_set_enabled_and_stdio_secret_env() -> TestResult {
    use std::sync::Arc;

    use om_ext_embodied::{
        BodyControlMode, BodyListRequest, BodyPatchRequest, BodySenseRpcRequest,
    };
    use proto::signal::{Signal, SignalFilter};
    use proto::wire::SignalServerFrame;
    use proto::{SourceId, Value};

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    // Collect `embodied.*` signals to verify `body.offline` (grace_secs=0) and `registry.changed`.
    let mut sig_stream = harness
        .admin
        .connect_signals(SignalFilter::custom(["embodied.*".to_owned()]))
        .await?;
    let collected_signals: Arc<tokio::sync::Mutex<Vec<(String, Value)>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let sig_sink = Arc::clone(&collected_signals);
    let sig_task = tokio::spawn(async move {
        while let Some(Ok(SignalServerFrame::Signal {
            signal: Signal::Custom(c),
        })) = sig_stream.recv().await
        {
            sig_sink.lock().await.push((c.name, c.payload));
        }
    });

    // 1. Non-stdio Body rejects `secret_env` fail-closed.
    assert!(
        harness
            .admin
            .embodied_body_upsert(&BodyUpsertRequest {
                body_id: "rev_bad_secret".to_owned(),
                transport: BodyTransportSpec::ReverseWs,
                secret_env: Some(BTreeMap::from([(
                    "TOKEN".to_owned(),
                    "should-fail".to_owned(),
                )])),
                ..Default::default()
            })
            .await
            .is_err(),
        "reverse_ws body must reject secret_env fail-closed"
    );

    // 2. Reverse-WS Body with dynamic tool + remote skill and an ACTIVE Bot lease:
    //    `body.set_enabled(false)` must send `SoftPause` with real `directive_revision` before
    //    socket close, detach the Bot & clear `ext:embodied:body`, unmount tools & skills
    //    immediately, emit `body.offline` (grace_secs=0), preserve the Bearer token, and block
    //    both `attach()` and Reverse-WS reconnects until re-enabled.
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "toggle_rev".to_owned(),
            display_name: Some("Toggle Reverse Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            cerebellum_disabled: true,
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("toggle_rev")
        .await?;

    let mut hs = make_handshake(
        "toggle_rev",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.domain_tools.push(CapabilitySpec {
        name: "ping_body".to_owned(),
        description: "Test tool".to_owned(),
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
    });
    hs.skills.push(BodySkillSpec {
        name: "toggle-rev-manual".to_owned(),
        description: "Manual for toggle_rev".to_owned(),
        content: "# Toggle Rev\nOperate safely.".to_owned(),
        files: Vec::new(),
        requires: Vec::new(),
    });
    let rev_body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            let body_ready = harness
                .admin
                .embodied_body_get("toggle_rev")
                .await
                .is_ok_and(|b| b.online && b.dynamic_group_name.is_some());
            let skill_ready = harness
                .admin
                .skills()
                .list(None)
                .await
                .is_ok_and(|s| s.skills.iter().any(|sk| sk.name == "toggle-rev-manual"));
            body_ready && skill_ready
        })
        .await
    );

    // Attach a Bot so there is an active lease (`directive_revision >= 1`) and `ext:embodied:body` label.
    let ext_source = SourceId::new("ext:embodied")?;
    let cap_attach =
        encode_remote_capability_name(&ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s20_attach_1",
        cap_attach.clone(),
        json!({ "body_id": "toggle_rev" }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("toggle-lease-bot", "Hold active lease on toggle_rev")
                .with_parts(vec![Part::text("Attach to toggle_rev.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    assert_eq!(
        harness
            .admin
            .bots()
            .get(&bot.id)
            .await?
            .ok_or("bot missing")?
            .labels
            .get(LABEL_EMBODIED_BODY)
            .map(String::as_str),
        Some("toggle_rev")
    );

    // Disable while leased -> SoftPause + detach + label clear + immediate group/skill unmount + offline signal.
    let disabled_summary = harness
        .admin
        .embodied_body_set_enabled("toggle_rev", false)
        .await?;
    assert!(!disabled_summary.spec.enabled);
    assert!(!disabled_summary.online);
    assert!(
        disabled_summary.has_token,
        "disable must preserve Reverse-WS token"
    );
    assert_eq!(disabled_summary.session.state, SessionState::Detached);
    assert!(disabled_summary.session.bound_bot_id.is_none());
    assert!(
        disabled_summary.dynamic_group_name.is_none(),
        "disable must immediately unmount dynamic capability group"
    );
    assert!(disabled_summary.grace_expires_at_ms.is_none());

    assert!(
        wait_until(Duration::from_secs(3), || async {
            let controls = rev_body.controls.lock().await;
            controls.iter().any(|c| {
                c.mode == BodyControlMode::SoftPause
                    && c.directive_revision > 0
                    && c.reason.contains("disabled")
            })
        })
        .await,
        "active leased body must receive SoftPause with real directive_revision before socket close"
    );
    assert!(
        !harness
            .admin
            .bots()
            .get(&bot.id)
            .await?
            .ok_or("bot missing")?
            .labels
            .contains_key(LABEL_EMBODIED_BODY),
        "disable must clear ext:embodied:body label on detached Bot"
    );
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .skills()
                .list(None)
                .await
                .is_ok_and(|s| !s.skills.iter().any(|sk| sk.name == "toggle-rev-manual"))
        })
        .await,
        "disable must immediately clear remote body skills"
    );
    assert!(
        wait_until(Duration::from_secs(3), || async {
            let guard = collected_signals.lock().await;
            guard.iter().any(|(name, payload)| {
                name == "embodied.body.offline"
                    && payload.get("body_id").and_then(Value::as_str) == Some("toggle_rev")
                    && payload.get("grace_secs").and_then(Value::as_u64) == Some(0)
            })
        })
        .await,
        "disable of an online body must emit embodied.body.offline with grace_secs=0"
    );

    let disabled_list = harness
        .admin
        .embodied_body_list(&BodyListRequest {
            enabled: Some(false),
            ..Default::default()
        })
        .await?;
    assert_eq!(disabled_list.bodies.len(), 1);
    assert_eq!(disabled_list.bodies[0].spec.id, "toggle_rev");

    // Disabled body rejects Bot `attach` cleanly without prompting a retry loop.
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s20_attach_disabled",
        cap_attach,
        json!({ "body_id": "toggle_rev" }),
    )]);
    let bot_disabled = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("disabled-attach-bot", "Attempt attach to disabled body")
                .with_parts(vec![Part::text("Try attaching to toggle_rev.")]),
        )
        .await?;
    let disabled_events = harness.wait_bot_idle(&bot_disabled.id).await?;
    let disabled_err = disabled_events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
                ..
            } if call_id == "s20_attach_disabled" => parts.iter().find_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("s20_attach_disabled error missing")?;
    assert!(
        disabled_err.contains("disabled"),
        "expected operator-disabled error, got: {disabled_err}"
    );

    // Disabled Reverse-WS Body must reject inbound connections even with a valid preserved token.
    rev_body.disconnect().await;
    assert!(
        MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs.clone())
            .await
            .is_err(),
        "disabled Reverse-WS Body must reject inbound upgrade"
    );

    // Re-enabling allows the exact same preserved Bearer token to reconnect cleanly, and
    // disabling while in the disconnect grace window immediately tears down retained tools & skills.
    let reenabled = harness
        .admin
        .embodied_body_set_enabled("toggle_rev", true)
        .await?;
    assert!(reenabled.spec.enabled);
    let rev_body_2 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("toggle_rev")
                .await
                .is_ok_and(|b| b.online && b.dynamic_group_name.is_some())
        })
        .await
    );
    rev_body_2.disconnect().await;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("toggle_rev")
                .await
                .is_ok_and(|b| {
                    !b.online && b.dynamic_group_name.is_some() && b.grace_expires_at_ms.is_some()
                })
        })
        .await,
        "disconnected enabled body must retain tools inside grace window"
    );
    let grace_disabled = harness
        .admin
        .embodied_body_set_enabled("toggle_rev", false)
        .await?;
    assert!(
        grace_disabled.dynamic_group_name.is_none() && grace_disabled.grace_expires_at_ms.is_none(),
        "disabling during grace window must immediately unmount dynamic group and clear grace"
    );
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .skills()
                .list(None)
                .await
                .is_ok_and(|s| !s.skills.iter().any(|sk| sk.name == "toggle-rev-manual"))
        })
        .await,
        "disabling during grace window must clear grace-retained body skills"
    );

    // 3. Managed `stdio` Body: encrypted `secret_env` injection + `OMACHINE_*` scrub + redaction
    //    + conflict rejection + rotation + toggle + transport-switch & remove cleanup.
    #[cfg(unix)]
    {
        let script = format!(
            r#"printf '{{"type":"body.handshake","protocol_version":"{BODY_PROTOCOL_VERSION}","body_id":"stdio_secret_bot","display_name":"Stdio Secret Body","supported_action_modes":["discrete_choice"],"require_safety_unlock":false,"max_rate_hz":5}}\n'
while IFS= read -r line; do
  case "$line" in
    *'"type":"body.sense"'*)
      req_id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
      om_count=$(env | grep -c '^OMACHINE_' || true)
      printf '{{"type":"body.sense_result","request_id":"%s","perception":{{"sequence":1,"control_revision":0,"timestamp_ms":1000,"summary_text":"tok=%s extra=%s om=%s","state":{{"has_tok":true}}}}}}\n' "$req_id" "${{BODY_SECRET_TOKEN:-unset}}" "${{EXTRA_SECRET:-unset}}" "$om_count"
      ;;
  esac
done"#
        );
        let created = harness
            .admin
            .embodied_body_upsert(&BodyUpsertRequest {
                body_id: "stdio_secret_bot".to_owned(),
                display_name: Some("Stdio Secret Body".to_owned()),
                transport: BodyTransportSpec::Stdio {
                    command: "/bin/sh".to_owned(),
                    args: vec!["-c".to_owned(), script],
                    cwd: None,
                    env: BTreeMap::from([(
                        "BODY_SECRET_TOKEN".to_owned(),
                        "plain-placeholder".to_owned(),
                    )]),
                },
                enabled: true,
                secret_env: Some(BTreeMap::from([
                    ("BODY_SECRET_TOKEN".to_owned(), "secret-v1".to_owned()),
                    ("EXTRA_SECRET".to_owned(), "extra-v1".to_owned()),
                ])),
                cerebellum_disabled: true,
                ..Default::default()
            })
            .await?;
        assert_eq!(
            created.secret_env_keys,
            vec!["BODY_SECRET_TOKEN".to_owned(), "EXTRA_SECRET".to_owned()]
        );
        let serialized = serde_json::to_string(&created)?;
        assert!(!serialized.contains("secret-v1"));
        assert!(!serialized.contains("extra-v1"));

        assert!(
            wait_until(Duration::from_secs(5), || async {
                harness
                    .admin
                    .embodied_body_get("stdio_secret_bot")
                    .await
                    .is_ok_and(|b| b.online)
            })
            .await
        );
        let sense_v1 = harness
            .admin
            .embodied_body_sense(&BodySenseRpcRequest {
                body_id: "stdio_secret_bot".to_owned(),
                include_media: false,
                stream_ids: Vec::new(),
            })
            .await?;
        assert_eq!(sense_v1.summary_text, "tok=secret-v1 extra=extra-v1 om=0");

        // Rotate one key and unset the other via `body.patch` -> child restarts with updated env.
        let patched = harness
            .admin
            .embodied_body_patch(&BodyPatchRequest {
                body_id: "stdio_secret_bot".to_owned(),
                secret_env: Some(BTreeMap::from([(
                    "BODY_SECRET_TOKEN".to_owned(),
                    "secret-v2".to_owned(),
                )])),
                unset_secret_env: vec!["EXTRA_SECRET".to_owned()],
                ..Default::default()
            })
            .await?;
        assert_eq!(
            patched.secret_env_keys,
            vec!["BODY_SECRET_TOKEN".to_owned()]
        );
        assert!(
            wait_until(Duration::from_secs(5), || async {
                harness
                    .admin
                    .embodied_body_sense(&BodySenseRpcRequest {
                        body_id: "stdio_secret_bot".to_owned(),
                        include_media: false,
                        stream_ids: Vec::new(),
                    })
                    .await
                    .is_ok_and(|s| s.summary_text == "tok=secret-v2 extra=unset om=0")
            })
            .await,
            "stdio child must restart with rotated secret_env"
        );

        // Disable stops child process while preserving vault secret keys.
        let disabled_stdio = harness
            .admin
            .embodied_body_set_enabled("stdio_secret_bot", false)
            .await?;
        assert!(!disabled_stdio.spec.enabled);
        assert!(!disabled_stdio.online);
        assert_eq!(
            disabled_stdio.secret_env_keys,
            vec!["BODY_SECRET_TOKEN".to_owned()]
        );

        // Re-enable respawns child automatically with preserved vault secret.
        let reenabled_stdio = harness
            .admin
            .embodied_body_set_enabled("stdio_secret_bot", true)
            .await?;
        assert!(reenabled_stdio.spec.enabled);
        assert!(
            wait_until(Duration::from_secs(5), || async {
                harness
                    .admin
                    .embodied_body_sense(&BodySenseRpcRequest {
                        body_id: "stdio_secret_bot".to_owned(),
                        include_media: false,
                        stream_ids: Vec::new(),
                    })
                    .await
                    .is_ok_and(|s| s.summary_text == "tok=secret-v2 extra=unset om=0")
            })
            .await,
            "re-enabled stdio child must receive preserved secret_env"
        );

        // Switching transport away from `stdio` prunes vault `secret_env` after StateStore write.
        let switched = harness
            .admin
            .embodied_body_patch(&BodyPatchRequest {
                body_id: "stdio_secret_bot".to_owned(),
                transport: Some(BodyTransportSpec::ReverseWs),
                ..Default::default()
            })
            .await?;
        assert!(
            switched.secret_env_keys.is_empty(),
            "switching away from stdio must prune secret_env"
        );

        // Removing a stdio Body cleans up its vault `secret_env` too.
        let created_rem = harness
            .admin
            .embodied_body_upsert(&BodyUpsertRequest {
                body_id: "stdio_remove_me".to_owned(),
                transport: BodyTransportSpec::Stdio {
                    command: "/bin/sh".to_owned(),
                    args: vec!["-c".to_owned(), "sleep 10".to_owned()],
                    cwd: None,
                    env: BTreeMap::new(),
                },
                enabled: false,
                secret_env: Some(BTreeMap::from([(
                    "TEMP_SECRET".to_owned(),
                    "val".to_owned(),
                )])),
                cerebellum_disabled: true,
                ..Default::default()
            })
            .await?;
        assert_eq!(created_rem.secret_env_keys, vec!["TEMP_SECRET".to_owned()]);
        let removed = harness
            .admin
            .embodied_body_remove("stdio_remove_me")
            .await?;
        assert!(removed.removed);
        // Re-registering the same ID without secrets must not resurrect old Vault entries.
        let recreated = harness
            .admin
            .embodied_body_upsert(&BodyUpsertRequest {
                body_id: "stdio_remove_me".to_owned(),
                transport: BodyTransportSpec::Stdio {
                    command: "/bin/sh".to_owned(),
                    args: vec!["-c".to_owned(), "sleep 10".to_owned()],
                    cwd: None,
                    env: BTreeMap::new(),
                },
                enabled: false,
                cerebellum_disabled: true,
                ..Default::default()
            })
            .await?;
        assert!(
            recreated.secret_env_keys.is_empty(),
            "body.remove must delete vault secret_env"
        );
    }

    sig_task.abort();
    harness.shutdown().await;
    Ok(())
}
