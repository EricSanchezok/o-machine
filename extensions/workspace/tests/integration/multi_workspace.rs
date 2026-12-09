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
            tokio::time::timeout(Duration::from_millis(500), sig_sub.recv()).await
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
    let pwd_other = bot_other
        .call_text(exec_cap, json!({ "cmd": "pwd" }))
        .await?;
    assert!(pwd_other.contains(&default_canon));
    assert!(
        oracle
            .take_captured()
            .iter()
            .all(|c| !c.items_text.contains("<workspace_context"))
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

    for _ in 0..400 {
        if kernel
            .gateway()
            .extension_session_epoch(&sidecar_source)
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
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
                },
                proto::Actor::Foreground,
                cancel,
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
