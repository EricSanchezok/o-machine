// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use gateway::{
    BotSpawnRequest, ControlActionSpec, ControlServiceSpec, CreateTokenRequest, SignalSpec,
};
use o_machine_homie_core::HomieError;
use o_machine_homie_core::contract::{
    BotPatchInput, BotProjectRef, BotQueryInput, BotRunState, BotSpawnInput, BotTalkInput,
    ExtensionControlCallInput, HomieEvent, OracleEffortOverridePatch, OracleModelOverridePatch,
    OracleReasoningEffort,
};
use proto::ExtensionId;
use proto::contract::{ContractVersion, InterfaceContract, SignalContract};
use proto::event::Source;
use proto::permissions::{ExtensionPermissions, UpcallKind};
use proto::store::BotStatus;
use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    HomieTestRig, ScriptedStep, stage_and_wait_ready, text_turn, wait_for_event,
    wait_for_event_or_live,
};

#[tokio::test]
async fn bot_roster_receives_live_signals_and_supports_talk_stop_close() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("bot-mac").await?;
    rig.wait_for_signal_subscribed().await?;
    let admin = rig.admin_client()?;

    // Spawn an idle specialist Bot on oms -> Homie must receive live BotUpdated via WS /v1/signal.
    let spawned = admin
        .bots()
        .spawn(&BotSpawnRequest::new("researcher", "Deep web researcher"))
        .await?;

    wait_for_event_or_live(
        &mut rx,
        "BotChanged after spawn",
        || {
            runtime
                .bot_snapshot()
                .bots
                .iter()
                .any(|b| b.id == spawned.id.as_str())
                .then_some(())
        },
        |ev| {
            matches!(
                ev,
                HomieEvent::BotChanged(snap)
                    if snap.bots.iter().any(|b| b.id == spawned.id.as_str())
            )
            .then_some(())
        },
    )
    .await?;

    // Send an async task to the Bot through HomieRuntime::talk_bot.
    rig.oracle
        .push(ScriptedStep::turn(text_turn("research finished")));
    let _ = runtime
        .talk_bot(&BotTalkInput {
            bot_id: spawned.id.as_str().to_owned(),
            text: "summarize latest notes".to_owned(),
            upload_ids: vec![],
            urgent: false,
        })
        .await?;

    // Stop (safe even if already idle) and permanently close the Bot through HomieRuntime.
    let _ = runtime.stop_bot(spawned.id.as_str()).await?;
    let after_close = runtime.close_bot(spawned.id.as_str()).await?;
    assert!(
        !after_close.bots.iter().any(|b| b.id == spawned.id.as_str()),
        "permanently closed bot must leave active bot.roster"
    );
    let server_record = admin
        .bots()
        .get(&spawned.id)
        .await?
        .ok_or("expected archived bot record on server")?;
    assert_eq!(server_record.status, BotStatus::Closed);

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn bot_spawn_streams_thread_auto_titles_patches_summarizes_and_archives_read_only()
-> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut rx) = rig.pair_fresh_homie("bot-workbench-mac").await?;
    let admin = rig.admin_client()?;

    // Prepare a real UTF-8 named attachment file to verify shared staged blob upload on Bot spawn.
    let note_path = dir.path().join("中文日志.txt");
    std::fs::write(&note_path, b"error: timeout on line 42")?;
    runtime.approve_attachment_paths([note_path.clone()]);
    let upload_ids =
        stage_and_wait_ready(&runtime, &mut rx, vec![note_path.display().to_string()]).await?;

    // Script Bot's initial streaming reply turn.
    rig.oracle.push(ScriptedStep::streaming(
        vec!["checking log file"],
        vec!["已定位超时日志"],
        text_turn("已定位超时日志"),
    ));

    let project = BotProjectRef {
        node: "ws-homie-test".to_owned(),
        workspace_id: "o-machine".to_owned(),
    };
    let initial = runtime
        .spawn_bot(&BotSpawnInput {
            name: Some("初始标题".to_owned()),
            role: None,
            instructions: None,
            project: Some(project.clone()),
            capability_groups: None,
            model: None,
            reasoning_effort: None,
            text: "帮我看下中文日志里的报错".to_owned(),
            upload_ids,
            auto_title: false,
        })
        .await?;
    let bot_id = initial.detail.id.clone();
    assert_eq!(initial.detail.name, "初始标题");
    assert_eq!(initial.detail.project.as_ref(), Some(&project));

    wait_for_bot_reply(&mut rx, &bot_id, "已定位超时日志").await?;

    rig.oracle.push(ScriptedStep::turn(text_turn(
        r#"{"name": "排查中文日志报错", "role": "分析日志超时问题并定位根因"}"#,
    )));
    let summarized = runtime.summarize_bot_profile(&bot_id).await?;
    assert_eq!(summarized.detail.name, "排查中文日志报错");
    assert_eq!(summarized.detail.role, "分析日志超时问题并定位根因");

    let patched = runtime
        .patch_bot(&BotPatchInput {
            bot_id: bot_id.clone(),
            instructions: Some("每次修改后必须运行测试".to_owned()),
            clear_project: true,
            clear_capability_restriction: true,
            model: OracleModelOverridePatch::Set("test-vendor/foreground".to_owned()),
            reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Low),
            ..BotPatchInput::default()
        })
        .await?;
    assert_eq!(
        patched.detail.instructions.as_deref(),
        Some("每次修改后必须运行测试")
    );
    assert!(patched.detail.project.is_none());
    assert_eq!(
        patched.detail.model.as_deref(),
        Some("test-vendor/foreground")
    );
    assert_eq!(
        patched.detail.reasoning_effort,
        Some(OracleReasoningEffort::Low)
    );

    let _ = runtime.close_bot(&bot_id).await?;
    let archived_page = runtime
        .query_bots(&BotQueryInput {
            archived: true,
            keyword: Some("排查中文日志".to_owned()),
            limit: Some(20),
        })
        .await?;
    assert!(archived_page.items.iter().any(|b| b.id == bot_id));

    let reopened = runtime
        .open_bot(Some(&bot_id))
        .await?
        .ok_or("expected archived bot thread")?;
    assert_eq!(reopened.detail.status, BotRunState::Closed);
    assert!(reopened.messages.len() >= 2);
    assert_retained_bot_history(&runtime, &bot_id).await?;
    let mut close_events = runtime.subscribe();
    assert!(runtime.open_bot(None).await?.is_none());
    wait_for_event(&mut close_events, "BotThreadChanged(None)", |ev| {
        matches!(ev, HomieEvent::BotThreadChanged(None))
    })
    .await?;

    let server_rec = admin
        .bots()
        .get(&proto::BotId::new(&bot_id)?)
        .await?
        .ok_or("expected server bot record")?;
    assert_eq!(server_rec.name, "排查中文日志报错");
    assert_eq!(server_rec.status, BotStatus::Closed);

    runtime.shutdown().await;
    Ok(())
}

async fn assert_retained_bot_history(
    runtime: &o_machine_homie_core::HomieRuntime,
    bot_id: &str,
) -> TestResult {
    let mut events = runtime.subscribe();
    runtime.reconnect_machine()?;
    wait_for_event(
        &mut events,
        "retained Bot thread without old URLs",
        |event| {
            let HomieEvent::BotThreadChanged(Some(thread)) = event else {
                return false;
            };
            thread.detail.id == bot_id
                && thread.messages.iter().flat_map(|m| &m.parts).any(|part| {
                    matches!(
                        part,
                        o_machine_homie_core::contract::ChatPart::Attachment {
                            presigned_url: None,
                            ..
                        }
                    )
                })
        },
    )
    .await?;
    crate::harness::wait_for_connected(runtime, &mut events).await?;
    Ok(())
}

async fn wait_for_bot_reply(
    rx: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
    bot_id: &str,
    expected_substr: &str,
) -> TestResult {
    wait_for_event(rx, "BotThreadChanged with assistant reply", |ev| {
        matches!(
            ev,
            HomieEvent::BotThreadChanged(Some(snap))
                if snap.detail.id == bot_id
                    && snap.messages.iter().any(|m| {
                        m.parts.iter().any(|p| matches!(
                            p,
                            o_machine_homie_core::contract::ChatPart::Text { text }
                                if text.contains(expected_substr)
                        ))
                    })
        )
    })
    .await?;
    Ok(())
}

async fn spawn_mock_memory_extension(
    rig: &HomieTestRig,
) -> TestResult<(gateway::OMachineClient, tokio::task::JoinHandle<()>)> {
    let admin = rig.admin_client()?;
    let mem_id = ExtensionId::new("memory")?;
    let mut perms = ExtensionPermissions::minimal(mem_id.clone());
    perms.upcalls = BTreeSet::from([UpcallKind::Control, UpcallKind::Signal]);
    perms.control_provide = BTreeSet::from(["memory".to_owned()]);
    perms.signal_emit = BTreeSet::from(["memory".to_owned()]);

    let created_tok = admin
        .tokens()
        .create(&CreateTokenRequest::extension(perms))
        .await?;
    let ext_client = gateway::OMachineClient::new(gateway::ClientConfig::new(
        &rig.base_url,
        created_tok.token.as_str(),
    ))?;

    let registration = ExtensionRegistration::new(Source::new(mem_id.source_id(), "extension"))
        .with_name("Memory Extension")
        .with_description("Bi-temporal episodic memory engine")
        .with_version("1.0.0")
        .with_control_services([ControlServiceSpec::new("memory")
            .with_interface(InterfaceContract::new(
                "memory",
                ContractVersion::new(1, 0),
            )?)
            .with_description("Long-term episodic memory store")
            .with_actions(vec![ControlActionSpec::new(
                "search",
                "Search episodic memory entries",
            )])])
        .with_signal_specs(vec![
            SignalSpec::new("memory.entry.created")
                .with_contract(SignalContract::new("memory", ContractVersion::new(1, 0))?)
                .with_description("Emitted whenever a new memory entry is persisted"),
        ]);

    let mut ext_conn = ext_client.connect_extension(registration).await?;
    let ext_task = tokio::spawn(async move {
        while let Some(Ok(frame)) = ext_conn.recv().await {
            if let ExtensionServerFrame::ControlInvoke {
                call_id,
                namespace,
                action,
                payload,
                ..
            } = frame
            {
                let query = payload
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let _ = ext_conn
                    .send_frame(&ExtensionClientFrame::ControlResult {
                        call_id,
                        ok: true,
                        payload: json!({
                            "namespace": namespace,
                            "action": action,
                            "hits": [format!("recalled:{query}")],
                        }),
                    })
                    .await;
            }
        }
    });
    Ok((ext_client, ext_task))
}

#[tokio::test]
async fn universal_memory_extension_discovery_control_rpc_and_custom_signal() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("ext-mac").await?;
    rig.wait_for_signal_subscribed().await?;
    let (ext_client, ext_task) = spawn_mock_memory_extension(&rig).await?;

    // Wait for Homie to auto-discover `memory@1.0` & `signal:memory@1.0` via RuntimeChanged.
    let has_memory = |snap: &o_machine_homie_core::contract::ExtensionsSnapshot| {
        snap.control_services
            .iter()
            .any(|s| s.namespace == "memory")
            && snap
                .declared_signals
                .iter()
                .any(|s| s.name == "memory.entry.created")
    };
    wait_for_event_or_live(
        &mut rx,
        "ExtensionChanged with memory@1.0",
        || has_memory(&runtime.extension_snapshot()).then_some(()),
        |ev| matches!(ev, HomieEvent::ExtensionChanged(ref snap) if has_memory(snap)).then_some(()),
    )
    .await?;

    let ext_snap = runtime.extension_snapshot();
    let mem_ext = ext_snap
        .extensions
        .iter()
        .find(|e| e.id == "memory")
        .ok_or("memory extension item missing")?;
    assert_eq!(mem_ext.name, "Memory Extension");
    assert_eq!(
        mem_ext.description.as_deref(),
        Some("Bi-temporal episodic memory engine")
    );
    let mem_svc = ext_snap
        .control_services
        .iter()
        .find(|s| s.namespace == "memory")
        .ok_or("memory control service missing")?;
    assert_eq!(mem_svc.interface.as_deref(), Some("memory@1.0"));
    assert_eq!(mem_svc.actions.len(), 1);
    assert_eq!(mem_svc.actions[0].action, "search");

    // 1. Invoke generic Control Plane RPC `memory.search` through HomieRuntime.
    let rpc_out = runtime
        .extension_control_call(&ExtensionControlCallInput {
            namespace: "memory".to_owned(),
            action: "search".to_owned(),
            payload_json: r#"{"query":"homie-scarf"}"#.to_owned(),
        })
        .await?;
    assert_eq!(rpc_out.op, "memory.search");
    assert!(rpc_out.payload_json.contains("recalled:homie-scarf"));

    // 2. Emit live `Signal::Custom("memory.entry.created")` from the extension and verify Homie
    //    delivers it via `HomieEvent::ExtensionSignal` enriched with `signal:memory@1.0`.
    let _ = ext_client
        .signals()
        .emit_simple("memory.entry.created", json!({ "entry_id": "mem-42" }))
        .await?;

    let sig = wait_for_event_or_live(
        &mut rx,
        "ExtensionSignal memory.entry.created",
        || {
            runtime
                .extension_snapshot()
                .recent_signals
                .into_iter()
                .find(|s| s.name == "memory.entry.created")
        },
        |ev| match ev {
            HomieEvent::ExtensionSignal(sig) if sig.name == "memory.entry.created" => Some(sig),
            _ => None,
        },
    )
    .await?;

    assert_eq!(sig.contract.as_deref(), Some("signal:memory@1.0"));
    assert!(sig.payload_json.contains("mem-42"));

    assert!(
        runtime
            .extension_snapshot()
            .recent_signals
            .iter()
            .any(|s| s.name == "memory.entry.created"
                && s.contract.as_deref() == Some("signal:memory@1.0"))
    );

    ext_task.abort();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_control_call_rejects_kernel_namespaces() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("ext-acl-mac").await?;

    for (namespace, action) in [
        ("token", "list"),
        ("config", "get"),
        ("ext", "list"),
        ("oracle", "status"),
        ("host", "status"),
    ] {
        let err = runtime
            .extension_control_call(&ExtensionControlCallInput {
                namespace: namespace.to_owned(),
                action: action.to_owned(),
                payload_json: "{}".to_owned(),
            })
            .await
            .err()
            .ok_or_else(|| format!("expected kernel namespace '{namespace}' to be rejected"))?;
        assert!(
            matches!(err, HomieError::InvalidArgument(_)),
            "expected InvalidArgument for '{namespace}.{action}', got {err:?}"
        );
    }

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn open_bot_rapid_switches_preserve_latest_selection() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("bot-switch-mac").await?;
    let admin = rig.admin_client()?;

    let bot_a = admin
        .bots()
        .spawn(&BotSpawnRequest::new("bot-alpha", "Alpha specialist"))
        .await?;
    let bot_b = admin
        .bots()
        .spawn(&BotSpawnRequest::new("bot-beta", "Beta specialist"))
        .await?;

    // Rapidly race two concurrent open_bot calls; bot_b starts second and supersedes bot_a.
    let (res_a, res_b) = tokio::join!(
        runtime.open_bot(Some(bot_a.id.as_str())),
        runtime.open_bot(Some(bot_b.id.as_str())),
    );
    assert!(
        res_a?.is_none(),
        "earlier open_bot call must be superseded by later bot_open_gen"
    );
    let snap = res_b?.ok_or("expected bot_b snapshot")?;
    assert_eq!(snap.detail.id, bot_b.id.as_str());
    wait_for_event(&mut rx, "BotThreadChanged(bot_b)", |ev| {
        matches!(ev, HomieEvent::BotThreadChanged(Some(t)) if t.detail.id == bot_b.id.as_str())
    })
    .await?;
    let reopened = runtime
        .open_bot(Some(bot_b.id.as_str()))
        .await?
        .ok_or("expected bot_b to remain open")?;
    assert_eq!(reopened.detail.id, bot_b.id.as_str());

    runtime.shutdown().await;
    Ok(())
}
