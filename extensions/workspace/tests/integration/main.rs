// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real-subprocess and live loopback `GatewayServer` + `WS /v1/extension` integration tests for
//! `om-ext-workspace`:
//! - Instant return on fast commands (never waiting out `yield_ms`)
//! - Automatic background handoff, incremental `proc` cursor reads, and graceful tree kill
//! - Pipe-FD-leak immunity when grandchildren inherit stdout/stderr
//! - Bounded RAM/disk output flood handling without pipe deadlocks
//! - Interactive `stdin` writes + `eof`
//! - Cooperative `CancelToken` tree termination
//! - FIFO and symlink escape rejection without blocking
//! - Full Bot E2E over live `ExtensionPlane` & `/v1/blobs` (`pull_blob` -> `exec` -> `push_blob`
//!   with `infer` PNG detection + multimodal `Part::Blob`) and `workspace.{status,procs,kill}` RPCs.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_workspace::env::capture_sanitized_child_env;
use om_ext_workspace::{
    ExecRequest, ProcRequest, ProcessManager, ProcessState, SandboxMode,
    WORKSPACE_CONTROL_NAMESPACE, WorkspaceConfig, WorkspaceControlClient as _, WorkspaceDir,
    WorkspaceError, WorkspaceLimits, WorkspaceManager, WorkspaceMount,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, Source};
use proto::wire::{EXTENSION_PROTOCOL_VERSION, ExtensionRegistration};
use proto::{BlobId, PlaneAccess, SourceId};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use serde_json::{Value, json};
use storage::StorageBundle;
use tempfile::tempdir;
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn Error>>;

/// Minimal valid 1×1 PNG payload so `infer::get` identifies `"image/png"` deterministically.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn make_local_manager(
    root: &std::path::Path,
    limits: WorkspaceLimits,
) -> Result<ProcessManager, Box<dyn Error>> {
    let ws = root.join("workspace");
    let spool = root.join("spools");
    let dir = Arc::new(WorkspaceDir::open(&ws)?);
    Ok(ProcessManager::new(
        "ws".to_owned(),
        dir,
        spool,
        capture_sanitized_child_env(&[]),
        SandboxMode::None,
        None,
        limits,
    ))
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn fast_exec_returns_immediately_without_waiting_yield_ms() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), WorkspaceLimits::default())?;
    let cancel = CancelToken::new();

    let started = Instant::now();
    let res = pm
        .exec(
            ExecRequest {
                cmd: "echo hello-workspace".to_owned(),
                cwd: None,
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
            },
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.status, "exited");
    assert_eq!(res.exit_code, Some(0));
    assert_eq!(res.output.trim(), "hello-workspace");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "fast command must return immediately without stalling for yield_ms (took {:?})",
        started.elapsed()
    );

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn long_exec_auto_backgrounds_reads_incrementally_and_kills_tree() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), WorkspaceLimits::default())?;
    let cancel = CancelToken::new();

    let res = pm
        .exec(
            ExecRequest {
                cmd: "echo phase-1; sleep 0.35; echo phase-2; sleep 60".to_owned(),
                cwd: None,
                yield_ms: Some(150),
                background: false,
                interactive: false,
            },
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.status, "running");
    assert_eq!(res.handoff_reason.as_deref(), Some("yield_timeout"));
    let proc_id = res
        .proc_id
        .ok_or("expected proc_id on background handoff")?;
    assert!(res.output.contains("phase-1"));

    let listed = pm.list_procs();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].proc_id, proc_id);
    assert_eq!(listed[0].state, ProcessState::Running);

    // Wait cleanly for phase-2 without busy polling; incremental output must NOT repeat phase-1.
    let mut saw_phase2 = false;
    for _ in 0..10 {
        let poll = pm
            .inspect_or_control(
                ProcRequest {
                    id: Some(proc_id.clone()),
                    wait_ms: Some(500),
                    ..ProcRequest::default()
                },
                &cancel,
            )
            .await?;
        assert!(!poll.output.contains("phase-1"));
        if poll.output.contains("phase-2") {
            saw_phase2 = true;
            break;
        }
    }
    assert!(saw_phase2, "expected incremental phase-2 output");

    // Terminate the background process tree cleanly.
    let killed = pm
        .inspect_or_control(
            ProcRequest {
                id: Some(proc_id.clone()),
                kill: true,
                ..ProcRequest::default()
            },
            &cancel,
        )
        .await?;
    assert_eq!(killed.state, ProcessState::Killed);

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn sync_exec_does_not_hang_on_grandchild_inheriting_stdout_and_cleans_up() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), WorkspaceLimits::default())?;
    let cancel = CancelToken::new();

    let started = Instant::now();
    let res = pm
        .exec(
            ExecRequest {
                cmd: "sleep 60 & echo $! > grandchild.pid; echo done".to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
            },
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.status, "exited");
    assert_eq!(res.exit_code, Some(0));
    assert!(res.output.contains("done"));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "grandchild inheriting stdout FD must never hang sync exec (took {:?})",
        started.elapsed()
    );

    let pid_text = std::fs::read_to_string(tmp.path().join("workspace/grandchild.pid"))?;
    let grandchild_pid: u32 = pid_text.trim().parse()?;
    // Give the OS kernel a brief beat to finish reaping the killed process group.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !is_pid_alive(grandchild_pid),
        "orphaned grandchild PID {grandchild_pid} should be reaped when sync exec finishes"
    );

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn output_flood_stays_bounded_and_never_deadlocks_child() -> TestResult {
    let tmp = tempdir()?;
    let limits = WorkspaceLimits {
        ram_ring_bytes: 8 * 1024,
        inline_output_bytes: 2 * 1024,
        max_spool_file_bytes: 16 * 1024,
        ..WorkspaceLimits::default()
    };
    let pm = make_local_manager(tmp.path(), limits)?;
    let cancel = CancelToken::new();

    // Generate ~400 KiB of continuous stdout (far larger than both 64 KiB OS pipe buffer and caps).
    let cmd = "i=0; while [ $i -lt 5000 ]; do echo 'flood-line-0123456789-abcdefghijklmnopqrstuvwxyz-0123456789'; i=$((i+1)); done";
    let res = pm
        .exec(
            ExecRequest {
                cmd: cmd.to_owned(),
                cwd: None,
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
            },
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.status, "exited");
    assert_eq!(res.exit_code, Some(0));
    assert!(res.truncated_bytes > 0);
    assert!(res.dropped_bytes > 0);
    assert!(res.output.len() <= 2 * 1024 + 128);
    assert!(res.log_path.is_some());

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_stdin_and_eof_work_cleanly() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), WorkspaceLimits::default())?;
    let cancel = CancelToken::new();

    let started = pm
        .exec(
            ExecRequest {
                cmd: "cat".to_owned(),
                cwd: None,
                yield_ms: None,
                background: true,
                interactive: true,
            },
            &cancel,
            None,
        )
        .await?;
    assert_eq!(started.status, "running");
    let proc_id = started.proc_id.ok_or("expected proc_id")?;

    let mut collected = String::new();
    let first = pm
        .inspect_or_control(
            ProcRequest {
                id: Some(proc_id.clone()),
                input: Some("hello-from-stdin\n".to_owned()),
                eof: true,
                wait_ms: Some(2_000),
                kill: false,
            },
            &cancel,
        )
        .await?;
    collected.push_str(&first.output);
    assert!(!first.stdin_open);

    if first.state == ProcessState::Running {
        let second = pm
            .inspect_or_control(
                ProcRequest {
                    id: Some(proc_id.clone()),
                    wait_ms: Some(2_000),
                    ..ProcRequest::default()
                },
                &cancel,
            )
            .await?;
        collected.push_str(&second.output);
        assert_eq!(second.state, ProcessState::Exited);
        assert_eq!(second.exit_code, Some(0));
    } else {
        assert_eq!(first.state, ProcessState::Exited);
        assert_eq!(first.exit_code, Some(0));
    }

    assert!(collected.contains("hello-from-stdin"));
    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_sync_exec_terminates_process_tree() -> TestResult {
    let tmp = tempdir()?;
    let pm = Arc::new(make_local_manager(tmp.path(), WorkspaceLimits::default())?);
    let cancel = CancelToken::new();

    let pm_bg = Arc::clone(&pm);
    let cancel_bg = cancel.clone();
    let handle = tokio::spawn(async move {
        pm_bg
            .exec(
                ExecRequest {
                    cmd: "sleep 60 & echo $! > cancel.pid; wait".to_owned(),
                    cwd: None,
                    yield_ms: Some(15_000),
                    background: false,
                    interactive: false,
                },
                &cancel_bg,
                None,
            )
            .await
    });

    // Wait until child has written cancel.pid before cancelling.
    let pid_file = tmp.path().join("workspace/cancel.pid");
    for _ in 0..40 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(pid_file.exists(), "cancel.pid should have been written");
    let pid: u32 = std::fs::read_to_string(&pid_file)?.trim().parse()?;

    cancel.cancel();
    let outcome = handle.await?;
    assert!(matches!(outcome, Err(WorkspaceError::Cancelled)));

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !is_pid_alive(pid),
        "grandchild PID {pid} must be terminated on sync exec cancellation"
    );

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn fifo_and_symlink_escape_are_rejected_without_blocking() -> TestResult {
    let tmp = tempdir()?;
    let ws = tmp.path().join("workspace");
    let dir = WorkspaceDir::open(&ws)?;

    let outside = tmp.path().join("outside_secret.txt");
    std::fs::write(&outside, b"do-not-leak")?;
    std::os::unix::fs::symlink(&outside, ws.join("escape.txt"))?;

    let mkfifo_ok = std::process::Command::new("mkfifo")
        .arg(ws.join("trap.fifo"))
        .status()?
        .success();
    assert!(mkfifo_ok, "mkfifo should succeed on Unix");

    let started = Instant::now();
    let fifo_err = dir.read_regular_file("trap.fifo", 0);
    assert!(matches!(fifo_err, Err(WorkspaceError::PathViolation(_))));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "reading a FIFO must fail immediately without blocking"
    );

    let sym_err = dir.read_regular_file("escape.txt", 0);
    assert!(sym_err.is_err(), "symlink escape must be rejected");
    Ok(())
}

struct ScriptedOracle {
    turns: RwLock<VecDeque<Vec<CapabilityCall>>>,
}

impl ScriptedOracle {
    fn new(turns: Vec<Vec<CapabilityCall>>) -> Self {
        Self {
            turns: RwLock::new(turns.into()),
        }
    }
}

fn mock_usage() -> Usage {
    Usage {
        model: "mock/default".to_owned(),
        vendor: "mock".to_owned(),
        input_tokens: 10,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 10,
        reasoning_tokens: 0,
        cost_usd: None,
        ttft_ms: None,
        latency_ms: 1,
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("mock/default")]
    }

    async fn infer(
        &self,
        _req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let next = self
            .turns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or_default();
        if next.is_empty() {
            on_delta(InferDelta::Text("workspace pipeline complete"));
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text("workspace pipeline complete")],
                    calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                usage: mock_usage(),
                finish_reason: FinishReason::Stop,
            });
        }
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: Vec::new(),
                calls: next,
                reasoning: Vec::new(),
            },
            usage: mock_usage(),
            finish_reason: FinishReason::ToolCalls,
        })
    }
}

#[cfg(unix)]
struct SidecarE2eHarness {
    kernel: Arc<Kernel>,
    bundle: StorageBundle,
    admin: OMachineClient,
    manager: Arc<WorkspaceManager>,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

#[cfg(unix)]
impl SidecarE2eHarness {
    async fn start(
        root: &std::path::Path,
        oracle: Arc<dyn Oracle>,
        bundle: StorageBundle,
    ) -> Result<Self, Box<dyn Error>> {
        let ws_a = root.join("work_a");
        let ws_b = root.join("work_b");
        let spool_dir = root.join("spools");
        std::fs::create_dir_all(&ws_a)?;
        std::fs::create_dir_all(&ws_b)?;
        std::fs::write(ws_a.join("seed.png"), TINY_PNG)?;

        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            bundle.clone().into_kernel_deps(oracle),
        ));

        let admin_token = "tok_admin_ws_e2e";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let sidecar_source = SourceId::new("node:cloud")?;
        let sidecar_token = "tok_sidecar_cloud_ws";
        kernel.gateway().set_memory_token(
            sidecar_token,
            TokenPolicy {
                source_id: sidecar_source.clone(),
                label: Some("cloud-sidecar".to_owned()),
                planes: PlaneAccess {
                    data: false,
                    control: false,
                    extension: true,
                },
                extension: None,
            },
        )?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let server_handle = server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

        let admin = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;
        let sidecar_client = OMachineClient::new(ClientConfig::new(&endpoint, sidecar_token))?;

        let manager = Arc::new(WorkspaceManager::new(WorkspaceConfig {
            mounts: vec![
                WorkspaceMount::new("work_a", &ws_a, Some("Primary sandbox A".to_owned()))?,
                WorkspaceMount::new("work_b", &ws_b, Some("Secondary sandbox B".to_owned()))?,
            ],
            spool_dir,
            child_env: capture_sanitized_child_env(&[]),
            sandbox_mode: SandboxMode::Auto,
            self_exe: None,
            limits: WorkspaceLimits::default(),
        })?);

        let registration = ExtensionRegistration {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            source: Source::new(sidecar_source.clone(), "extension"),
            capability_groups: manager.capability_groups(),
            hooks: Vec::new(),
            observe: None,
            control_namespaces: vec![WORKSPACE_CONTROL_NAMESPACE.to_owned()],
        };
        let ext_client = ExtensionClient::connect(sidecar_client, registration);
        let ext_shutdown = CancelToken::new();
        let ext_shutdown_bg = ext_shutdown.clone();
        let mgr_bg = Arc::clone(&manager);
        let ext_task = tokio::spawn(async move {
            ext_client.run(mgr_bg, ext_shutdown_bg).await;
        });

        for _ in 0..80 {
            if kernel
                .gateway()
                .extension_session_epoch(&sidecar_source)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            kernel
                .gateway()
                .extension_session_epoch(&sidecar_source)
                .is_some(),
            "sidecar must register on WS /v1/extension"
        );

        Ok(Self {
            kernel,
            bundle,
            admin,
            manager,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    async fn wait_bot_idle(
        &self,
        bot_id: &proto::BotId,
    ) -> Result<Vec<proto::event::Event>, Box<dyn Error>> {
        for _ in 0..160 {
            let events_now = self
                .bundle
                .events
                .list_since(Timeline::Bot(bot_id.as_str()), 0, 100)
                .await?;
            let saw_final_turn = events_now
                .iter()
                .any(|e| matches!(&e.kind, EventKind::Assistant(t) if t.calls.is_empty()));
            if saw_final_turn
                && let Some(rec) = self.kernel.bots().get(bot_id).await?
                && rec.status == BotStatus::Idle
            {
                return Ok(events_now);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err("bot did not finish workspace pipeline in time".into())
    }

    async fn shutdown(self) {
        self.ext_shutdown.cancel();
        let _ = self.ext_task.await;
        self.manager.shutdown().await;
        self.server.shutdown();
        let _ = self.server_task.await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn extension_plane_e2e_multi_mount_blob_pipeline_and_control_rpcs() -> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();
    let input_blob_id = bundle
        .blobs
        .put(BlobData::new(
            "text/csv",
            Some("input.csv".to_owned()),
            Bytes::from_static(b"name,score\nalice,95\nbob,88\n"),
        ))
        .await?;

    let sidecar_source = SourceId::new("node:cloud")?;
    let pull_a = encode_remote_capability_name(&sidecar_source, "work_a", "pull_blob");
    let exec_a = encode_remote_capability_name(&sidecar_source, "work_a", "exec");
    let push_a = encode_remote_capability_name(&sidecar_source, "work_a", "push_blob");
    let exec_b = encode_remote_capability_name(&sidecar_source, "work_b", "exec");
    assert_eq!(exec_a, "node_cloud_work_a__exec");

    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![CapabilityCall {
            call_id: "c1".to_owned(),
            name: pull_a.clone(),
            args: json!({
                "blob_id": input_blob_id.to_string(),
                "path": "data/input.csv"
            }),
        }],
        vec![CapabilityCall {
            call_id: "c2".to_owned(),
            name: exec_a.clone(),
            args: json!({
                "cmd": "wc -l < data/input.csv > data/count.txt && cp seed.png data/chart.png && cat data/count.txt"
            }),
        }],
        vec![CapabilityCall {
            call_id: "c3".to_owned(),
            name: push_a.clone(),
            args: json!({ "path": "data/chart.png" }),
        }],
        vec![CapabilityCall {
            call_id: "c4".to_owned(),
            name: exec_b.clone(),
            args: json!({ "cmd": "sleep 60", "background": true }),
        }],
    ]));

    let h = SidecarE2eHarness::start(tmp.path(), oracle, bundle).await?;

    let bot_tools: Vec<String> = h
        .kernel
        .capabilities()
        .bot_capabilities()
        .iter()
        .map(|s| s.name.clone())
        .collect();
    for expected in [
        "node_cloud_work_a__exec",
        "node_cloud_work_a__proc",
        "node_cloud_work_a__pull_blob",
        "node_cloud_work_a__push_blob",
        "node_cloud_work_b__exec",
        "node_cloud_work_b__push_blob",
    ] {
        assert!(
            bot_tools.contains(&expected.to_owned()),
            "missing {expected} (available: {bot_tools:?})"
        );
    }

    let status = h.admin.workspace_status().await?;
    assert_eq!(status.mounts.len(), 2);
    assert_eq!(status.running_procs, 0);

    let bot = h
        .kernel
        .bots()
        .spawn(
            "ws-tester".to_owned(),
            "Process CSV and upload chart.png".to_owned(),
            None,
            Some(vec![Part::text("Run the workspace pipeline now.")]),
        )
        .await?;
    let events = h.wait_bot_idle(&bot.id).await?;
    let (uploaded_id, saw_attached_png) = assert_pipeline_results(&events)?;
    assert!(
        saw_attached_png,
        "push_blob should attach multimodal Part::Blob for PNG"
    );
    let stored = h.bundle.blobs.get(&uploaded_id).await?;
    assert_eq!(stored.bytes.as_ref(), TINY_PNG);

    let procs_live = h.admin.workspace_procs(Some("work_b")).await?;
    let running_proc = procs_live
        .procs
        .iter()
        .find(|p| p.state == ProcessState::Running)
        .ok_or("expected running background process on work_b")?;
    let kill_report = h
        .admin
        .workspace_kill(Some("work_b"), Some(&running_proc.proc_id), false)
        .await?;
    assert_eq!(kill_report.killed, vec![running_proc.proc_id.clone()]);
    assert_eq!(h.admin.workspace_status().await?.running_procs, 0);

    h.shutdown().await;
    Ok(())
}

#[cfg(unix)]
fn assert_pipeline_results(
    events: &[proto::event::Event],
) -> Result<(BlobId, bool), Box<dyn Error>> {
    let mut uploaded_blob: Option<BlobId> = None;
    let mut saw_attached_png = false;
    for ev in events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = &ev.kind
        {
            assert!(!is_error, "capability call '{call_id}' failed: {parts:?}");
            if call_id == "c3" {
                for p in parts {
                    match p {
                        Part::Text { text } => {
                            let val: Value = serde_json::from_str(text)?;
                            if let Some(id_str) = val.get("blob_id").and_then(Value::as_str) {
                                uploaded_blob = Some(BlobId::new(id_str)?);
                            }
                            assert_eq!(val.get("mime").and_then(Value::as_str), Some("image/png"));
                        }
                        Part::Blob { id, mime, .. } => {
                            assert_eq!(mime, "image/png");
                            saw_attached_png = true;
                            uploaded_blob = Some(id.clone());
                        }
                        Part::Data { .. } => {}
                    }
                }
            }
        }
    }
    Ok((
        uploaded_blob.ok_or("expected uploaded blob_id")?,
        saw_attached_png,
    ))
}
