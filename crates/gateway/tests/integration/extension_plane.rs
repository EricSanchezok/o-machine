// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Extension Plane transport tests (`WS /v1/extension`): capability invoke, dynamic
//! `CapabilitiesSync`, least-privilege Upcall gates, monotonic `epoch` takeover, and HTTP control
//! inference cancellation.
//!
//! High-level `ExtensionClient` / `ExtensionHandler` framework tests live in `crates/sdk`.

use std::sync::Arc;
use std::time::Duration;

use gateway::{GatewayError, InferenceGenerateRequest};
use kernel::gateway::TokenPolicy;
use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority, Source, StreamFrame};
use proto::hook::{HookMeta, HookPoint};
use proto::signal::SignalFilter;
use proto::skill::{RemoteSkillSpec, SkillPutFile};
use proto::wire::{
    DataServerFrame, EXTENSION_PROTOCOL_VERSION, ExtensionRegistration, ExtensionServerFrame,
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
        interface: None,
        name: "mac_tools".to_owned(),
        exposure: AgentExposure::Both,
        claim: Some("Run local commands on MacBook".to_owned()),
        instructions: None,
        entries: vec![CapabilitySpec {
            name: tool_name.to_owned(),
            description: "Execute a local MacBook check".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": { "cmd": { "type": "string" } }
            }),
            exposure: None,
            locks: vec!["mac:shell".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        }],
        requires: Vec::new(),
    }]
}

#[tokio::test]
async fn extension_plane_capability_invoke_heartbeat_and_dynamic_sync() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("ext:macbook")?, "extension");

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
        rig.client(TOKEN_CONTROL)?
            .status()
            .await?
            .metrics
            .active_extension_sessions,
        1
    );

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-1",
        "ext_macbook_mac_tools__run_local",
        json!({ "cmd": "uname" }),
    )));
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-remote-1",
        "send",
        json!({
            "target": "cli:alice",
            "text": "mac-run-finished"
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
        bot_labels,
        invocation_channel,
    } = inbound?
    else {
        return Err("expected ExtensionServerFrame::CapabilityInvoke".into());
    };
    assert_eq!(actor, proto::Actor::Foreground);
    assert_eq!(invocation_channel, proto::InvocationChannel::DirectTool);
    assert!(
        bot_labels.is_empty(),
        "foreground capability calls must carry empty bot_labels"
    );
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
            .any(|c| c.name == "ext_macbook_mac_tools__run_v2")
            && !caps
                .capabilities
                .iter()
                .any(|c| c.name == "ext_macbook_mac_tools__run_local"))
    })
    .await?;

    node_conn.close().await;
    data_conn.close().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_wrong_plane_rejected_and_epoch_takeover_succeeds() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("ext:macbook")?, "extension");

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
        "ext_macbook_mac_tools__run_local",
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

    // Undeclared Signal upcall rejected.
    let sig_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone()).with_signal_filter(SignalFilter::all()),
        )
        .await;
    assert!(sig_err.is_err());

    // Undeclared ControlService rejected.
    let ctrl_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone()).with_control_services(["caponly"]),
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
        requires: Vec::new(),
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if check().await? {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {label}").into());
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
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
async fn http_control_inference_propagates_client_disconnect_and_server_shutdown() -> TestResult {
    let mut rig = GatewayTestRig::start().await?;

    let ext_id = ExtensionId::new("infer-cancel")?;
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.syscalls.insert(SyscallScope::Inference);
    rig.kernel
        .gateway()
        .set_memory_token("tok-infer-cancel", TokenPolicy::extension(perms))?;

    // 1. Aborting an in-flight HTTP `POST /v1/control` request cancels the server-side Oracle via drop_guard.
    let started1 = Arc::new(tokio::sync::Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started1),
    });
    let client1 = rig.client("tok-infer-cancel")?;
    let started1_fut = started1.notified();
    let cancelled1_fut = rig.oracle.cancelled.notified();
    let call1 = tokio::spawn(async move {
        client1
            .inference()
            .generate(&InferenceGenerateRequest::for_slot(
                gateway::ModelSlot::Utility,
                vec![Part::text("disconnect me")],
            ))
            .await
    });
    timeout_op("oracle entered (disconnect)", started1_fut).await?;
    call1.abort();
    let _ = call1.await;
    timeout_op("oracle cancelled on HTTP disconnect", cancelled1_fut).await?;

    // 2. Stopping `GatewayServer` cancels an in-flight HTTP `POST /v1/control` inference call cleanly.
    let started2 = Arc::new(tokio::sync::Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started2),
    });
    let client2 = rig.client("tok-infer-cancel")?;
    let oracle = Arc::clone(&rig.oracle);
    let started2_fut = started2.notified();
    let cancelled2_fut = oracle.cancelled.notified();
    let call2 = tokio::spawn(async move {
        client2
            .inference()
            .generate(&InferenceGenerateRequest::for_slot(
                gateway::ModelSlot::Utility,
                vec![Part::text("shutdown me")],
            ))
            .await
    });
    timeout_op("oracle entered (shutdown)", started2_fut).await?;
    rig.stop_server().await?;
    timeout_op("oracle cancelled on server shutdown", cancelled2_fut).await?;
    let res = timeout_op("cancelled inference response on shutdown", call2).await??;
    assert!(
        res.is_err(),
        "expected cancelled/closed error when server shuts down mid-inference"
    );
    Ok(())
}

#[tokio::test]
async fn resilient_extension_receives_config_changed_lifecycle_event() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let ext_id = ExtensionId::new("imgcfg")?;
    let src_id = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    rig.kernel
        .gateway()
        .set_memory_token("tok-imgcfg", TokenPolicy::extension(perms))?;

    let client = rig.client("tok-imgcfg")?;
    let mut conn = client.connect_extension_resilient(ExtensionRegistration::new(Source::new(
        src_id.clone(),
        "extension",
    )));
    let registered = timeout_op("registered", conn.recv()).await?;
    assert!(matches!(
        registered,
        Some(gateway::ExtensionEvent::Registered { .. })
    ));

    assert!(
        rig.kernel
            .gateway()
            .notify_extension_config_changed(&src_id, 42)
    );
    let ev = timeout_op("config changed", conn.recv()).await?;
    assert_eq!(
        ev,
        Some(gateway::ExtensionEvent::ConfigChanged { revision: 42 })
    );
    conn.close();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_registered_handshake_always_precedes_concurrent_signal_storm() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let ext_id = ExtensionId::new("stormext")?;
    let src_id = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Signal);
    perms.upcalls.insert(UpcallKind::Capability);
    rig.kernel
        .gateway()
        .set_memory_token("tok-stormext", TokenPolicy::extension(perms))?;

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let signals = Arc::clone(rig.kernel.signals());
    let storm_source = proto::Actor::Extension {
        id: ExtensionId::new("emitter")?,
    };
    let storm_task = tokio::spawn(async move {
        let mut seq = 0_u64;
        while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
            seq += 1;
            signals.publish(proto::signal::Signal::Custom(Box::new(
                proto::signal::CustomSignal {
                    id: format!("storm-{seq}"),
                    name: "storm.tick".to_owned(),
                    source: storm_source.clone(),
                    ts_ms: 0,
                    payload: json!({ "seq": seq }),
                    hop: 0,
                    parent_signal_id: None,
                    correlation_id: None,
                },
            )));
            tokio::task::yield_now().await;
        }
    });

    let client = rig.client("tok-stormext")?;
    for attempt in 0..20 {
        let reg = ExtensionRegistration::new(Source::new(src_id.clone(), "extension"))
            .with_signal_filter(SignalFilter::topics([proto::signal::SignalTopic::Custom]));
        let conn = client.connect_extension(reg).await.map_err(|err| {
            format!("attempt {attempt}: Registered handshake raced with signal storm: {err}")
        })?;
        assert!(conn.epoch() >= 1);
        conn.close().await;
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = storm_task.await;
    Ok(())
}
