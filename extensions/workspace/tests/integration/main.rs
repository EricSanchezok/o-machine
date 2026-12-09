// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real-subprocess and live loopback `GatewayServer` + `WS /v1/extension` integration tests for
//! `om-ext-workspace`:
//! - Instant return on fast commands (never waiting out `yield_ms`)
//! - Automatic background handoff, instant unread `proc(wait_ms)`, and graceful tree kill
//! - Pipe-FD-leak immunity when grandchildren inherit stdout/stderr
//! - Bounded RAM/disk output flood handling without pipe deadlocks
//! - Interactive newline-free prompts, `stdin` writes, and `eof`
//! - Cooperative `CancelToken` tree termination and `pull_blob`/`push_blob` cancellation
//! - FIFO and symlink escape rejection without blocking
//! - Already-exited process `kill_proc` accuracy
//! - Full Bot E2E over live `ExtensionPlane` & `/v1/blobs` (`pull_blob` -> `exec` -> `push_blob`
//!   with `infer` PNG detection + multimodal `Part::Blob`), multi-Bot `Actor` ownership attribution,
//!   `BotStatus::Idle` persistence vs `BotStatus::Closed` automatic reaping, and `workspace.*` RPCs.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gateway::{GatewayServer, ServerConfig};
use kernel::bot::BotSender;
use kernel::capability::Caller;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_workspace::env::capture_sanitized_child_env;
use om_ext_workspace::{
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, ExecRequest, MirrorProfile, ProcRequest, ProcessManager,
    ProcessManagerConfig, ProcessState, PullBlobRequest, PushBlobRequest, SandboxMode,
    TOOL_DELETE_SKILL, TOOL_INSTALL_SKILL, WorkspaceConfig, WorkspaceControlClient, WorkspaceDir,
    WorkspaceError, WorkspaceKillRequest, WorkspaceLimits, WorkspaceManager, WorkspaceMount,
    WorkspaceProcsRequest, pull_blob, push_blob,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, Priority, Source};
use proto::signal::{SignalFilter, SignalTopic};
use proto::skill::{SkillPutFile, SkillPutRequest};
use proto::wire::ExtensionRegistration;
use proto::{
    Actor, BlobId, BotId, ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind,
};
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

fn test_limits() -> WorkspaceLimits {
    WorkspaceLimits {
        kill_grace_ms: 100,
        pipe_drain_grace_ms: 30,
        ..WorkspaceLimits::default()
    }
}

fn make_local_manager(
    root: &std::path::Path,
    limits: WorkspaceLimits,
) -> Result<ProcessManager, Box<dyn Error>> {
    let ws = root.join("workspace");
    let spool_dir = root.join("spools");
    let workspace_dir = Arc::new(WorkspaceDir::open(&ws)?);
    Ok(ProcessManager::new(ProcessManagerConfig {
        group: "ws".to_owned(),
        workspace_dir,
        spool_dir,
        skills_dir: None,
        child_env: capture_sanitized_child_env(&[]),
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        limits,
    }))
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

#[cfg(unix)]
async fn wait_pid_dead(pid: u32) -> bool {
    for _ in 0..400 {
        if !is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    !is_pid_alive(pid)
}

#[tokio::test]
async fn fast_exec_returns_immediately_and_exited_kill_returns_false() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), test_limits())?;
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
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Exited);
    assert_eq!(res.cwd, ".");
    assert_eq!(res.exit_code, Some(0));
    assert_eq!(res.output.trim(), "hello-workspace");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "fast command must return immediately without stalling for yield_ms (took {:?})",
        started.elapsed()
    );

    std::fs::create_dir_all(tmp.path().join("workspace/nested"))?;
    let sub_res = pm
        .exec(
            ExecRequest {
                cmd: "echo in-nested".to_owned(),
                cwd: Some("nested".to_owned()),
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;
    assert_eq!(sub_res.state, ProcessState::Exited);
    assert_eq!(sub_res.cwd, "nested");
    assert_eq!(sub_res.output.trim(), "in-nested");

    // Already-exited process must NOT be reported as newly killed.
    let listed = pm.list_procs(None);
    assert_eq!(listed.len(), 2);
    assert!(!pm.kill_proc(&listed[0].proc_id).await);

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn long_exec_auto_backgrounds_returns_buffered_unread_immediately_and_kills_tree()
-> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();

    let res = pm
        .exec(
            ExecRequest {
                cmd: "echo phase-1; sleep 0.06; echo phase-2; touch phase2.ready; sleep 60"
                    .to_owned(),
                cwd: None,
                yield_ms: Some(30),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Running);
    assert_eq!(res.handoff_reason.as_deref(), Some("yield_timeout"));
    let proc_id = res
        .proc_id
        .ok_or("expected proc_id on background handoff")?;
    assert!(res.output.contains("phase-1"));

    // Wait until phase-2 has been emitted into the unread ring buffer BEFORE calling `proc(wait_ms=5000)`.
    let phase2_marker = tmp.path().join("workspace/phase2.ready");
    for _ in 0..400 {
        if phase2_marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(phase2_marker.exists(), "phase2.ready marker should exist");
    tokio::time::sleep(Duration::from_millis(10)).await;
    let poll_start = Instant::now();
    let poll = pm
        .proc(
            ProcRequest {
                id: Some(proc_id.clone()),
                wait_ms: Some(5_000),
                ..ProcRequest::default()
            },
            &cancel,
        )
        .await?;
    assert!(
        poll_start.elapsed() < Duration::from_millis(500),
        "proc(wait_ms=5000) must return immediately when unread output is buffered (took {:?})",
        poll_start.elapsed()
    );
    assert!(!poll.output.contains("phase-1"));
    assert!(poll.output.contains("phase-2"));

    let killed = pm
        .proc(
            ProcRequest {
                id: Some(proc_id),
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
    let pm = make_local_manager(tmp.path(), test_limits())?;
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
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Exited);
    assert_eq!(res.exit_code, Some(0));
    assert!(res.output.contains("done"));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "grandchild inheriting stdout FD must never hang sync exec (took {:?})",
        started.elapsed()
    );

    let pid_text = std::fs::read_to_string(tmp.path().join("workspace/grandchild.pid"))?;
    let grandchild_pid: u32 = pid_text.trim().parse()?;
    assert!(
        wait_pid_dead(grandchild_pid).await,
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
        ..test_limits()
    };
    let pm = make_local_manager(tmp.path(), limits)?;
    let cancel = CancelToken::new();

    let cmd = "awk 'BEGIN{for(i=0;i<2000;i++) print \"flood-line-0123456789-abcdefghijklmnopqrstuvwxyz-0123456789\"}'";
    let res = pm
        .exec(
            ExecRequest {
                cmd: cmd.to_owned(),
                cwd: None,
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Exited);
    assert_eq!(res.exit_code, Some(0));
    assert!(res.truncated_bytes > 0);
    assert!(res.dropped_bytes > 0);
    assert!(res.output.len() <= 2 * 1024 + 128);
    assert!(res.spool_path.is_some());

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_newline_free_prompt_stdin_and_eof_work_cleanly() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();

    // Prints a prompt WITHOUT trailing newline, blocks reading one line from stdin, echoes reply.
    let started = pm
        .exec(
            ExecRequest {
                cmd: "printf 'PROMPT> '; read line; echo \"GOT:$line\"".to_owned(),
                cwd: None,
                yield_ms: Some(150),
                background: false,
                interactive: true,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;
    assert_eq!(started.state, ProcessState::Running);
    let proc_id = started.proc_id.ok_or("expected proc_id")?;
    assert!(
        started.output.contains("PROMPT> "),
        "newline-free interactive prompt must surface via CR idle flush (got {:?})",
        started.output
    );

    let mut collected = String::new();
    let first = pm
        .proc(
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
            .proc(
                ProcRequest {
                    id: Some(proc_id),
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

    assert!(
        collected.contains("GOT:hello-from-stdin"),
        "expected reply in {collected:?}"
    );
    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_sync_exec_terminates_process_tree() -> TestResult {
    let tmp = tempdir()?;
    let pm = Arc::new(make_local_manager(tmp.path(), test_limits())?);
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
                Actor::Foreground,
                &cancel_bg,
                None,
            )
            .await
    });

    let pid_file = tmp.path().join("workspace/cancel.pid");
    for _ in 0..200 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(pid_file.exists(), "cancel.pid should have been written");
    let pid: u32 = std::fs::read_to_string(&pid_file)?.trim().parse()?;

    cancel.cancel();
    let outcome = handle.await?;
    assert!(matches!(outcome, Err(WorkspaceError::Cancelled)));

    assert!(
        wait_pid_dead(pid).await,
        "grandchild PID {pid} must be terminated on sync exec cancellation"
    );

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn fifo_and_cancelled_blob_ops_return_immediately() -> TestResult {
    let tmp = tempdir()?;
    let ws = tmp.path().join("workspace");
    let dir = Arc::new(WorkspaceDir::open(&ws)?);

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

    // Pre-cancelled CancelToken aborts both pull_blob and push_blob without touching the network.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let dummy_client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:9", "tok"))?;
    let pull_err = pull_blob(
        Arc::clone(&dir),
        &dummy_client,
        PullBlobRequest {
            blob_id: "blob_test".to_owned(),
            path: "out.bin".to_owned(),
            overwrite: false,
        },
        0,
        &cancelled,
    )
    .await;
    assert!(matches!(pull_err, Err(WorkspaceError::Cancelled)));

    let push_err = push_blob(
        Arc::clone(&dir),
        &dummy_client,
        PushBlobRequest {
            path: "out.bin".to_owned(),
            mime: None,
            name: None,
            attach: false,
        },
        0,
        &cancelled,
    )
    .await;
    assert!(matches!(push_err, Err(WorkspaceError::Cancelled)));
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

        let sidecar_ext_id = ExtensionId::new("workspace")?;
        let sidecar_source = sidecar_ext_id.source_id();
        let sidecar_token = "tok_sidecar_cloud_ws";
        let mut sidecar_perms = ExtensionPermissions::minimal(sidecar_ext_id);
        sidecar_perms.upcalls.insert(UpcallKind::Capability);
        sidecar_perms.upcalls.insert(UpcallKind::Control);
        sidecar_perms.upcalls.insert(UpcallKind::Signal);
        sidecar_perms
            .control_provide
            .insert(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned());
        sidecar_perms.syscalls.insert(SyscallScope::Storage);
        kernel.gateway().set_memory_token(
            sidecar_token,
            TokenPolicy::extension(sidecar_perms).with_label("cloud-sidecar"),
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
            skills_dir: None,
            omachine: None,
            allow_skill_write: false,
            child_env: capture_sanitized_child_env(&[]),
            mirror_profile: MirrorProfile::Global,
            sandbox_mode: SandboxMode::Auto,
            self_exe: None,
            reap_on_bot_close: true,
            control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
            limits: test_limits(),
        })?);

        let registration =
            ExtensionRegistration::new(Source::new(sidecar_source.clone(), "extension"))
                .with_capability_groups(manager.capability_groups())
                .with_signal_filter(SignalFilter::topics([SignalTopic::Bots]))
                .with_control_services(manager.control_services());
        let ext_client = ExtensionClient::connect(sidecar_client, registration);
        let ext_shutdown = CancelToken::new();
        let ext_shutdown_bg = ext_shutdown.clone();
        let mgr_bg = Arc::clone(&manager);
        let ext_task = tokio::spawn(async move {
            ext_client.run(mgr_bg, ext_shutdown_bg).await;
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
        bot_id: &BotId,
    ) -> Result<Vec<proto::event::Event>, Box<dyn Error>> {
        for _ in 0..800 {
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
            tokio::time::sleep(Duration::from_millis(5)).await;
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
async fn extension_plane_e2e_multi_mount_blob_pipeline_bot_ownership_and_close_reap() -> TestResult
{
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

    let sidecar_source = SourceId::new("ext:workspace")?;
    let pull_a = encode_remote_capability_name(&sidecar_source, "work_a", "pull_blob");
    let exec_a = encode_remote_capability_name(&sidecar_source, "work_a", "exec");
    let push_a = encode_remote_capability_name(&sidecar_source, "work_a", "push_blob");
    let exec_b = encode_remote_capability_name(&sidecar_source, "work_b", "exec");

    // Bot A runs 4 tool calls then finishes to `Idle`; Bot B runs 1 background sleep then finishes to `Idle`.
    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![CapabilityCall::new(
            "c1",
            pull_a,
            json!({
                "blob_id": input_blob_id.to_string(),
                "path": "data/input.csv"
            }),
        )],
        vec![CapabilityCall::new(
            "c2",
            exec_a,
            json!({
                "cmd": "wc -l < data/input.csv > data/count.txt && cp seed.png data/chart.png && cat data/count.txt"
            }),
        )],
        vec![CapabilityCall::new(
            "c3",
            push_a.clone(),
            json!({ "path": "data/chart.png" }),
        )],
        vec![CapabilityCall::new(
            "c3b",
            push_a,
            json!({ "path": "data/chart.png", "attach": true }),
        )],
        vec![CapabilityCall::new(
            "c4",
            exec_b.clone(),
            json!({ "cmd": "sleep 60", "background": true }),
        )],
        Vec::new(), // Bot A final turn -> BotStatus::Idle
        vec![CapabilityCall::new(
            "c5",
            exec_b,
            json!({ "cmd": "sleep 60", "background": true }),
        )],
        Vec::new(), // Bot B final turn -> BotStatus::Idle
    ]));

    let h = SidecarE2eHarness::start(tmp.path(), oracle, bundle).await?;

    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    let status = ws_ctrl.status().await?;
    assert_eq!(status.mounts.len(), 2);
    assert_eq!(status.running_procs, 0);

    let bot_a = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new(
                "ws-bot-a",
                "Process CSV and start background server A",
            )
            .with_parts(vec![Part::text("Run the workspace pipeline now.")]),
        )
        .await?;
    let events_a = h.wait_bot_idle(&bot_a.id).await?;
    let (uploaded_id, saw_default_attached_png, saw_explicit_attached_png) =
        assert_pipeline_results(&events_a)?;
    assert!(
        !saw_default_attached_png,
        "push_blob must default to attach=false even for PNG"
    );
    assert!(
        saw_explicit_attached_png,
        "push_blob with attach=true should attach multimodal Part::Blob for PNG"
    );
    assert_eq!(
        h.bundle.blobs.get(&uploaded_id).await?.bytes.as_ref(),
        TINY_PNG
    );

    // Crucial invariant: Bot A transitioned to `BotStatus::Idle` (task finished) -> its background
    // process MUST remain alive and carry unforgeable `owner == Actor::Bot { id: bot_a.id, .. }`.
    let procs_a = ws_ctrl
        .procs(&WorkspaceProcsRequest {
            group: Some("work_b".to_owned()),
            bot_id: Some(bot_a.id.clone()),
            state: None,
        })
        .await?;
    assert_eq!(procs_a.procs.len(), 1);
    assert_eq!(procs_a.procs[0].state, ProcessState::Running);
    assert_eq!(procs_a.procs[0].owner.bot_id(), Some(&bot_a.id));
    assert_eq!(procs_a.procs[0].owner.bot_name(), Some("ws-bot-a"));

    // Spawn Bot B and verify Idle persistence vs Closed automatic reaping + per-Bot kill.
    verify_bot_close_reaping(&h, &bot_a.id).await?;

    h.shutdown().await;
    Ok(())
}

#[cfg(unix)]
async fn verify_bot_close_reaping(h: &SidecarE2eHarness, primary_bot_id: &BotId) -> TestResult {
    let secondary_bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("ws-bot-b", "Start background server B")
                .with_parts(vec![Part::text("Start server B.")]),
        )
        .await?;
    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    let _ = h.wait_bot_idle(&secondary_bot.id).await?;
    assert_eq!(ws_ctrl.status().await?.running_procs, 2);

    // Archiving primary Bot via `close` (`BotStatus::Closed`) automatically reaps ONLY its running
    // process while keeping secondary Bot's running process intact.
    h.kernel.bots().close(primary_bot_id).await?;
    for _ in 0..400 {
        let report = ws_ctrl
            .procs(&WorkspaceProcsRequest {
                group: Some("work_b".to_owned()),
                bot_id: Some(primary_bot_id.clone()),
                state: None,
            })
            .await?;
        if report
            .procs
            .iter()
            .all(|p| p.state != ProcessState::Running)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let primary_after = ws_ctrl
        .procs(&WorkspaceProcsRequest {
            group: Some("work_b".to_owned()),
            bot_id: Some(primary_bot_id.clone()),
            state: None,
        })
        .await?;
    assert_eq!(primary_after.procs[0].state, ProcessState::Killed);

    let secondary_after = ws_ctrl
        .procs(&WorkspaceProcsRequest {
            group: Some("work_b".to_owned()),
            bot_id: Some(secondary_bot.id.clone()),
            state: None,
        })
        .await?;
    assert_eq!(secondary_after.procs.len(), 1);
    assert_eq!(secondary_after.procs[0].state, ProcessState::Running);

    // Explicit `workspace.kill` by `bot_id` cleanly terminates secondary Bot's running process.
    let kill_secondary = ws_ctrl
        .kill(&WorkspaceKillRequest {
            group: Some("work_b".to_owned()),
            proc_id: None,
            bot_id: Some(secondary_bot.id.clone()),
            all: false,
        })
        .await?;
    assert_eq!(kill_secondary.killed.len(), 1);
    assert_eq!(ws_ctrl.status().await?.running_procs, 0);
    Ok(())
}

#[cfg(unix)]
fn assert_pipeline_results(
    events: &[proto::event::Event],
) -> Result<(BlobId, bool, bool), Box<dyn Error>> {
    let mut uploaded_blob: Option<BlobId> = None;
    let mut saw_default_attached_png = false;
    let mut saw_explicit_attached_png = false;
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
                            assert_eq!(val.get("attached").and_then(Value::as_bool), Some(false));
                        }
                        Part::Blob { .. } => {
                            saw_default_attached_png = true;
                        }
                        Part::Data { .. } => {}
                    }
                }
            } else if call_id == "c3b" {
                for p in parts {
                    match p {
                        Part::Text { text } => {
                            let val: Value = serde_json::from_str(text)?;
                            assert_eq!(val.get("mime").and_then(Value::as_str), Some("image/png"));
                            assert_eq!(val.get("attached").and_then(Value::as_bool), Some(true));
                        }
                        Part::Blob { id, mime, .. } => {
                            assert_eq!(mime, "image/png");
                            saw_explicit_attached_png = true;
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
        saw_default_attached_png,
        saw_explicit_attached_png,
    ))
}

#[cfg(unix)]
#[tokio::test]
async fn child_home_persists_per_mount_outside_workspace_while_tmpdir_is_ephemeral() -> TestResult {
    let tmp = tempdir()?;
    let pm = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();

    let first = pm
        .exec(
            ExecRequest {
                cmd: "printf 'persisted' > \"$HOME/.tool-cache-marker\" && touch \"$TMPDIR/ephemeral.txt\" && printf '%s\\n%s' \"$HOME\" \"$TMPDIR\"".to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;

    assert_eq!(first.state, ProcessState::Exited);
    assert_eq!(first.exit_code, Some(0));
    let mut lines_1 = first.output.lines();
    let home_1 = lines_1.next().ok_or("missing HOME line in first exec")?;
    let tmp_1 = lines_1.next().ok_or("missing TMPDIR line in first exec")?;

    let ws_canon = std::fs::canonicalize(tmp.path().join("workspace"))?;
    assert_ne!(
        std::path::Path::new(home_1),
        ws_canon,
        "child HOME must not point to workspace_root"
    );
    assert!(
        !ws_canon.join(".tool-cache-marker").exists(),
        "child HOME dotfiles must never pollute workspace_root"
    );
    assert!(
        !std::path::Path::new(tmp_1).exists(),
        "per-process TMPDIR '{tmp_1}' should be cleaned up on process exit"
    );

    let second = pm
        .exec(
            ExecRequest {
                cmd:
                    "cat \"$HOME/.tool-cache-marker\" && printf '\\n%s\\n%s' \"$HOME\" \"$TMPDIR\""
                        .to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;

    assert_eq!(second.state, ProcessState::Exited);
    assert_eq!(second.exit_code, Some(0));
    let mut lines_2 = second.output.lines();
    let marker = lines_2.next().ok_or("missing persisted marker line")?;
    let home_2 = lines_2.next().ok_or("missing HOME line in second exec")?;
    let tmp_2 = lines_2.next().ok_or("missing TMPDIR line in second exec")?;
    assert_eq!(marker, "persisted");
    assert_eq!(
        home_1, home_2,
        "mount-scoped $HOME must persist across exec calls"
    );
    assert_ne!(
        tmp_1, tmp_2,
        "per-command $TMPDIR must remain distinct across exec calls"
    );

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn truncated_spool_path_lives_under_logs_dir_and_survives_gc() -> TestResult {
    let tmp = tempdir()?;
    let limits = WorkspaceLimits {
        ram_ring_bytes: 8 * 1024,
        inline_output_bytes: 1024,
        max_exited_retained: 1,
        ..test_limits()
    };
    let pm = make_local_manager(tmp.path(), limits)?;
    let cancel = CancelToken::new();

    let flood = pm
        .exec(
            ExecRequest {
                cmd: "awk 'BEGIN{for(i=1;i<=120;i++) printf \"row-%03d-0123456789abcdef\\n\", i}'"
                    .to_owned(),
                cwd: None,
                yield_ms: Some(10_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;
    assert_eq!(flood.state, ProcessState::Exited);
    assert!(flood.truncated_bytes > 0);
    let spool_path = flood
        .spool_path
        .ok_or("expected spool_path when output is truncated")?;
    let logs_dir = tmp.path().join("spools/ws/logs");
    assert!(
        std::path::Path::new(&spool_path).starts_with(&logs_dir),
        "spool_path '{spool_path}' must live under mount logs dir '{}'",
        logs_dir.display()
    );

    // Follow-up exec reads the truncated log via spool_path (simulating Bot inspection).
    let inspect = pm
        .exec(
            ExecRequest {
                cmd: format!("wc -l < \"{spool_path}\""),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;
    assert_eq!(inspect.state, ProcessState::Exited);
    assert_eq!(inspect.exit_code, Some(0));
    assert_eq!(inspect.output.trim(), "120");

    // Triggering GC (`max_exited_retained = 1`) evicts p1.log without deleting the shared `logs/` directory.
    let _third = pm
        .exec(
            ExecRequest {
                cmd: "echo gc-trigger".to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
            },
            Actor::Foreground,
            &cancel,
            None,
        )
        .await?;
    assert!(
        !std::path::Path::new(&spool_path).exists(),
        "evicted spool log file should be deleted on GC"
    );
    assert!(
        logs_dir.is_dir(),
        "shared mount logs/ directory must survive process GC"
    );

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
struct SkillWorkspaceNode {
    manager: Arc<WorkspaceManager>,
    skills_dir: std::path::PathBuf,
    shutdown: CancelToken,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
struct SkillNodeSpec<'a> {
    endpoint: &'a str,
    token: &'a str,
    source_id: SourceId,
    workdir: &'a std::path::Path,
    spool_dir: &'a std::path::Path,
    skills_dir: &'a std::path::Path,
    allow_skill_write: bool,
    control_namespace: Option<String>,
}

#[cfg(unix)]
impl SkillWorkspaceNode {
    async fn start(kernel: &Kernel, spec: SkillNodeSpec<'_>) -> Result<Self, Box<dyn Error>> {
        let client = OMachineClient::new(ClientConfig::new(spec.endpoint, spec.token))?;
        let manager = Arc::new(WorkspaceManager::new(WorkspaceConfig {
            mounts: vec![WorkspaceMount::new("ws", spec.workdir, None)?],
            spool_dir: spec.spool_dir.to_path_buf(),
            skills_dir: Some(spec.skills_dir.to_path_buf()),
            omachine: Some(client.clone()),
            allow_skill_write: spec.allow_skill_write,
            child_env: capture_sanitized_child_env(&[]),
            mirror_profile: MirrorProfile::Global,
            sandbox_mode: SandboxMode::None,
            self_exe: None,
            reap_on_bot_close: true,
            control_namespace: spec.control_namespace,
            limits: test_limits(),
        })?);
        let registration =
            ExtensionRegistration::new(Source::new(spec.source_id.clone(), "extension"))
                .with_capability_groups(manager.capability_groups())
                .with_signal_filter(SignalFilter::topics([
                    SignalTopic::Skills,
                    SignalTopic::Bots,
                ]))
                .with_control_services(manager.control_services());
        let ext_client = ExtensionClient::connect(client, registration);
        let shutdown = CancelToken::new();
        let shutdown_bg = shutdown.clone();
        let mgr_bg = Arc::clone(&manager);
        let task = tokio::spawn(async move {
            ext_client.run(mgr_bg, shutdown_bg).await;
        });

        for _ in 0..400 {
            if kernel
                .gateway()
                .extension_session_epoch(&spec.source_id)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            kernel
                .gateway()
                .extension_session_epoch(&spec.source_id)
                .is_some(),
            "workspace node '{}' failed to register",
            spec.source_id
        );
        Ok(Self {
            manager,
            skills_dir: spec.skills_dir.to_path_buf(),
            shutdown,
            task,
        })
    }

    async fn wait_for_root(&self, expected_root: &str) -> TestResult {
        for _ in 0..600 {
            let status = self.manager.workspace_status();
            if status.synced_root_sha256.as_deref() == Some(expected_root)
                && status.last_skill_sync_error.is_none()
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(format!(
            "timed out waiting for skills_dir '{}' to sync root '{expected_root}'",
            self.skills_dir.display()
        )
        .into())
    }

    async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
        self.manager.shutdown().await;
    }
}

#[cfg(unix)]
struct BotToolDriver {
    kernel: Arc<Kernel>,
    bundle: StorageBundle,
    oracle: Arc<ScriptedOracle>,
    bot_id: BotId,
    next_call: std::sync::atomic::AtomicU64,
}

#[cfg(unix)]
impl BotToolDriver {
    async fn spawn(
        kernel: Arc<Kernel>,
        bundle: StorageBundle,
        oracle: Arc<ScriptedOracle>,
    ) -> Result<Self, Box<dyn Error>> {
        let bot = kernel
            .bots()
            .spawn(
                &BotSender::Agent(Caller::Foreground),
                proto::control::BotSpawnRequest::new("skill-e2e-bot", "Workspace skill E2E runner"),
            )
            .await?;
        Ok(Self {
            kernel,
            bundle,
            oracle,
            bot_id: bot.id,
            next_call: std::sync::atomic::AtomicU64::new(1),
        })
    }

    async fn call_text(&self, cap_name: &str, args: Value) -> Result<String, Box<dyn Error>> {
        let seq = self
            .next_call
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let call_id = format!("skill_e2e_{seq}");
        {
            let mut turns = self
                .oracle
                .turns
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            turns.push_back(vec![CapabilityCall::new(call_id.clone(), cap_name, args)]);
            turns.push_back(Vec::new());
        }
        self.kernel
            .bots()
            .talk(
                &BotSender::Agent(Caller::Foreground),
                &self.bot_id,
                vec![Part::text(format!("run {call_id}"))],
                Priority::Normal,
                None,
            )
            .await?;

        for _ in 0..800 {
            let events = self
                .bundle
                .events
                .list_since(Timeline::Bot(self.bot_id.as_str()), 0, 200)
                .await?;
            let found = events.iter().find_map(|ev| match &ev.kind {
                EventKind::CapabilityResult {
                    call_id: cid,
                    parts,
                    is_error,
                } if cid == &call_id => Some((*is_error, parts.clone())),
                _ => None,
            });
            if let Some((is_error, parts)) = found
                && let Some(rec) = self.kernel.bots().get(&self.bot_id).await?
                && rec.status == BotStatus::Idle
            {
                assert!(
                    !is_error,
                    "capability '{cap_name}' failed in Bot turn: {parts:?}"
                );
                let text = parts
                    .iter()
                    .find_map(|p| match p {
                        Part::Text { text } => Some(text.as_str()),
                        Part::Blob { .. } | Part::Data { .. } => None,
                    })
                    .ok_or("expected text response")?;
                return Ok(text.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(format!("timed out waiting for Bot capability '{cap_name}'").into())
    }

    async fn call_json(&self, cap_name: &str, args: Value) -> Result<Value, Box<dyn Error>> {
        let text = self.call_text(cap_name, args).await?;
        Ok(serde_json::from_str(&text)?)
    }
}

#[cfg(unix)]
async fn seed_pre_seeded_skill(
    kernel: &Kernel,
    bundle: &StorageBundle,
) -> Result<String, Box<dyn Error>> {
    let seed_md = bundle
        .blobs
        .put(BlobData::new(
            "text/markdown; charset=utf-8",
            Some("SKILL.md".to_owned()),
            Bytes::from_static(b"# Pre-seeded\n"),
        ))
        .await?;
    let seed_sh = bundle
        .blobs
        .put(BlobData::new(
            "text/x-shellscript; charset=utf-8",
            Some("greet.sh".to_owned()),
            Bytes::from_static(b"#!/bin/sh\necho \"GREET:$1\"\n"),
        ))
        .await?;
    let _ = kernel
        .skills()
        .put(SkillPutRequest {
            name: "pre-seeded".to_owned(),
            description: "Pre-seeded greeting skill".to_owned(),
            files: vec![
                SkillPutFile {
                    path: "SKILL.md".to_owned(),
                    blob_id: seed_md,
                    executable: false,
                },
                SkillPutFile {
                    path: "scripts/greet.sh".to_owned(),
                    blob_id: seed_sh,
                    executable: true,
                },
            ],
            content: None,
        })
        .await?;
    Ok(kernel.skills().root_sha256())
}

#[cfg(unix)]
fn register_skill_e2e_tokens(kernel: &Kernel) -> Result<(SourceId, SourceId), Box<dyn Error>> {
    kernel.gateway().set_memory_token(
        "tok_admin_skills_ws",
        TokenPolicy::full(SourceId::new("cli:admin")?),
    )?;

    let local_ext_id = ExtensionId::new("workspace")?;
    let mut local_perms = ExtensionPermissions::minimal(local_ext_id.clone());
    local_perms.upcalls.insert(UpcallKind::Capability);
    local_perms.upcalls.insert(UpcallKind::Signal);
    local_perms.upcalls.insert(UpcallKind::Control);
    local_perms.syscalls.insert(SyscallScope::Storage);
    local_perms.syscalls.insert(SyscallScope::Skills);
    local_perms
        .control_provide
        .insert(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned());
    kernel
        .gateway()
        .set_memory_token("tok_local_ws_skills", TokenPolicy::extension(local_perms))?;

    let remote_ext_id = ExtensionId::new("remote-ws")?;
    let remote_source = remote_ext_id.source_id();
    let mut remote_perms = ExtensionPermissions::minimal(remote_ext_id);
    remote_perms.upcalls.insert(UpcallKind::Capability);
    remote_perms.upcalls.insert(UpcallKind::Signal);
    remote_perms.upcalls.insert(UpcallKind::Control);
    remote_perms.control_provide.insert("remote-ws".to_owned());
    remote_perms.syscalls.insert(SyscallScope::Storage);
    kernel.gateway().set_memory_token(
        "tok_remote_readonly_ws",
        TokenPolicy::extension(remote_perms),
    )?;
    let cap_only_ext_id = ExtensionId::new("cap-only-ws")?;
    let mut cap_only_perms = ExtensionPermissions::minimal(cap_only_ext_id);
    cap_only_perms.upcalls.insert(UpcallKind::Capability);
    cap_only_perms.upcalls.insert(UpcallKind::Signal);
    cap_only_perms.syscalls.insert(SyscallScope::Storage);
    kernel
        .gateway()
        .set_memory_token("tok_cap_only_ws", TokenPolicy::extension(cap_only_perms))?;
    Ok((local_ext_id.source_id(), remote_source))
}

#[cfg(unix)]
#[tokio::test]
async fn extension_plane_e2e_skill_sync_install_delete_and_remote_readonly() -> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let kernel = Arc::new(Kernel::with_clock(
        KernelConfig::default(),
        SystemClock::shared(),
        bundle
            .clone()
            .into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>),
    ));
    let initial_root = seed_pre_seeded_skill(&kernel, &bundle).await?;
    let (local_source, remote_source) = register_skill_e2e_tokens(&kernel)?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    let server_handle = server.clone();
    let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

    let local_work = tmp.path().join("local/work");
    let local_skills = tmp.path().join("local/skills");
    let remote_work = tmp.path().join("remote/work");
    let remote_skills = tmp.path().join("remote/skills");

    let local_ns = proto::resolve_extension_control_namespace(
        &local_source,
        None,
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    )?;
    let remote_ns = proto::resolve_extension_control_namespace(
        &remote_source,
        None,
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    )?;
    let local_node = SkillWorkspaceNode::start(
        &kernel,
        SkillNodeSpec {
            endpoint: &endpoint,
            token: "tok_local_ws_skills",
            source_id: local_source.clone(),
            workdir: &local_work,
            spool_dir: &tmp.path().join("local/spools"),
            skills_dir: &local_skills,
            allow_skill_write: true,
            control_namespace: Some(local_ns),
        },
    )
    .await?;
    let remote_node = SkillWorkspaceNode::start(
        &kernel,
        SkillNodeSpec {
            endpoint: &endpoint,
            token: "tok_remote_readonly_ws",
            source_id: remote_source.clone(),
            workdir: &remote_work,
            spool_dir: &tmp.path().join("remote/spools"),
            skills_dir: &remote_skills,
            allow_skill_write: false,
            control_namespace: Some(remote_ns),
        },
    )
    .await?;

    local_node.wait_for_root(&initial_root).await?;
    remote_node.wait_for_root(&initial_root).await?;
    assert_initial_skill_nodes(&local_skills, &remote_skills, &remote_node)?;

    let admin = OMachineClient::new(ClientConfig::new(&endpoint, "tok_admin_skills_ws"))?;
    let bot = BotToolDriver::spawn(Arc::clone(&kernel), bundle, oracle).await?;
    verify_workspace_skill_roundtrip(
        &kernel,
        &bot,
        &admin,
        &local_source,
        &remote_source,
        (&local_work, &local_skills),
        &remote_node,
    )
    .await?;

    verify_multi_instance_workspace_control_plane(
        &kernel,
        &endpoint,
        tmp.path(),
        &admin,
        &bot,
        &remote_source,
        &local_work,
        &remote_work,
    )
    .await?;

    verify_remote_extension_skill_auto_sync(&kernel, &endpoint, &admin, &local_node, &remote_node)
        .await?;

    local_node.shutdown().await;
    remote_node.shutdown().await;
    server.shutdown();
    let _ = server_task.await;
    Ok(())
}

#[cfg(unix)]
fn assert_initial_skill_nodes(
    local_skills: &std::path::Path,
    remote_skills: &std::path::Path,
    remote_node: &SkillWorkspaceNode,
) -> TestResult {
    for dir in [local_skills, remote_skills] {
        let entries: Vec<String> = std::fs::read_dir(dir)?
            .map(|e| Ok::<String, std::io::Error>(e?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        assert_eq!(entries, vec!["pre-seeded"]);
    }
    let remote_entries: Vec<String> = remote_node.manager.capability_groups()[0]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect();
    assert!(!remote_entries.iter().any(|n| n == TOOL_INSTALL_SKILL));
    assert!(!remote_entries.iter().any(|n| n == TOOL_DELETE_SKILL));
    Ok(())
}

#[cfg(unix)]
async fn verify_workspace_skill_roundtrip(
    kernel: &Kernel,
    bot: &BotToolDriver,
    admin: &OMachineClient,
    local_source: &SourceId,
    remote_source: &SourceId,
    (local_work, local_skills): (&std::path::Path, &std::path::Path),
    remote_node: &SkillWorkspaceNode,
) -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let local_exec = encode_remote_capability_name(local_source, "ws", "exec");
    let local_install = encode_remote_capability_name(local_source, "ws", TOOL_INSTALL_SKILL);
    let local_delete = encode_remote_capability_name(local_source, "ws", TOOL_DELETE_SKILL);
    let remote_exec = encode_remote_capability_name(remote_source, "ws", "exec");

    for cap in [&local_exec, &remote_exec] {
        let out = bot
            .call_text(
                cap,
                json!({ "cmd": "\"$OMACHINE_SKILLS_DIR/pre-seeded/scripts/greet.sh\" world" }),
            )
            .await?;
        assert!(out.starts_with("state=exited exit_code=0 "), "exec: {out}");
        assert!(out.contains("\n--- output ---\nGREET:world"), "exec: {out}");
    }

    let authored = local_work.join("drafts/live-tool");
    std::fs::create_dir_all(authored.join("scripts"))?;
    std::fs::write(
        authored.join("SKILL.md"),
        "---\nname: live-tool\ndescription: Live workspace skill\n---\n# Live Tool\n",
    )?;
    std::fs::write(authored.join("scripts/calc.sh"), "#!/bin/sh\necho V1\n")?;
    std::fs::set_permissions(
        authored.join("scripts/calc.sh"),
        std::fs::Permissions::from_mode(0o755),
    )?;

    let installed_v1 = bot
        .call_json(&local_install, json!({ "path": "drafts/live-tool" }))
        .await?;
    assert_eq!(installed_v1["skill"]["name"], "live-tool");
    assert_eq!(installed_v1["uploaded_files"], 2);
    assert_eq!(installed_v1["reused_files"], 0);
    assert!(installed_v1["synced_path"].as_str().is_some());

    // Immediate read-your-own-writes on local node (zero sleep).
    let local_v1 = bot
        .call_text(
            &local_exec,
            json!({ "cmd": "\"$OMACHINE_SKILLS_DIR/live-tool/scripts/calc.sh\"" }),
        )
        .await?;
    assert!(
        local_v1.contains("\n--- output ---\nV1"),
        "local_v1: {local_v1}"
    );

    // Scoped remote extension (without `skills` syscall) receives `Signal::SkillsChanged` and syncs live.
    let v1_root = kernel.skills().root_sha256();
    remote_node.wait_for_root(&v1_root).await?;
    let remote_v1 = bot
        .call_text(
            &remote_exec,
            json!({ "cmd": "\"$OMACHINE_SKILLS_DIR/live-tool/scripts/calc.sh\"" }),
        )
        .await?;
    assert!(
        remote_v1.contains("\n--- output ---\nV1"),
        "remote_v1: {remote_v1}"
    );

    // Incremental edit: only 1 file uploaded, 1 reused.
    std::fs::write(authored.join("scripts/calc.sh"), "#!/bin/sh\necho V2\n")?;
    let installed_v2 = bot
        .call_json(&local_install, json!({ "path": "drafts/live-tool" }))
        .await?;
    assert_eq!(installed_v2["uploaded_files"], 1);
    assert_eq!(installed_v2["reused_files"], 1);

    let v2_root = kernel.skills().root_sha256();
    remote_node.wait_for_root(&v2_root).await?;
    let remote_v2 = bot
        .call_text(
            &remote_exec,
            json!({ "cmd": "\"$OMACHINE_SKILLS_DIR/live-tool/scripts/calc.sh\"" }),
        )
        .await?;
    assert!(
        remote_v2.contains("\n--- output ---\nV2"),
        "remote_v2: {remote_v2}"
    );

    let status = WorkspaceControlClient::default_namespace(admin)
        .status()
        .await?;
    assert_eq!(status.synced_skills, 2);
    assert_eq!(status.synced_root_sha256.as_deref(), Some(v2_root.as_str()));
    assert!(status.allow_skill_write);
    assert_eq!(status.last_skill_sync_error, None);

    let deleted = bot
        .call_json(&local_delete, json!({ "name": "live-tool" }))
        .await?;
    assert_eq!(deleted["deleted"], true);
    assert!(!local_skills.join("live-tool").exists());
    let final_root = kernel.skills().root_sha256();
    remote_node.wait_for_root(&final_root).await?;
    assert!(!remote_node.skills_dir.join("live-tool").exists());
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn verify_multi_instance_workspace_control_plane(
    kernel: &Kernel,
    endpoint: &str,
    tmp_root: &std::path::Path,
    admin: &OMachineClient,
    bot: &BotToolDriver,
    remote_source: &SourceId,
    local_work: &std::path::Path,
    remote_work: &std::path::Path,
) -> TestResult {
    // A capability-only node (`control_namespace: None`) connects without `UpcallKind::Control`.
    let cap_only_node = SkillWorkspaceNode::start(
        kernel,
        SkillNodeSpec {
            endpoint,
            token: "tok_cap_only_ws",
            source_id: SourceId::new("ext:cap-only-ws")?,
            workdir: &tmp_root.join("cap_only/work"),
            spool_dir: &tmp_root.join("cap_only/spools"),
            skills_dir: &tmp_root.join("cap_only/skills"),
            allow_skill_write: false,
            control_namespace: None,
        },
    )
    .await?;

    // Both `workspace.*` and `remote-ws.*` coexist simultaneously in `control.list`, while
    // `cap-only-ws` registers no Control Plane namespace.
    let services = admin.runtime().controls().await?;
    assert!(
        services.iter().any(|s| s.namespace == "workspace"),
        "primary workspace namespace must be registered in control.list"
    );
    assert!(
        services.iter().any(|s| s.namespace == "remote-ws"),
        "secondary remote-ws namespace must be registered in control.list"
    );
    assert!(
        !services.iter().any(|s| s.namespace == "cap-only-ws"),
        "capability-only node must not register a Control Plane namespace"
    );

    let local_ctrl = WorkspaceControlClient::default_namespace(admin);
    let remote_ctrl = WorkspaceControlClient::new(admin, "remote-ws")?;
    let local_status = local_ctrl.status().await?;
    let remote_status = remote_ctrl.status().await?;
    assert_eq!(
        local_status.mounts[0].root,
        local_work.canonicalize()?.display().to_string()
    );
    assert!(local_status.allow_skill_write);
    assert_eq!(
        remote_status.mounts[0].root,
        remote_work.canonicalize()?.display().to_string()
    );
    assert!(!remote_status.allow_skill_write);

    // Background process started on `remote-ws` is isolated from `workspace.*` and killed via `remote-ws.kill`.
    let remote_exec = encode_remote_capability_name(remote_source, "ws", "exec");
    let spawned = bot
        .call_text(
            &remote_exec,
            json!({ "cmd": "sleep 60", "background": true }),
        )
        .await?;
    let proc_id = spawned
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("proc_id="))
        .ok_or("missing remote proc_id")?
        .to_owned();

    let local_procs = local_ctrl.procs(&WorkspaceProcsRequest::default()).await?;
    assert!(
        !local_procs
            .procs
            .iter()
            .any(|p| p.proc_id == proc_id && p.state == ProcessState::Running),
        "primary workspace node must not report remote-ws running process"
    );
    let remote_procs = remote_ctrl.procs(&WorkspaceProcsRequest::default()).await?;
    assert!(
        remote_procs
            .procs
            .iter()
            .any(|p| p.proc_id == proc_id && p.state == ProcessState::Running),
        "remote-ws node must report its own running process"
    );

    let killed = remote_ctrl
        .kill(&WorkspaceKillRequest {
            group: Some("ws".to_owned()),
            proc_id: Some(proc_id.clone()),
            bot_id: None,
            all: false,
        })
        .await?;
    assert_eq!(killed.killed, vec![proc_id]);
    assert_eq!(remote_ctrl.status().await?.running_procs, 0);

    cap_only_node.shutdown().await;
    Ok(())
}

#[cfg(unix)]
async fn verify_remote_extension_skill_auto_sync(
    kernel: &Kernel,
    endpoint: &str,
    admin: &OMachineClient,
    local_node: &SkillWorkspaceNode,
    remote_node: &SkillWorkspaceNode,
) -> TestResult {
    let mut mcp_perms = ExtensionPermissions::minimal(ExtensionId::new("mcp")?);
    mcp_perms.upcalls.insert(UpcallKind::Skill);
    let mcp_src = mcp_perms.extension_id.source_id();
    kernel
        .gateway()
        .set_memory_token("tok_mcp_ws_sync", TokenPolicy::extension(mcp_perms))?;

    let blob = admin
        .blobs()
        .upload(BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            b"---\nname: mcp-remote-kit\ndescription: Remote MCP skill\n---\n# MCP Remote Kit\n"
                .as_slice(),
        ))
        .await?;
    let mcp_client = OMachineClient::new(ClientConfig::new(endpoint, "tok_mcp_ws_sync"))?;
    let mcp_conn = mcp_client
        .connect_extension(ExtensionRegistration::new(Source::new(
            mcp_src,
            "extension",
        )))
        .await?;
    mcp_conn
        .sender()
        .sync_skills(vec![sdk::RemoteSkillSpec {
            name: "mcp-remote-kit".to_owned(),
            description: "Remote MCP skill".to_owned(),
            files: vec![sdk::SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: blob.id,
                executable: false,
            }],
        }])
        .await?;

    for _ in 0..320 {
        if kernel.skills().get("mcp-remote-kit").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mounted_root = kernel.skills().root_sha256();
    local_node.wait_for_root(&mounted_root).await?;
    remote_node.wait_for_root(&mounted_root).await?;

    for dir in [&local_node.skills_dir, &remote_node.skills_dir] {
        let content = std::fs::read_to_string(dir.join("mcp-remote-kit/SKILL.md"))?;
        assert!(content.contains("# MCP Remote Kit"));
    }

    // Closing the publisher extension automatically unmounts & removes the mirrored skill everywhere.
    mcp_conn.close().await;
    for _ in 0..320 {
        if kernel.skills().get("mcp-remote-kit").is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let unmounted_root = kernel.skills().root_sha256();
    local_node.wait_for_root(&unmounted_root).await?;
    remote_node.wait_for_root(&unmounted_root).await?;
    assert!(!local_node.skills_dir.join("mcp-remote-kit").exists());
    assert!(!remote_node.skills_dir.join("mcp-remote-kit").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn sidecar_binary_authenticates_with_token_file_and_rejects_world_readable() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempdir()?;
    let ws_dir = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws_dir)?;
    let tok_file = tmp.path().join("workspace.token");
    std::fs::write(&tok_file, "tok_sidecar_file_auth_secret_999\n")?;

    let bin = env!("CARGO_BIN_EXE_oms-ext-workspace");

    // 1. World-readable (0644) token file MUST exit non-zero immediately.
    std::fs::set_permissions(&tok_file, std::fs::Permissions::from_mode(0o644))?;
    let bad_status = tokio::process::Command::new(bin)
        .args([
            "serve",
            "--endpoint",
            "http://127.0.0.1:9",
            "--token-file",
            &tok_file.to_string_lossy(),
            "--source",
            "ext:workspace",
            "--workdir",
            &ws_dir.to_string_lossy(),
            "--allow-insecure-http",
        ])
        .status()
        .await?;
    assert!(
        !bad_status.success(),
        "oms-ext-workspace must reject world-readable 0644 --token-file"
    );

    // 2. Group-readable (0440) secret file connects cleanly to live GatewayServer.
    std::fs::set_permissions(&tok_file, std::fs::Permissions::from_mode(0o440))?;
    let oracle: Arc<dyn Oracle> = Arc::new(ScriptedOracle::new(Vec::new()));
    let bundle = StorageBundle::in_memory();
    let kernel = Arc::new(Kernel::with_clock(
        KernelConfig::default(),
        SystemClock::shared(),
        bundle.into_kernel_deps(oracle),
    ));
    let manifest = host::extension::parse_extension_manifest(include_str!("../../extension.toml"))?;
    let ws_id = manifest.default_extension_id()?;
    let ws_perms = manifest.bind_permissions(&ws_id)?;
    let source_id = ws_perms.extension_id.source_id();
    kernel.gateway().set_memory_token(
        "tok_sidecar_file_auth_secret_999",
        TokenPolicy::extension(ws_perms),
    )?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    let server_handle = server.clone();
    let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

    let mut child = tokio::process::Command::new(bin)
        .args([
            "serve",
            "--endpoint",
            &endpoint,
            "--token-file",
            &tok_file.to_string_lossy(),
            "--source",
            "ext:workspace",
            "--workdir",
            &ws_dir.to_string_lossy(),
            "--spool-dir",
            &tmp.path().join("spools").to_string_lossy(),
            "--skills-dir",
            &tmp.path().join("skills").to_string_lossy(),
            "--sandbox",
            "none",
            "--mirror-mode",
            "global",
            "--allow-insecure-http",
        ])
        .kill_on_drop(true)
        .spawn()?;

    for _ in 0..400 {
        if kernel
            .gateway()
            .extension_session_epoch(&source_id)
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        kernel
            .gateway()
            .extension_session_epoch(&source_id)
            .is_some(),
        "oms-ext-workspace --token-file --allow-insecure-http must connect to GatewayServer"
    );

    let _ = child.kill().await;
    let _ = child.wait().await;
    server.shutdown();
    let _ = server_task.await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pull_blob_returns_path_violation_before_network_and_maps_missing_blob_to_not_found()
-> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();
    let sidecar_source = SourceId::new("ext:workspace")?;
    let pull_a = encode_remote_capability_name(&sidecar_source, "work_a", "pull_blob");
    let exec_a = encode_remote_capability_name(&sidecar_source, "work_a", "exec");

    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![
            CapabilityCall::new(
                "c_escape",
                pull_a.clone(),
                json!({
                    "blob_id": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                    "path": "../escape.txt"
                }),
            ),
            CapabilityCall::new(
                "c_missing",
                pull_a,
                json!({
                    "blob_id": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                    "path": "missing.bin"
                }),
            ),
            CapabilityCall::new(
                "c_typo",
                exec_a,
                json!({
                    "cmd": "echo hi",
                    "cwb": "."
                }),
            ),
        ],
        Vec::new(),
    ]));

    let h = SidecarE2eHarness::start(tmp.path(), oracle, bundle).await?;
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new(
                "ws-err-bot",
                "Verify workspace semantic error codes",
            )
            .with_parts(vec![Part::text("check errors")]),
        )
        .await?;
    let _ = h.wait_bot_idle(&bot.id).await?;

    let events = h
        .bundle
        .events
        .list_since(Timeline::Bot(bot.id.as_str()), 0, 32)
        .await?;
    let find_text = |cid: &str| {
        events.iter().find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
            } if call_id == cid => Some(
                parts
                    .iter()
                    .filter_map(Part::as_text)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
    };

    let escape = find_text("c_escape").ok_or("missing c_escape")?;
    assert!(
        escape.starts_with("[path_violation]") && !escape.contains("capability failed:"),
        "expected [path_violation], got: {escape}"
    );

    let missing = find_text("c_missing").ok_or("missing c_missing")?;
    assert!(
        missing.starts_with("[not_found]") && !missing.contains("capability failed:"),
        "expected [not_found], got: {missing}"
    );

    let typo = find_text("c_typo").ok_or("missing c_typo")?;
    assert!(
        typo.starts_with("[invalid_arguments]") && typo.contains("'cwb' (did you mean 'cwd'?)"),
        "expected kernel schema typo suggestion, got: {typo}"
    );

    h.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_client_control_rpcs_signals_fs_and_hot_config_e2e() -> TestResult {
    use om_ext_workspace::{
        CONFIG_KEY_ALLOW_SKILL_WRITE, CONFIG_KEY_DEFAULT_YIELD_MS, SIGNAL_PROC_EXITED,
        SIGNAL_PROC_STARTED, WorkspaceFsExportBlobRequest, WorkspaceFsListRequest,
        WorkspaceFsReadRequest, WorkspaceProcGetRequest, WorkspaceProcInputRequest,
        WorkspaceProcLogsRequest,
    };
    use proto::ExtensionConfigSnapshot;
    use proto::signal::Signal;
    use sdk::ExtensionHandler as _;

    let tmp = tempdir()?;
    let ws_root = tmp.path().join("workspace");
    let spool_dir = tmp.path().join("spools");
    std::fs::create_dir_all(ws_root.join("docs"))?;
    std::fs::write(ws_root.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    std::fs::write(ws_root.join("docs/report.md"), "line-1\nline-2\nline-3\n")?;
    std::fs::write(
        ws_root.join("chart.png"),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x2A],
    )?;

    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let kernel = Arc::new(Kernel::with_clock(
        KernelConfig::default(),
        SystemClock::shared(),
        bundle.clone().into_kernel_deps(oracle.clone()),
    ));

    let admin_token = "tok_ws_client_e2e_admin";
    let ext_token = "tok_ws_client_e2e_ext";
    let ext_source = SourceId::new("ext:workspace")?;
    kernel
        .gateway()
        .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;
    let manifest = host::extension::parse_extension_manifest(include_str!("../../extension.toml"))?;
    let ws_id = manifest.default_extension_id()?;
    kernel.gateway().set_memory_token(
        ext_token,
        TokenPolicy::extension(manifest.bind_permissions(&ws_id)?).with_label("ws-client-e2e"),
    )?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    let server_handle = server.clone();
    let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

    let admin = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;
    let ext_omachine = OMachineClient::new(ClientConfig::new(&endpoint, ext_token))?;

    let manager = Arc::new(WorkspaceManager::new(WorkspaceConfig {
        mounts: vec![WorkspaceMount::new("ws", &ws_root, None)?],
        spool_dir,
        skills_dir: None,
        omachine: Some(ext_omachine.clone()),
        allow_skill_write: true,
        child_env: capture_sanitized_child_env(&[]),
        mirror_profile: MirrorProfile::Global,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        limits: test_limits(),
    })?);

    let registration = ExtensionRegistration::new(Source::new(ext_source.clone(), "extension"))
        .with_name("Workspace Sandbox")
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_capability_groups(manager.capability_groups())
        .with_signal_filter(SignalFilter::topics([SignalTopic::Bots]))
        .with_signal_specs(manager.signal_specs())
        .with_control_services(manager.control_services());
    let ext_client = ExtensionClient::connect(ext_omachine, registration);
    manager.set_extension_sender(ext_client.sender());
    let ext_shutdown = CancelToken::new();
    let ext_shutdown_bg = ext_shutdown.clone();
    let mgr_bg = Arc::clone(&manager);
    let ext_task = tokio::spawn(async move {
        ext_client.run(mgr_bg, ext_shutdown_bg).await;
    });

    for _ in 0..400 {
        if kernel
            .gateway()
            .extension_session_epoch(&ext_source)
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        kernel
            .gateway()
            .extension_session_epoch(&ext_source)
            .is_some()
    );

    // 1. Self-discovery: 10 Control Plane actions with input schemas + 3 custom SignalSpecs.
    let services = admin.runtime().controls().await?;
    let ws_svc = services
        .iter()
        .find(|s| s.namespace == DEFAULT_WORKSPACE_CONTROL_NAMESPACE)
        .ok_or("workspace control service missing")?;
    assert_eq!(
        ws_svc.interface,
        Some(proto::InterfaceContract::new(
            DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )?)
    );
    assert_eq!(ws_svc.actions.len(), 10);
    assert!(
        ws_svc
            .actions
            .iter()
            .find(|a| a.name == "proc.logs")
            .and_then(|a| a.input_schema.as_ref())
            .is_some(),
        "workspace.proc.logs must publish JSON input_schema"
    );
    let signals = admin.signals().list().await?;
    for expected in [SIGNAL_PROC_STARTED, SIGNAL_PROC_EXITED] {
        assert!(
            signals.iter().any(|s| s.name == expected),
            "expected signal '{expected}' in signal.list"
        );
    }

    let ws = WorkspaceControlClient::default_namespace(&admin);

    // 2. Enriched status (probe + limits) and test_config probe.
    let status = ws.status().await?;
    assert_eq!(status.mounts.len(), 1);
    let probe = status.mounts[0]
        .probe
        .as_ref()
        .ok_or("workspace.status missing mount probe")?;
    assert!(probe.manifests.iter().any(|m| m == "Cargo.toml"));
    assert_ne!(probe.shell, "");

    let health = ws.test_config().await?;
    assert!(
        health.ok,
        "workspace.test_config failed: {}",
        health.message
    );
    assert_eq!(health.mounts_checked, 1);

    // 3. Subscribe to custom signals before spawning an interactive background process via a real Bot.
    let mut sig_sub = kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Custom]));

    let driver = BotToolDriver::spawn(Arc::clone(&kernel), bundle.clone(), oracle).await?;
    let exec_cap = encode_remote_capability_name(&ext_source, "ws", "exec");
    let proc_cap = encode_remote_capability_name(&ext_source, "ws", "proc");
    let exec_text = driver
        .call_text(
            &exec_cap,
            json!({
                "cmd": "echo READY; while IFS= read -r line; do echo ECHO:$line; done; echo BYE",
                "background": true
            }),
        )
        .await?;
    let proc_id = exec_text
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("proc_id="))
        .ok_or_else(|| format!("missing proc_id in exec output: {exec_text:?}"))?
        .to_owned();

    // Wait for READY via non-destructive workspace.proc.logs (offset=0, wait_ms=1000).
    let mut logs_cursor = 0_u64;
    let mut seen_ready = false;
    for _ in 0..20 {
        let chunk = ws
            .proc_logs(&WorkspaceProcLogsRequest {
                group: None,
                proc_id: proc_id.clone(),
                offset: Some(logs_cursor),
                tail_bytes: None,
                max_bytes: Some(4096),
                wait_ms: Some(1_000),
            })
            .await?;
        logs_cursor = chunk.next_offset;
        if chunk.output.contains("READY") {
            seen_ready = true;
            break;
        }
    }
    assert!(seen_ready, "workspace.proc.logs should stream READY output");

    // Send operator stdin via workspace.proc.input and verify echoed output streams cleanly.
    let input_receipt = ws
        .proc_input(&WorkspaceProcInputRequest {
            group: None,
            proc_id: proc_id.clone(),
            input: Some("hello-client\n".to_owned()),
            eof: true,
        })
        .await?;
    assert_eq!(input_receipt.bytes_written, "hello-client\n".len());
    assert!(input_receipt.stdin_closed);

    let mut streamed = String::new();
    for _ in 0..20 {
        let chunk = ws
            .proc_logs(&WorkspaceProcLogsRequest {
                group: None,
                proc_id: proc_id.clone(),
                offset: Some(logs_cursor),
                tail_bytes: None,
                max_bytes: Some(4096),
                wait_ms: Some(1_000),
            })
            .await?;
        streamed.push_str(&chunk.output);
        logs_cursor = chunk.next_offset;
        if chunk.eof {
            break;
        }
    }
    assert!(
        streamed.contains("ECHO:hello-client") && streamed.contains("BYE"),
        "expected streamed stdin echo + BYE, got: {streamed:?}"
    );

    // Inspect via workspace.proc.get and verify inline tail_preview + full command.
    let detail = ws
        .proc_get(&WorkspaceProcGetRequest {
            group: None,
            proc_id: proc_id.clone(),
            tail_bytes: Some(4096),
        })
        .await?;
    assert_eq!(detail.summary.state, ProcessState::Exited);
    assert!(detail.full_command.contains("ECHO:$line"));
    assert!(detail.tail_preview.contains("ECHO:hello-client"));

    // Verify Bot's own incremental `proc(id)` cursor was NEVER consumed by operator logs/get calls!
    let bot_proc_text = driver
        .call_text(&proc_cap, json!({ "id": proc_id }))
        .await?;
    assert!(
        bot_proc_text.contains("ECHO:hello-client"),
        "operator readonly log reads must never steal unread bytes from Bot proc(): {bot_proc_text}"
    );

    // Filter workspace.procs by state=exited vs state=running.
    let exited_list = ws
        .procs(&WorkspaceProcsRequest {
            group: None,
            bot_id: Some(driver.bot_id.clone()),
            state: Some(ProcessState::Exited),
        })
        .await?;
    assert_eq!(exited_list.procs.len(), 1);
    let running_list = ws
        .procs(&WorkspaceProcsRequest {
            group: None,
            bot_id: None,
            state: Some(ProcessState::Running),
        })
        .await?;
    assert_eq!(running_list.procs.len(), 0);

    // Confirm both custom signals arrived on SignalBus.
    let mut saw_started = false;
    let mut saw_exited = false;
    for _ in 0..16 {
        let Ok(kernel::signal::SignalRecv::Signal(sig)) =
            tokio::time::timeout(Duration::from_millis(500), sig_sub.recv()).await
        else {
            break;
        };
        if let Signal::Custom(custom) = sig.as_ref() {
            if custom.name == SIGNAL_PROC_STARTED {
                saw_started = true;
            } else if custom.name == SIGNAL_PROC_EXITED {
                saw_exited = true;
            }
        }
        if saw_started && saw_exited {
            break;
        }
    }
    assert!(saw_started, "expected workspace.proc.started custom signal");
    assert!(saw_exited, "expected workspace.proc.exited custom signal");

    // 4. Read-only filesystem Control Plane APIs: fs.list, fs.read (text + binary), fs.export_blob.
    let ls = ws
        .fs_list(&WorkspaceFsListRequest {
            group: None,
            path: None,
            recursive: true,
            max_depth: Some(3),
            include_hidden: false,
            limit: Some(50),
        })
        .await?;
    assert!(ls.entries.iter().any(|e| e.path == "docs/report.md"));

    let read_txt = ws
        .fs_read(&WorkspaceFsReadRequest {
            group: None,
            path: "docs/report.md".to_owned(),
            offset_bytes: 0,
            max_bytes: Some(128),
        })
        .await?;
    assert!(!read_txt.is_binary);
    assert_eq!(
        read_txt.content.as_deref(),
        Some("line-1\nline-2\nline-3\n")
    );

    let read_bin = ws
        .fs_read(&WorkspaceFsReadRequest {
            group: None,
            path: "chart.png".to_owned(),
            offset_bytes: 0,
            max_bytes: Some(128),
        })
        .await?;
    assert!(read_bin.is_binary);
    assert!(read_bin.content.is_none());

    let exported = ws
        .fs_export_blob(&WorkspaceFsExportBlobRequest {
            group: None,
            path: "chart.png".to_owned(),
            mime: None,
            name: None,
        })
        .await?;
    assert_eq!(exported.mime, "image/png");
    let blob_id = proto::BlobId::new(&exported.blob_id)?;
    let downloaded = admin.blobs().download(&blob_id).await?;
    assert_eq!(
        downloaded.bytes.as_ref(),
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x2A]
    );

    // 5. Declarative hot config reload updates limits, allow_skill_write, and config_revision live.
    let mut cfg_snap = ExtensionConfigSnapshot::default();
    cfg_snap.revision = 4;
    cfg_snap
        .values
        .insert(CONFIG_KEY_ALLOW_SKILL_WRITE.to_owned(), json!(false));
    cfg_snap
        .values
        .insert(CONFIG_KEY_DEFAULT_YIELD_MS.to_owned(), json!(9_500));
    manager.on_config_changed(Arc::new(cfg_snap)).await;

    let status_after = ws.status().await?;
    assert_eq!(status_after.config_revision, 4);
    assert!(!status_after.allow_skill_write);
    assert_eq!(status_after.limits.default_yield_ms, 9_500);

    ext_shutdown.cancel();
    let _ = ext_task.await;
    manager.shutdown().await;
    server.shutdown();
    let _ = server_task.await;
    Ok(())
}
