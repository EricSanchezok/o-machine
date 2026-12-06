// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Extension Plane transport tests (`WS /v1/extension`): capability invoke, dynamic
//! `CapabilitiesSync`, least-privilege Upcall gates, monotonic `epoch` takeover, HTTP control
//! inference cancellation, and removal of legacy `/v1/capability`.
//!
//! High-level `ExtensionClient` / `ExtensionHandler` framework tests live in `crates/sdk`.

use std::sync::Arc;
use std::time::Duration;

use gateway::{GatewayError, InferenceGenerateRequest};
use kernel::gateway::TokenPolicy;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority, Source};
use proto::hook::{HookMeta, HookPoint};
use proto::observe::ObserveFilter;
use proto::skill::{RemoteSkillSpec, SkillPutFile};
use proto::wire::{
    DataServerFrame, EXTENSION_PROTOCOL_VERSION, ExtensionRegistration, ExtensionServerFrame,
    StreamFrame,
};
use proto::{ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, TOKEN_DATA, TOKEN_EXTENSION, call_turn, text_turn,
    timeout_op,
};

fn mac_capability_groups(tool_name: &str) -> Vec<CapabilityGroup> {
    vec![CapabilityGroup {
        name: "mac_tools".to_owned(),
        exposure: CapabilityExposure::Both,
        claim: Some("Run local commands on MacBook".to_owned()),
        instructions: None,
        entries: vec![CapabilitySpec {
            name: tool_name.to_owned(),
            description: "Execute a local MacBook check".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": { "cmd": { "type": "string" } }
            }),
            locks: vec!["mac:shell".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    }]
}

#[tokio::test]
async fn extension_plane_capability_invoke_heartbeat_dynamic_sync_and_legacy_404() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("node:macbook")?, "node");

    // Legacy `/v1/capability` route is permanently deleted (single-track `/v1/extension`).
    let http = reqwest::Client::builder().no_proxy().build()?;
    let legacy_status = http
        .get(format!("{}/v1/capability", rig.base_url))
        .header("authorization", format!("Bearer {TOKEN_EXTENSION}"))
        .send()
        .await?
        .status();
    assert_eq!(legacy_status.as_u16(), 404);

    let node_client = rig.client(TOKEN_EXTENSION)?;
    let mut node_conn = node_client
        .connect_extension(
            ExtensionRegistration::new(node_source)
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await?;
    assert_eq!(node_conn.protocol_version(), EXTENSION_PROTOCOL_VERSION);
    assert!(node_conn.epoch() >= 1);
    assert_eq!(
        rig.client(TOKEN_DATA)?
            .healthz()
            .await?
            .active_extension_sessions,
        1
    );

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-1",
        "node_macbook_mac_tools__run_local",
        json!({ "cmd": "uname" }),
    )));
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-remote-1",
        "send",
        json!({
            "target": "cli:alice",
            "parts": [{ "type": "text", "text": "mac-run-finished" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-ext-1",
            vec![Part::text("check macbook")],
            Priority::High,
        )
        .await?;

    let Some(inbound) = timeout_op("extension capability invoke", node_conn.recv()).await? else {
        return Err("node_conn closed before invoke".into());
    };
    let ExtensionServerFrame::CapabilityInvoke {
        call_id,
        actor,
        group,
        name,
        args,
    } = inbound?
    else {
        return Err("expected ExtensionServerFrame::CapabilityInvoke".into());
    };
    assert_eq!(actor, proto::Actor::Foreground);
    assert_eq!(group, "mac_tools");
    assert_eq!(name, "run_local");
    assert_eq!(args["cmd"], json!("uname"));

    let node_sender = node_conn.sender();
    node_sender
        .send_capability_progress(&call_id, Some("running uname...".to_owned()))
        .await?;
    node_sender
        .send_capability_result(&call_id, vec![Part::text("Darwin arm64")], false)
        .await?;

    drain_until_turn_end(
        &mut data_conn,
        Some("Darwin arm64"),
        Some("mac-run-finished"),
    )
    .await?;

    // Dynamic `CapabilitiesSync` hot-swaps tools without reconnecting.
    node_sender
        .sync_capabilities(mac_capability_groups("run_v2"))
        .await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("synced capability run_v2", || async {
        let caps = admin.runtime().capabilities().await?;
        Ok(caps
            .capabilities
            .iter()
            .any(|c| c.name == "node_macbook_mac_tools__run_v2")
            && !caps
                .capabilities
                .iter()
                .any(|c| c.name == "node_macbook_mac_tools__run_local"))
    })
    .await?;

    node_conn.close().await;
    data_conn.close().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_wrong_plane_rejected_and_epoch_takeover_succeeds() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("node:macbook")?, "node");

    let data_client = rig.client(TOKEN_DATA)?;
    let forbidden = data_client
        .connect_extension(
            ExtensionRegistration::new(node_source.clone())
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await;
    assert!(matches!(forbidden, Err(GatewayError::Forbidden(_))));

    let node_client = rig.client(TOKEN_EXTENSION)?;
    let mut node_conn1 = node_client
        .connect_extension(
            ExtensionRegistration::new(node_source.clone())
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await?;
    let epoch1 = node_conn1.epoch();

    let mut node_conn2 = node_client
        .connect_extension(
            ExtensionRegistration::new(node_source)
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await?;
    assert!(node_conn2.epoch() > epoch1);

    // Superseded connection receives immediate policy close from the server.
    let old_evt = timeout_op("superseded close", node_conn1.recv()).await?;
    assert!(matches!(old_evt, None | Some(Err(_))));

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-2",
        "node_macbook_mac_tools__run_local",
        json!({ "cmd": "uptime" }),
    )));
    rig.oracle
        .push(ScriptedStep::turn(text_turn("takeover-done")));

    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-ext-2",
            vec![Part::text("check uptime")],
            Priority::High,
        )
        .await?;

    let Some(inbound2) = timeout_op("takeover invoke", node_conn2.recv()).await? else {
        return Err("node_conn2 closed before invoke".into());
    };
    let ExtensionServerFrame::CapabilityInvoke { call_id: cid2, .. } = inbound2? else {
        return Err("expected CapabilityInvoke on node_conn2".into());
    };
    node_conn2
        .sender()
        .send_capability_result(&cid2, vec![Part::text("up 42 days")], false)
        .await?;

    drain_until_turn_end(&mut data_conn, Some("up 42 days"), None).await?;
    node_conn2.close().await;
    data_conn.close().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_enforces_least_privilege_upcall_gates() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let ext_id = ExtensionId::new("caponly")?;
    let src_id = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    rig.kernel
        .gateway()
        .set_memory_token("tok-caponly", TokenPolicy::extension(perms))?;
    let client = rig.client("tok-caponly")?;
    let src = Source::new(src_id, "extension");

    // Undeclared Hook rejected.
    let hook_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone())
                .with_hooks(vec![HookMeta::new("h1", HookPoint::BeforeInfer)]),
        )
        .await;
    assert!(hook_err.is_err());

    // Undeclared Observe rejected.
    let obs_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone()).with_observe(ObserveFilter::all()),
        )
        .await;
    assert!(obs_err.is_err());

    // Undeclared ControlNamespace rejected.
    let ctrl_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone())
                .with_control_namespaces(vec!["caponly".to_owned()]),
        )
        .await;
    assert!(ctrl_err.is_err());

    // Undeclared Skill Upcall rejected on initial Register.
    let skill_blob = rig
        .client(TOKEN_CONTROL)?
        .blobs()
        .upload(BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            b"# Ephemeral Skill\n".as_slice(),
        ))
        .await?;
    let sample_skill = RemoteSkillSpec {
        name: "live-ext-skill".to_owned(),
        description: "Mounted over WS /v1/extension".to_owned(),
        files: vec![SkillPutFile {
            path: "SKILL.md".to_owned(),
            blob_id: skill_blob.id,
            executable: false,
        }],
    };
    let skill_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone()).with_skills(vec![sample_skill.clone()]),
        )
        .await;
    assert!(skill_err.is_err());

    // Undeclared protocol version rejected.
    let mut bad_proto = ExtensionRegistration::new(src.clone());
    bad_proto.protocol_version = "om-ext/999".to_owned();
    assert!(client.connect_extension(bad_proto).await.is_err());

    // Authorized Capability-only registration succeeds cleanly.
    let conn = client
        .connect_extension(
            ExtensionRegistration::new(src)
                .with_capability_groups(mac_capability_groups("allowed_tool")),
        )
        .await?;
    conn.close().await;

    // Authorized Skill Upcall extension mounts via `ExtensionSender::sync_skills` and unmounts on close.
    let skill_ext_id = ExtensionId::new("skillpub")?;
    let skill_src_id = skill_ext_id.source_id();
    let mut skill_perms = ExtensionPermissions::minimal(skill_ext_id);
    skill_perms.upcalls.insert(UpcallKind::Skill);
    rig.kernel
        .gateway()
        .set_memory_token("tok-skillpub", TokenPolicy::extension(skill_perms))?;
    let skill_client = rig.client("tok-skillpub")?;
    let admin = rig.client(TOKEN_CONTROL)?;

    let skill_conn = skill_client
        .connect_extension(ExtensionRegistration::new(Source::new(
            skill_src_id.clone(),
            "extension",
        )))
        .await?;
    skill_conn.sender().sync_skills(vec![sample_skill]).await?;
    wait_for_condition("remote skill mounted via WS", || async {
        Ok(admin.skills().get("live-ext-skill").await?.is_some())
    })
    .await?;
    let mounted = admin
        .skills()
        .get("live-ext-skill")
        .await?
        .ok_or("expected live-ext-skill")?;
    assert_eq!(mounted.source, Some(skill_src_id));

    skill_conn.close().await;
    wait_for_condition("remote skill unmounted after close", || async {
        Ok(admin.skills().get("live-ext-skill").await?.is_none())
    })
    .await?;
    Ok(())
}

async fn wait_for_condition<F, Fut>(label: &str, mut check: F) -> TestResult
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<bool, Box<dyn std::error::Error>>>,
{
    for _ in 0..80 {
        if check().await? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    Err(format!("timed out waiting for {label}").into())
}

async fn drain_until_turn_end(
    data_conn: &mut gateway::DataConnection,
    expected_tool_text: Option<&str>,
    expected_outbound_text: Option<&str>,
) -> TestResult {
    let mut saw_tool = expected_tool_text.is_none();
    let mut saw_outbound = expected_outbound_text.is_none();
    loop {
        let Some(frame) = timeout_op("data frame", data_conn.recv()).await? else {
            return Err("data_conn closed before StreamFrame::End".into());
        };
        match frame? {
            DataServerFrame::Stream {
                frame:
                    StreamFrame::CapabilityResult {
                        parts, is_error, ..
                    },
                ..
            } => {
                assert!(!is_error);
                if expected_tool_text.is_some()
                    && parts.first().and_then(Part::as_text) == expected_tool_text
                {
                    saw_tool = true;
                }
            }
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = event.kind
                    && expected_outbound_text.is_some()
                    && turn.parts.first().and_then(Part::as_text) == expected_outbound_text
                {
                    saw_outbound = true;
                }
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => break,
            _ => {}
        }
    }
    assert!(
        saw_tool,
        "missing expected tool result {expected_tool_text:?}"
    );
    assert!(
        saw_outbound,
        "missing expected outbound event {expected_outbound_text:?}"
    );
    Ok(())
}

#[tokio::test]
async fn http_control_inference_propagates_shutdown_and_token_cancellation() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let started = Arc::new(tokio::sync::Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started),
    });

    let ext_id = ExtensionId::new("infer-cancel")?;
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.syscalls.insert(SyscallScope::Inference);
    rig.kernel
        .gateway()
        .set_memory_token("tok-infer-cancel", TokenPolicy::extension(perms))?;

    let client = rig.client("tok-infer-cancel")?;
    let started_fut = started.notified();
    let call_task = tokio::spawn(async move {
        client
            .inference()
            .generate(&InferenceGenerateRequest {
                parts: vec![Part::text("slow prompt")],
                ..InferenceGenerateRequest::default()
            })
            .await
    });
    timeout_op("oracle entered", started_fut).await?;

    // Revoking token immediately cancels the in-flight HTTP `POST /v1/control` inference call!
    assert!(rig.kernel.gateway().revoke_memory_token("tok-infer-cancel"));
    let res = timeout_op("cancelled inference response", call_task).await??;
    let Err(err) = res else {
        return Err("expected cancelled inference error".into());
    };
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("cancelled"),
        "expected 'cancelled' error message, got: {err_msg}"
    );
    Ok(())
}
