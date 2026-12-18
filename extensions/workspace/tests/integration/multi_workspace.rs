// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for multi-workspace dynamic hot-mounting, `Bot.labels` 3-state
//! routing, `BeforeInfer` `<workspace_context>` injection, multi-dir `extra_dirs` confinement,
//! node-unique `proc_id` with G5 actor ownership isolation, cloud `StateStore` restart recovery,
//! `Unavailable` degradation, offline client reads, and `workspace.remove` running-process guards.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use kernel::bot::BotSender;
use kernel::capability::Caller;
use kernel::store::BotPatch;
use om_ext_workspace::env::capture_sanitized_child_env;
use om_ext_workspace::{
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, DEFAULT_WORKSPACE_GROUP, DEFAULT_WORKSPACE_ID,
    LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, MirrorProfile, PersistedWorkspacesState,
    ProcessState, SIGNAL_SUFFIX_WORKSPACES_CHANGED, SandboxMode, WorkspaceConfig,
    WorkspaceControlClient, WorkspaceFsListRequest, WorkspaceFsReadRequest, WorkspaceHealth,
    WorkspaceListRequest, WorkspaceManager, WorkspaceProcGetRequest, WorkspaceProcLogsRequest,
    WorkspaceProcsRequest, WorkspaceRemoveRequest, WorkspaceUpsertRequest,
};
use proto::capability::encode_remote_capability_name;
use proto::event::{BlobData, Part, Priority, Source};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::ExtensionRegistration;
use proto::{SourceId, Value};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;

use crate::{
    BotToolDriver, ScriptedOracle, SidecarE2eHarness, TestResult, extract_proc_id, test_limits,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_plane_e2e_hot_upsert_bot_labels_3state_routing_extra_dirs_and_before_infer()
-> TestResult {
    let tmp = tempdir()?;
    let proj_b = tmp.path().join("proj-b");
    let shared_extra = tmp.path().join("shared-docs");
    let forbidden_outside = tmp.path().join("forbidden-outside");
    std::fs::create_dir_all(proj_b.join(".git"))?;
    std::fs::create_dir_all(&shared_extra)?;
    std::fs::create_dir_all(&forbidden_outside)?;
    std::fs::write(proj_b.join("Cargo.toml"), "[package]\nname = \"proj-b\"\n")?;
    std::fs::write(shared_extra.join("spec.md"), "shared spec content\n")?;
    std::fs::write(forbidden_outside.join("secret.txt"), "top secret\n")?;

    let bundle = StorageBundle::in_memory();
    let blob_id = bundle
        .blobs
        .put(BlobData::new(
            "text/plain",
            Some("payload.txt".to_owned()),
            Bytes::from_static(b"pulled-into-extra\n"),
        ))
        .await?;

    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = SidecarE2eHarness::start(
        tmp.path(),
        Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
        bundle.clone(),
    )
    .await?;

    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    let ext_source = SourceId::new("ext:workspace")?;
    let exec_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "exec");

    let default_bot =
        BotToolDriver::spawn(Arc::clone(&h.kernel), bundle.clone(), Arc::clone(&oracle)).await?;
    let bg_default = default_bot
        .call_text(&exec_cap, json!({ "cmd": "sleep 60", "background": true }))
        .await?;
    let default_proc_id = extract_proc_id(&bg_default)?;

    verify_hot_upsert_and_foreground_hook(
        &h,
        &ws_ctrl,
        &oracle,
        &proj_b,
        &shared_extra,
        &default_proc_id,
    )
    .await?;
    verify_bound_bot_multi_dir_exec_blobs_and_fs(
        &h,
        &oracle,
        &bundle,
        &blob_id,
        &proj_b,
        &shared_extra,
        &forbidden_outside,
    )
    .await?;
    verify_unbound_other_node_and_missing_bot_routing(
        &h,
        &oracle,
        &bundle,
        &default_bot,
        &exec_cap,
        &tmp.path().join("default_ws"),
    )
    .await?;

    h.shutdown().await;
    Ok(())
}

async fn verify_hot_upsert_and_foreground_hook(
    h: &SidecarE2eHarness,
    ws_ctrl: &WorkspaceControlClient<'_>,
    oracle: &Arc<ScriptedOracle>,
    proj_b: &std::path::Path,
    shared_extra: &std::path::Path,
    default_proc_id: &str,
) -> TestResult {
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Custom]));

    let up = ws_ctrl
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "proj-b".to_owned(),
            name: Some("Project B".to_owned()),
            root: Some(proj_b.to_path_buf()),
            extra_dirs: vec![shared_extra.to_path_buf()],
            create_if_missing: false,
        })
        .await?;
    assert!(up.created && up.workspace.health == WorkspaceHealth::Ready);
    assert_eq!(up.workspace.extra_dirs.len(), 1);
    assert_eq!(h.manager.capability_groups().len(), 1);

    let default_proc_detail = ws_ctrl
        .proc_get(&WorkspaceProcGetRequest {
            proc_id: default_proc_id.to_owned(),
            tail_bytes: Some(0),
        })
        .await?;
    assert_eq!(default_proc_detail.summary.state, ProcessState::Running);

    let changed_sig =
        format!("{DEFAULT_WORKSPACE_CONTROL_NAMESPACE}.{SIGNAL_SUFFIX_WORKSPACES_CHANGED}");
    let mut saw_changed = false;
    for _ in 0..16 {
        let Ok(kernel::signal::SignalRecv::Signal(sig)) =
            tokio::time::timeout(Duration::from_secs(5), sig_sub.recv()).await
        else {
            break;
        };
        if let Signal::Custom(custom) = sig.as_ref()
            && custom.name == changed_sig
            && custom.payload.get("workspace_id").and_then(Value::as_str) == Some("proj-b")
            && custom.payload.get("action").and_then(Value::as_str) == Some("created")
        {
            saw_changed = true;
            break;
        }
    }
    assert!(saw_changed, "expected workspace.workspaces.changed signal");

    let _ = oracle.take_captured();
    let fg_src = Source::new(SourceId::new("cli:fg-test")?, "cli");
    let _ = h
        .kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            fg_src,
            vec![Part::text("list available projects")],
            None,
            None,
        )
        .await?;
    let _ = h.kernel.step().await?;
    let fg_captured = oracle.take_captured();
    assert!(!fg_captured.is_empty());
    assert!(!fg_captured[0].system_text.contains("proj-b"));
    assert!(
        fg_captured[0].items_text.contains("<workspace_context")
            && fg_captured[0].items_text.contains("proj-b (Project B)")
            && fg_captured[0].items_text.contains("ext_workspace_ws")
            && fg_captured[0].items_text.contains("spawn")
    );
    Ok(())
}

async fn verify_bound_bot_multi_dir_exec_blobs_and_fs(
    h: &SidecarE2eHarness,
    oracle: &Arc<ScriptedOracle>,
    bundle: &StorageBundle,
    blob_id: &proto::BlobId,
    proj_b: &std::path::Path,
    shared_extra: &std::path::Path,
    forbidden_outside: &std::path::Path,
) -> TestResult {
    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    let ext_source = SourceId::new("ext:workspace")?;
    let exec_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let pull_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "pull_blob");
    let push_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "push_blob");

    let _ = oracle.take_captured();
    let mut labels_a = BTreeMap::new();
    labels_a.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    labels_a.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-b".to_owned());
    let bot_a = BotToolDriver::spawn_with_labels(
        Arc::clone(&h.kernel),
        bundle.clone(),
        Arc::clone(oracle),
        "bot-proj-b",
        labels_a,
    )
    .await?;

    let pwd_a = bot_a.call_text(&exec_cap, json!({ "cmd": "pwd" })).await?;
    let proj_b_canon = proj_b.canonicalize()?.display().to_string();
    let shared_canon = shared_extra.canonicalize()?.display().to_string();
    assert!(pwd_a.contains(&proj_b_canon));
    assert!(
        oracle
            .take_captured()
            .iter()
            .any(|c| c.items_text.contains(&proj_b_canon) && c.items_text.contains(&shared_canon))
    );

    let extra_pwd = bot_a
        .call_text(
            &exec_cap,
            json!({ "cmd": "cat spec.md", "cwd": shared_canon }),
        )
        .await?;
    assert!(extra_pwd.contains("shared spec content"));

    let (outside_err, outside_msg) = bot_a
        .call_raw(
            &exec_cap,
            json!({ "cmd": "pwd", "cwd": forbidden_outside.display().to_string() }),
        )
        .await?;
    assert!(outside_err && outside_msg.starts_with("[path_violation]"));

    let extra_dest = format!("{shared_canon}/pulled.txt");
    let pull_ok = bot_a
        .call_json(
            &pull_cap,
            json!({ "blob_id": blob_id.to_string(), "path": extra_dest }),
        )
        .await?;
    assert_eq!(pull_ok["path"], extra_dest);
    let push_ok = bot_a
        .call_json(&push_cap, json!({ "path": extra_dest }))
        .await?;
    assert_eq!(push_ok["path"], extra_dest);

    let (bad_pull_err, bad_pull_msg) = bot_a
        .call_raw(
            &pull_cap,
            json!({
                "blob_id": blob_id.to_string(),
                "path": forbidden_outside.join("pwn.txt").display().to_string()
            }),
        )
        .await?;
    assert!(bad_pull_err && bad_pull_msg.starts_with("[path_violation]"));

    let ls_extra = ws_ctrl
        .fs_list(&WorkspaceFsListRequest {
            workspace_id: Some("proj-b".to_owned()),
            path: Some(shared_canon.clone()),
            ..WorkspaceFsListRequest::default()
        })
        .await?;
    assert!(
        ls_extra
            .entries
            .iter()
            .any(|e| e.path == format!("{shared_canon}/pulled.txt"))
    );
    let read_extra = ws_ctrl
        .fs_read(&WorkspaceFsReadRequest {
            workspace_id: Some("proj-b".to_owned()),
            path: format!("{shared_canon}/pulled.txt"),
            offset_bytes: 0,
            max_bytes: Some(128),
        })
        .await?;
    assert_eq!(read_extra.content.as_deref(), Some("pulled-into-extra\n"));
    Ok(())
}

async fn verify_unbound_other_node_and_missing_bot_routing(
    h: &SidecarE2eHarness,
    oracle: &Arc<ScriptedOracle>,
    bundle: &StorageBundle,
    default_bot: &BotToolDriver,
    exec_cap: &str,
    default_ws: &std::path::Path,
) -> TestResult {
    let _ = oracle.take_captured();
    let default_canon = default_ws.canonicalize()?.display().to_string();
    let pwd_default = default_bot
        .call_text(exec_cap, json!({ "cmd": "pwd" }))
        .await?;
    assert!(pwd_default.contains(&default_canon));
    assert!(
        oracle
            .take_captured()
            .iter()
            .any(|c| c.items_text.contains(&format!("default: {default_canon}")))
    );

    let _ = oracle.take_captured();
    let mut labels_other = BTreeMap::new();
    labels_other.insert(LABEL_WORKSPACE_NODE.to_owned(), "other-mac".to_owned());
    labels_other.insert(LABEL_WORKSPACE_ID.to_owned(), "remote-proj".to_owned());
    let bot_other = BotToolDriver::spawn_with_labels(
        Arc::clone(&h.kernel),
        bundle.clone(),
        Arc::clone(oracle),
        "bot-other-node",
        labels_other,
    )
    .await?;
    let (other_err, other_msg) = bot_other
        .call_raw(exec_cap, json!({ "cmd": "pwd" }))
        .await?;
    assert!(
        other_err
            && other_msg.starts_with("[not_found]")
            && other_msg.contains("other-mac")
            && other_msg.contains("do not retry on this node")
            && other_msg.contains("offline")
            && other_msg.contains("not attached to this bot"),
        "misrouted workspace.node must fail closed with actionable [not_found], got ({other_err}, {other_msg})"
    );
    assert!(
        oracle
            .take_captured()
            .iter()
            .all(|c| !c.items_text.contains("<workspace_context"))
    );

    let _ = oracle.take_captured();
    let mut labels_partial = BTreeMap::new();
    labels_partial.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-b".to_owned());
    let bot_partial = BotToolDriver::spawn_with_labels(
        Arc::clone(&h.kernel),
        bundle.clone(),
        Arc::clone(oracle),
        "bot-partial-label",
        labels_partial,
    )
    .await?;
    let (partial_err, partial_msg) = bot_partial
        .call_raw(exec_cap, json!({ "cmd": "pwd" }))
        .await?;
    assert!(
        partial_err
            && partial_msg.starts_with("[not_found]")
            && partial_msg.contains(LABEL_WORKSPACE_NODE),
        "partial workspace.id without workspace.node must fail closed, got ({partial_err}, {partial_msg})"
    );
    assert!(
        oracle
            .take_captured()
            .iter()
            .any(|c| c.items_text.contains("status=\"not_found\""))
    );

    let _ = oracle.take_captured();
    let mut labels_missing = BTreeMap::new();
    labels_missing.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    labels_missing.insert(LABEL_WORKSPACE_ID.to_owned(), "removed-proj".to_owned());
    let bot_missing = BotToolDriver::spawn_with_labels(
        Arc::clone(&h.kernel),
        bundle.clone(),
        Arc::clone(oracle),
        "bot-missing-ws",
        labels_missing,
    )
    .await?;
    let (missing_err, missing_msg) = bot_missing
        .call_raw(exec_cap, json!({ "cmd": "pwd" }))
        .await?;
    assert!(missing_err && missing_msg.starts_with("[not_found]"));
    assert!(
        oracle
            .take_captured()
            .iter()
            .any(|c| c.items_text.contains("status=\"not_found\""))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_plane_e2e_node_unique_proc_id_actor_isolation_and_rebind_continuity()
-> TestResult {
    let tmp = tempdir()?;
    let proj_shared = tmp.path().join("shared-proj");
    std::fs::create_dir_all(&proj_shared)?;

    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = SidecarE2eHarness::start(
        tmp.path(),
        Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
        bundle.clone(),
    )
    .await?;

    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    ws_ctrl
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "shared-proj".to_owned(),
            name: Some("Shared Project".to_owned()),
            root: Some(proj_shared),
            extra_dirs: Vec::new(),
            create_if_missing: false,
        })
        .await?;

    let mut shared_labels = BTreeMap::new();
    shared_labels.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    shared_labels.insert(LABEL_WORKSPACE_ID.to_owned(), "shared-proj".to_owned());

    let bot_a = BotToolDriver::spawn_with_labels(
        Arc::clone(&h.kernel),
        bundle.clone(),
        Arc::clone(&oracle),
        "bot-a",
        shared_labels.clone(),
    )
    .await?;
    let bot_b = BotToolDriver::spawn_with_labels(
        Arc::clone(&h.kernel),
        bundle,
        Arc::clone(&oracle),
        "bot-b",
        shared_labels,
    )
    .await?;

    let ext_source = SourceId::new("ext:workspace")?;
    let exec_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let proc_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "proc");

    let proc_a = extract_proc_id(
        &bot_a
            .call_text(
                &exec_cap,
                json!({ "cmd": "echo FROM_A; sleep 60", "background": true }),
            )
            .await?,
    )?;
    let proc_b = extract_proc_id(
        &bot_b
            .call_text(
                &exec_cap,
                json!({ "cmd": "echo FROM_B; sleep 60", "background": true }),
            )
            .await?,
    )?;
    assert_ne!(proc_a, proc_b);

    verify_cross_bot_isolation_and_operator_access(&ws_ctrl, &bot_a, &proc_cap, &proc_a, &proc_b)
        .await?;

    let mut patch_labels = BTreeMap::new();
    patch_labels.insert(
        LABEL_WORKSPACE_ID.to_owned(),
        Some(DEFAULT_WORKSPACE_ID.to_owned()),
    );
    let _ = h
        .kernel
        .bots()
        .patch(
            &BotSender::Agent(Caller::Foreground),
            &bot_a.bot_id,
            BotPatch {
                labels: patch_labels,
                ..BotPatch::default()
            },
        )
        .await?;
    let killed_a = bot_a
        .call_text(&proc_cap, json!({ "id": proc_a, "kill": true }))
        .await?;
    assert!(killed_a.contains("state=killed") && killed_a.contains("workspace=shared-proj"));

    h.shutdown().await;
    Ok(())
}

async fn verify_cross_bot_isolation_and_operator_access(
    ws_ctrl: &WorkspaceControlClient<'_>,
    bot_a: &BotToolDriver,
    proc_cap: &str,
    proc_a: &str,
    proc_b: &str,
) -> TestResult {
    let list_a = bot_a.call_json(proc_cap, json!({})).await?;
    let listed_ids_a: Vec<&str> = list_a["procs"]
        .as_array()
        .ok_or("missing procs array")?
        .iter()
        .filter_map(|p| p["proc_id"].as_str())
        .collect();
    assert_eq!(listed_ids_a, vec![proc_a]);

    let (cross_read_err, cross_read_msg) =
        bot_a.call_raw(proc_cap, json!({ "id": proc_b })).await?;
    assert!(cross_read_err && cross_read_msg.starts_with("[unauthorized]"));

    let (cross_kill_err, cross_kill_msg) = bot_a
        .call_raw(proc_cap, json!({ "id": proc_b, "kill": true }))
        .await?;
    assert!(cross_kill_err && cross_kill_msg.starts_with("[unauthorized]"));

    assert_eq!(
        ws_ctrl
            .procs(&WorkspaceProcsRequest::default())
            .await?
            .procs
            .len(),
        2
    );
    let detail_b = ws_ctrl
        .proc_get(&WorkspaceProcGetRequest {
            proc_id: proc_b.to_owned(),
            tail_bytes: Some(1024),
        })
        .await?;
    assert_eq!(detail_b.summary.workspace_id, "shared-proj");
    assert_eq!(detail_b.summary.state, ProcessState::Running);

    let logs_b = ws_ctrl
        .proc_logs(&WorkspaceProcLogsRequest {
            proc_id: proc_b.to_owned(),
            offset: Some(0),
            tail_bytes: None,
            max_bytes: Some(1024),
            wait_ms: Some(1_000),
        })
        .await?;
    assert_eq!(logs_b.workspace_id, "shared-proj");
    assert!(logs_b.output.contains("FROM_B"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_plane_e2e_state_store_restart_recovery_unavailable_degradation_and_remove_guard()
-> TestResult {
    let tmp = tempdir()?;
    let proj_ok = tmp.path().join("proj-ok");
    let proj_vanish = tmp.path().join("proj-vanish");
    std::fs::create_dir_all(&proj_ok)?;
    std::fs::create_dir_all(&proj_vanish)?;

    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = SidecarE2eHarness::start(
        tmp.path(),
        Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
        bundle.clone(),
    )
    .await?;

    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    ws_ctrl
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "proj-ok".to_owned(),
            name: Some("Healthy Project".to_owned()),
            root: Some(proj_ok),
            extra_dirs: Vec::new(),
            create_if_missing: false,
        })
        .await?;
    ws_ctrl
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "proj-vanish".to_owned(),
            name: Some("Removable Drive".to_owned()),
            root: Some(proj_vanish.clone()),
            extra_dirs: Vec::new(),
            create_if_missing: false,
        })
        .await?;

    h.ext_shutdown.cancel();
    let _ = h.ext_task.await;
    h.manager.shutdown().await;

    let persisted_raw = h
        .admin
        .state()
        .get("ext:workspace:workspaces")
        .await?
        .ok_or("expected persisted ext:workspace:workspaces in StateStore while offline")?;
    let persisted: PersistedWorkspacesState = serde_json::from_value(persisted_raw)?;
    let persisted_ids: Vec<&str> = persisted
        .workspaces
        .iter()
        .map(|w| w.workspace_id.as_str())
        .collect();
    assert!(persisted_ids.contains(&DEFAULT_WORKSPACE_ID));
    assert!(persisted_ids.contains(&"proj-ok"));
    assert!(persisted_ids.contains(&"proj-vanish"));

    verify_pre_sync_upsert_preserves_persisted_workspaces(
        &h.endpoint,
        &h.sidecar_token,
        tmp.path(),
    )
    .await?;

    std::fs::remove_dir_all(&proj_vanish)?;

    let (restarted, restart_shutdown, restart_task) =
        reconnect_restarted_workspace_sidecar(&h.kernel, &h.endpoint, &h.sidecar_token, tmp.path())
            .await?;

    verify_recovered_degradation_and_remove_guard(
        &h.kernel,
        &h.admin,
        &ws_ctrl,
        &bundle,
        &oracle,
        &proj_vanish,
    )
    .await?;

    restart_shutdown.cancel();
    let _ = restart_task.await;
    restarted.shutdown().await;
    h.server.shutdown();
    let _ = h.server_task.await;
    Ok(())
}

async fn reconnect_restarted_workspace_sidecar(
    kernel: &Arc<kernel::Kernel>,
    endpoint: &str,
    sidecar_token: &str,
    root: &std::path::Path,
) -> Result<
    (
        Arc<WorkspaceManager>,
        CancelToken,
        tokio::task::JoinHandle<()>,
    ),
    Box<dyn std::error::Error>,
> {
    let sidecar_source = SourceId::new("ext:workspace")?;
    let sidecar_client = OMachineClient::new(ClientConfig::new(endpoint, sidecar_token))?;
    let restarted = Arc::new(WorkspaceManager::new(WorkspaceConfig {
        source_id: sidecar_source.clone(),
        default_workdir: root.join("default_ws"),
        custom_claim: None,
        spool_dir: root.join("spools"),
        skills_dir: None,
        omachine: Some(sidecar_client.clone()),
        allow_skill_write: false,
        child_env: capture_sanitized_child_env(&[]),
        mirror_profile: MirrorProfile::Global,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        limits: test_limits(),
    })?);
    restarted.sync_persisted_workspaces().await?;

    let registration = ExtensionRegistration::new(Source::new(sidecar_source.clone(), "extension"))
        .with_capability_groups(restarted.capability_groups())
        .with_hooks(restarted.hooks())
        .with_signal_filter(SignalFilter::topics([SignalTopic::Bots]))
        .with_signal_specs(restarted.signal_specs())
        .with_control_services(restarted.control_services());
    let ext_client = ExtensionClient::connect(sidecar_client, registration);
    let restart_shutdown = CancelToken::new();
    let restart_shutdown_bg = restart_shutdown.clone();
    let restart_mgr_bg = Arc::clone(&restarted);
    let restart_task = tokio::spawn(async move {
        ext_client.run(restart_mgr_bg, restart_shutdown_bg).await;
    });

    crate::wait_until(
        Duration::from_secs(10),
        "restarted workspace extension registration",
        || async {
            Ok(kernel
                .gateway()
                .extension_session_epoch(&sidecar_source)
                .is_some()
                .then_some(()))
        },
    )
    .await?;
    Ok((restarted, restart_shutdown, restart_task))
}

fn node_ws_labels(ws_id: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned()),
        (LABEL_WORKSPACE_ID.to_owned(), ws_id.to_owned()),
    ])
}

async fn verify_recovered_degradation_and_remove_guard(
    kernel: &Arc<kernel::Kernel>,
    admin: &OMachineClient,
    ws_ctrl: &WorkspaceControlClient<'_>,
    bundle: &StorageBundle,
    oracle: &Arc<ScriptedOracle>,
    proj_vanish: &std::path::Path,
) -> TestResult {
    let sidecar_source = SourceId::new("ext:workspace")?;
    let list_all = ws_ctrl
        .workspace_list(&WorkspaceListRequest::default())
        .await?;
    assert_eq!(list_all.workspaces.len(), 3);
    assert!(
        list_all
            .workspaces
            .iter()
            .any(|w| w.workspace_id == "proj-ok" && w.health.is_ready())
    );
    assert!(list_all.workspaces.iter().any(|w| {
        w.workspace_id == "proj-vanish" && matches!(w.health, WorkspaceHealth::Unavailable { .. })
    }));
    assert!(!proj_vanish.exists());

    let test_report = ws_ctrl.test_config().await?;
    assert!(!test_report.ok);
    assert!(
        test_report
            .checks
            .iter()
            .any(|c| c.name == "workspace:proj-vanish" && !c.ok)
    );
    assert!(
        test_report
            .checks
            .iter()
            .any(|c| c.name == "workspace:proj-ok" && c.ok)
    );

    let bot_vanish = BotToolDriver::spawn_with_labels(
        Arc::clone(kernel),
        bundle.clone(),
        Arc::clone(oracle),
        "bot-vanish",
        node_ws_labels("proj-vanish"),
    )
    .await?;
    let exec_cap = encode_remote_capability_name(&sidecar_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let (unavail_err, unavail_msg) = bot_vanish
        .call_raw(&exec_cap, json!({ "cmd": "pwd" }))
        .await?;
    assert!(unavail_err && unavail_msg.starts_with("[unavailable]"));

    let bot_ok = BotToolDriver::spawn_with_labels(
        Arc::clone(kernel),
        bundle.clone(),
        Arc::clone(oracle),
        "bot-ok",
        node_ws_labels("proj-ok"),
    )
    .await?;
    let bg_proc_id = extract_proc_id(
        &bot_ok
            .call_text(&exec_cap, json!({ "cmd": "sleep 60", "background": true }))
            .await?,
    )?;

    assert!(
        ws_ctrl
            .workspace_remove(&WorkspaceRemoveRequest {
                workspace_id: "proj-ok".to_owned(),
                force: false,
            })
            .await
            .is_err()
    );
    assert!(
        ws_ctrl
            .workspace_remove(&WorkspaceRemoveRequest {
                workspace_id: DEFAULT_WORKSPACE_ID.to_owned(),
                force: true,
            })
            .await
            .is_err()
    );

    let removed = ws_ctrl
        .workspace_remove(&WorkspaceRemoveRequest {
            workspace_id: "proj-ok".to_owned(),
            force: true,
        })
        .await?;
    assert!(removed.removed && removed.killed_procs == vec![bg_proc_id]);

    let persisted_after_raw = admin
        .state()
        .get("ext:workspace:workspaces")
        .await?
        .ok_or("missing persisted state after remove")?;
    let persisted_after: PersistedWorkspacesState = serde_json::from_value(persisted_after_raw)?;
    assert!(
        !persisted_after
            .workspaces
            .iter()
            .any(|w| w.workspace_id == "proj-ok")
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_landlock_multi_dir_and_oom_score_adj_enforced_e2e() -> TestResult {
    use om_ext_workspace::platform::probe_sandbox;
    use om_ext_workspace::{ExecRequest, ProcessManager, ProcessManagerConfig, WorkspaceDirs};

    let self_exe = std::path::PathBuf::from(env!("CARGO_BIN_EXE_oms-ext-workspace"));
    if !probe_sandbox(SandboxMode::Auto, true)?.landlock_active {
        return Ok(());
    }

    // Place the test tree under `/var/tmp` (NOT `/tmp`, which is in `LINUX_LANDLOCK_RW_DEFAULTS`)
    // so Landlock strictly confines access to `proj_root` + `extra_dir` while blocking `secret_dir`.
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let proj_root = tmp.path().join("proj-a");
    let extra_dir = tmp.path().join("shared-docs");
    let secret_dir = tmp.path().join("secret-outside");
    let spool_dir = tmp.path().join("spools");
    for dir in [&proj_root, &extra_dir, &secret_dir, &spool_dir] {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(extra_dir.join("spec.md"), "EXTRA_READ_OK\n")?;
    std::fs::write(secret_dir.join("vault.txt"), "TOP_SECRET\n")?;

    let dirs = Arc::new(WorkspaceDirs::open(
        &proj_root,
        std::slice::from_ref(&extra_dir),
        false,
    )?);
    let pm = ProcessManager::new(ProcessManagerConfig {
        spool_dir,
        skills_dir: None,
        child_env: capture_sanitized_child_env(&[]),
        sandbox_mode: SandboxMode::Strict,
        self_exe: Some(self_exe),
        host_home: None,
        darwin_temp_dirs: Vec::new(),
        limits: test_limits(),
    });
    let cancel = CancelToken::new();
    let run = |cmd: String| {
        let pm = &pm;
        let dirs = Arc::clone(&dirs);
        let cancel = &cancel;
        async move {
            pm.exec(
                "proj-a",
                dirs,
                ExecRequest {
                    cmd,
                    cwd: None,
                    yield_ms: Some(5_000),
                    background: false,
                    interactive: false,
                    notify_on_exit: None,
                },
                proto::Actor::Foreground,
                cancel,
                &CancelToken::new(),
                None,
            )
            .await
        }
    };

    let extra_canon = extra_dir.canonicalize()?;
    let secret_canon = secret_dir.canonicalize()?;

    let ok_res = run(format!(
        "echo ROOT_OK > ok.txt && cat '{0}/spec.md' && echo EXTRA_W > '{0}/note.txt' && cat /proc/self/oom_score_adj",
        extra_canon.display()
    ))
    .await?;
    assert_eq!(ok_res.exit_code, Some(0), "stdout/err: {}", ok_res.output);
    assert!(ok_res.output.contains("EXTRA_READ_OK") && ok_res.output.contains("1000"));
    assert_eq!(
        std::fs::read_to_string(proj_root.join("ok.txt"))?.trim(),
        "ROOT_OK"
    );
    assert_eq!(
        std::fs::read_to_string(extra_dir.join("note.txt"))?.trim(),
        "EXTRA_W"
    );

    let denied_read = run(format!("cat '{}/vault.txt'", secret_canon.display())).await?;
    assert_ne!(denied_read.exit_code, Some(0));
    assert!(denied_read.output.contains("Permission denied"));

    let denied_write = run(format!("echo pwn > '{}/pwn.txt'", secret_canon.display())).await?;
    assert_ne!(denied_write.exit_code, Some(0));
    assert!(!secret_dir.join("pwn.txt").exists());

    pm.shutdown().await;
    Ok(())
}

#[cfg(target_os = "macos")]
struct MacosSeatbeltFixture {
    _tmp: tempfile::TempDir,
    proj_root: std::path::PathBuf,
    extra_dir: std::path::PathBuf,
    outside_dir: std::path::PathBuf,
    skills_dir: std::path::PathBuf,
    spool_dir: std::path::PathBuf,
    fake_home: std::path::PathBuf,
    dirs: Arc<om_ext_workspace::WorkspaceDirs>,
    pm: om_ext_workspace::ProcessManager,
}

#[cfg(target_os = "macos")]
fn setup_macos_seatbelt_fixture() -> Result<MacosSeatbeltFixture, Box<dyn std::error::Error>> {
    use om_ext_workspace::env::host_home_dir;
    use om_ext_workspace::platform::detect_host_temp_dirs;
    use om_ext_workspace::{ProcessManager, ProcessManagerConfig, WorkspaceDirs};

    // Place the test tree under `/var/tmp` (NOT `/tmp` or `DARWIN_USER_TEMP_DIR`) so the strict
    // Seatbelt write allowlist confines writes to `proj_root` + `extra_dir` while blocking
    // `outside_dir`, `skills_dir`, and `spool_logs_dir`. Use quotes/spaces/CJK in `extra_dir` to
    // prove `-D` parameter binding handles tricky paths with zero SBPL injection risk.
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let proj_root = tmp.path().join("proj-a");
    let extra_dir = tmp.path().join("shared \"docs\" (中文)");
    let outside_dir = tmp.path().join("outside-dir");
    let skills_dir = tmp.path().join("skills");
    let spool_dir = tmp.path().join("spools");
    let fake_home = tmp.path().join("fake-home");
    for dir in [
        &proj_root,
        &extra_dir,
        &outside_dir,
        &skills_dir,
        &spool_dir,
        &fake_home,
    ] {
        std::fs::create_dir_all(dir)?;
    }

    std::fs::create_dir_all(fake_home.join(".ssh"))?;
    std::fs::write(fake_home.join(".ssh/id_ed25519"), "SSH_PRIVATE_SECRET\n")?;
    std::fs::create_dir_all(fake_home.join(".o-machine/tokens"))?;
    std::fs::write(fake_home.join(".o-machine/tokens/tok"), "OM_TOKEN_SECRET\n")?;
    std::fs::create_dir_all(fake_home.join(".o-machine-server/secrets"))?;
    std::fs::write(
        fake_home.join(".o-machine-server/secrets/master.key"),
        "OMS_MASTER_SECRET\n",
    )?;

    if let Some(real_home) = host_home_dir() {
        let real_rustup = real_home.join(".rustup");
        if real_rustup.is_dir() {
            let _ = std::os::unix::fs::symlink(&real_rustup, fake_home.join(".rustup"));
        }
    }

    std::fs::write(extra_dir.join("spec.md"), "EXTRA_READ_OK\n")?;
    std::fs::write(skills_dir.join("SKILL.md"), "SKILL_READ_OK\n")?;
    std::fs::write(outside_dir.join("notes.txt"), "OUTSIDE_READ_OK\n")?;

    let dirs = Arc::new(WorkspaceDirs::open(
        &proj_root,
        std::slice::from_ref(&extra_dir),
        false,
    )?);
    let pm = ProcessManager::new(ProcessManagerConfig {
        spool_dir: spool_dir.clone(),
        skills_dir: Some(skills_dir.clone()),
        child_env: capture_sanitized_child_env(&[]),
        sandbox_mode: SandboxMode::Strict,
        self_exe: None,
        host_home: Some(fake_home.clone()),
        darwin_temp_dirs: detect_host_temp_dirs(),
        limits: test_limits(),
    });
    Ok(MacosSeatbeltFixture {
        _tmp: tmp,
        proj_root,
        extra_dir,
        outside_dir,
        skills_dir,
        spool_dir,
        fake_home,
        dirs,
        pm,
    })
}

#[cfg(target_os = "macos")]
async fn run_macos_seatbelt_cmd(
    fx: &MacosSeatbeltFixture,
    cancel: &CancelToken,
    cmd: String,
) -> Result<om_ext_workspace::ExecResponse, Box<dyn std::error::Error>> {
    Ok(fx
        .pm
        .exec(
            "proj-a",
            Arc::clone(&fx.dirs),
            om_ext_workspace::ExecRequest {
                cmd,
                cwd: None,
                yield_ms: Some(10_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            proto::Actor::Foreground,
            cancel,
            &CancelToken::new(),
            None,
        )
        .await?)
}

#[cfg(target_os = "macos")]
async fn assert_macos_seatbelt_red_checks(
    fx: &MacosSeatbeltFixture,
    cancel: &CancelToken,
) -> TestResult {
    let outside_canon = fx.outside_dir.canonicalize()?;
    let skills_canon = fx.skills_dir.canonicalize()?;
    let fake_home_canon = fx.fake_home.canonicalize()?;
    let logs_canon = fx.spool_dir.join("proj-a/logs");

    // RED-1: writing outside the workspace must be blocked by the macOS kernel.
    let red_write_outside = run_macos_seatbelt_cmd(
        fx,
        cancel,
        format!("echo pwn > '{}/pwn.txt'", outside_canon.display()),
    )
    .await?;
    assert_ne!(red_write_outside.exit_code, Some(0));
    assert!(
        red_write_outside.output.contains("Operation not permitted"),
        "expected Seatbelt EPERM, got: {}",
        red_write_outside.output
    );
    assert!(!fx.outside_dir.join("pwn.txt").exists());

    // RED-2: skills_dir and spool_logs_dir must stay read-only.
    let red_write_skills = run_macos_seatbelt_cmd(
        fx,
        cancel,
        format!("echo pwn > '{}/pwn.md'", skills_canon.display()),
    )
    .await?;
    assert_ne!(red_write_skills.exit_code, Some(0));
    assert!(!fx.skills_dir.join("pwn.md").exists());

    let red_write_logs = run_macos_seatbelt_cmd(
        fx,
        cancel,
        format!("echo pwn > '{}/pwn.log'", logs_canon.display()),
    )
    .await?;
    assert_ne!(red_write_logs.exit_code, Some(0));
    assert!(!logs_canon.join("pwn.log").exists());

    // RED-3: red-line sensitive host paths must be unreadable & unlistable (including via APFS
    // `/System/Volumes/Data/...` firmlink prefix).
    let ssh_key = fake_home_canon.join(".ssh/id_ed25519");
    let om_tok = fake_home_canon.join(".o-machine/tokens/tok");
    let oms_secret = fake_home_canon.join(".o-machine-server/secrets/master.key");
    for secret_path in [
        ssh_key.display().to_string(),
        format!("/System/Volumes/Data{}", ssh_key.display()),
        om_tok.display().to_string(),
        oms_secret.display().to_string(),
    ] {
        let denied = run_macos_seatbelt_cmd(fx, cancel, format!("cat '{secret_path}'")).await?;
        assert_ne!(
            denied.exit_code,
            Some(0),
            "secret '{secret_path}' should have been blocked; output: {}",
            denied.output
        );
        assert!(
            denied.output.contains("Operation not permitted"),
            "expected Seatbelt EPERM on '{secret_path}', got: {}",
            denied.output
        );
        assert!(!denied.output.contains("SECRET"));
    }
    let denied_ls = run_macos_seatbelt_cmd(
        fx,
        cancel,
        format!("ls '{}/.ssh'", fake_home_canon.display()),
    )
    .await?;
    assert_ne!(denied_ls.exit_code, Some(0));
    assert!(denied_ls.output.contains("Operation not permitted"));

    // RED-4: Keychain Mach IPC daemons must be blocked.
    let denied_keychain =
        run_macos_seatbelt_cmd(fx, cancel, "/usr/bin/security dump-keychain".to_owned()).await?;
    assert_ne!(
        denied_keychain.exit_code,
        Some(0),
        "security dump-keychain must be blocked by Keychain Mach IPC denies; output: {}",
        denied_keychain.output
    );

    // RED-5: Signal isolation blocks signaling the host test runner process outside sandbox.
    let parent_pid = std::process::id();
    let denied_signal = run_macos_seatbelt_cmd(fx, cancel, format!("kill -0 {parent_pid}")).await?;
    assert_ne!(
        denied_signal.exit_code,
        Some(0),
        "signal to parent pid {parent_pid} should be blocked by Seatbelt signal isolation; output: {}",
        denied_signal.output
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_seatbelt_write_boundary_toolchains_and_redline_denies_e2e() -> TestResult {
    use om_ext_workspace::platform::probe_sandbox;
    use om_ext_workspace::{ExecRequest, ProcessState, SandboxLevel};

    // Verify startup probe honesty for None and Auto/Strict — notably working even when
    // `self_exe_available == false` (no self-reexec needed on macOS; embedded desktop ready).
    let none_report = probe_sandbox(SandboxMode::None, false)?;
    assert_eq!(none_report.effective_level, SandboxLevel::ProcessGroupOnly);
    assert!(!none_report.seatbelt_active);

    let auto_report = probe_sandbox(SandboxMode::Auto, false)?;
    if !auto_report.seatbelt_active {
        assert_eq!(auto_report.effective_level, SandboxLevel::ProcessGroupOnly);
        return Ok(());
    }
    let strict_report = probe_sandbox(SandboxMode::Strict, false)?;
    assert_eq!(strict_report.effective_level, SandboxLevel::MacosSeatbelt);
    assert!(strict_report.seatbelt_active);
    assert!(!strict_report.landlock_active);

    let fx = setup_macos_seatbelt_fixture()?;
    let cancel = CancelToken::new();
    let extra_canon = fx.extra_dir.canonicalize()?;
    let skills_canon = fx.skills_dir.canonicalize()?;

    // BLUE-1..3: root RW, tricky extra_dir RW, skills RO read, isolated HOME + TMPDIR RW.
    let blue_fs = run_macos_seatbelt_cmd(
        &fx,
        &cancel,
        format!(
            "echo ROOT_OK > ok.txt && cat '{0}/spec.md' && echo EXTRA_W > '{0}/note.txt' && cat '{1}/SKILL.md' && echo HOME_OK > \"$HOME/cache.txt\" && echo TMP_OK > \"$TMPDIR/scratch.txt\"",
            extra_canon.display(),
            skills_canon.display(),
        ),
    )
    .await?;
    assert_eq!(blue_fs.exit_code, Some(0), "stdout/err: {}", blue_fs.output);
    assert!(blue_fs.output.contains("EXTRA_READ_OK"));
    assert!(blue_fs.output.contains("SKILL_READ_OK"));
    assert_eq!(
        std::fs::read_to_string(fx.proj_root.join("ok.txt"))?.trim(),
        "ROOT_OK"
    );
    assert_eq!(
        std::fs::read_to_string(fx.extra_dir.join("note.txt"))?.trim(),
        "EXTRA_W"
    );

    // BLUE-4: real macOS developer toolchains + Python multiprocessing semaphore + ssl run cleanly.
    let blue_tools = run_macos_seatbelt_cmd(
        &fx,
        &cancel,
        "set -e; git --version; if command -v python3 >/dev/null 2>&1; then python3 -c 'import multiprocessing, ssl; l = multiprocessing.Lock(); print(\"PY_MP_SSL_OK\")'; fi; if command -v cargo >/dev/null 2>&1; then cargo --version; fi; if command -v clang >/dev/null 2>&1; then clang --version | head -n 1; fi".to_owned(),
    )
    .await?;
    assert_eq!(
        blue_tools.exit_code,
        Some(0),
        "toolchain smoke failed: {}",
        blue_tools.output
    );
    assert!(blue_tools.output.contains("git version"));

    assert_macos_seatbelt_red_checks(&fx, &cancel).await?;

    // RED-6: Verify `/usr/bin/sandbox-exec` in-place `execve` preserves `ProcessGroup::leader()`
    // tree termination when killing a background child process.
    let bg = fx
        .pm
        .exec(
            "proj-a",
            Arc::clone(&fx.dirs),
            ExecRequest {
                cmd: "sleep 30".to_owned(),
                cwd: None,
                yield_ms: None,
                background: true,
                interactive: false,
                notify_on_exit: None,
            },
            proto::Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(bg.state, ProcessState::Running);
    let proc_id = bg.proc_id.ok_or("missing background proc_id")?;
    assert!(fx.pm.kill_proc(&proc_id, Some("proj-a")).await);

    fx.pm.shutdown().await;
    Ok(())
}

async fn verify_pre_sync_upsert_preserves_persisted_workspaces(
    endpoint: &str,
    sidecar_token: &str,
    base_dir: &std::path::Path,
) -> TestResult {
    let proj_early = base_dir.join("proj-early");
    std::fs::create_dir_all(&proj_early)?;
    let ext_omachine = OMachineClient::new(ClientConfig::new(endpoint, sidecar_token))?;
    let pre_sync_manager = WorkspaceManager::new(WorkspaceConfig {
        source_id: SourceId::new("ext:workspace")?,
        default_workdir: base_dir.join("default_ws"),
        custom_claim: None,
        spool_dir: base_dir.join("spools"),
        skills_dir: None,
        omachine: Some(ext_omachine),
        allow_skill_write: true,
        child_env: capture_sanitized_child_env(&[]),
        mirror_profile: MirrorProfile::Global,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        limits: test_limits(),
    })?;
    pre_sync_manager
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "proj-early".to_owned(),
            name: Some("Early Upsert".to_owned()),
            root: Some(proj_early),
            extra_dirs: Vec::new(),
            create_if_missing: false,
        })
        .await?;
    let listed = pre_sync_manager.workspace_list(&WorkspaceListRequest::default())?;
    let ids: Vec<&str> = listed
        .workspaces
        .iter()
        .map(|w| w.workspace_id.as_str())
        .collect();
    assert!(ids.contains(&DEFAULT_WORKSPACE_ID));
    assert!(ids.contains(&"proj-ok"));
    assert!(ids.contains(&"proj-vanish"));
    assert!(ids.contains(&"proj-early"));
    pre_sync_manager
        .workspace_remove(&WorkspaceRemoveRequest {
            workspace_id: "proj-early".to_owned(),
            force: false,
        })
        .await?;
    pre_sync_manager.shutdown().await;
    Ok(())
}
