// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use gateway::{
    BotSpawnRequest, ControlActionSpec, ControlServiceSpec, CreateTokenRequest, SignalSpec,
};
use o_machine_homie_core::contract::{BotTalkInput, ExtensionControlCallInput, HomieEvent};
use proto::ExtensionId;
use proto::contract::{ContractVersion, InterfaceContract, SignalContract};
use proto::event::Source;
use proto::permissions::{ExtensionPermissions, UpcallKind};
use proto::store::BotStatus;
use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;

use crate::TestResult;
use crate::harness::{HomieTestRig, ScriptedStep, text_turn, wait_for_event};

#[tokio::test]
async fn bot_roster_receives_live_signals_and_supports_talk_stop_close() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("bot-mac").await?;
    let admin = rig.admin_client()?;

    // Spawn an idle specialist Bot on oms -> Homie must receive live BotUpdated via WS /v1/signal.
    let spawned = admin
        .bots()
        .spawn(&BotSpawnRequest::new("researcher", "Deep web researcher"))
        .await?;

    wait_for_event(&mut rx, "BotChanged after spawn", |ev| {
        matches!(
            ev,
            HomieEvent::BotChanged(snap)
                if snap.bots.iter().any(|b| b.id == spawned.id.as_str())
        )
    })
    .await?;

    // Send an async task to the Bot through HomieRuntime::talk_bot.
    rig.oracle
        .push(ScriptedStep::turn(text_turn("research finished")));
    let _ = runtime
        .talk_bot(&BotTalkInput {
            bot_id: spawned.id.as_str().to_owned(),
            text: "summarize latest notes".to_owned(),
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
    let (ext_client, ext_task) = spawn_mock_memory_extension(&rig).await?;

    // Wait for Homie to auto-discover `memory@1.0` & `signal:memory@1.0` via RuntimeChanged.
    wait_for_event(&mut rx, "ExtensionChanged with memory@1.0", |ev| {
        matches!(
            ev,
            HomieEvent::ExtensionChanged(snap)
                if snap.control_services.iter().any(|s| s.namespace == "memory")
                    && snap
                        .declared_signals
                        .iter()
                        .any(|s| s.name == "memory.entry.created")
        )
    })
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

    let sig_ev = wait_for_event(&mut rx, "ExtensionSignal memory.entry.created", |ev| {
        matches!(
            ev,
            HomieEvent::ExtensionSignal(sig) if sig.name == "memory.entry.created"
        )
    })
    .await?;

    if let HomieEvent::ExtensionSignal(sig) = sig_ev {
        assert_eq!(sig.contract.as_deref(), Some("signal:memory@1.0"));
        assert!(sig.payload_json.contains("mem-42"));
    } else {
        return Err("expected ExtensionSignal variant".into());
    }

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
