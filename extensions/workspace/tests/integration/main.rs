// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real-subprocess and live loopback `GatewayServer` + `WS /v1/extension` integration tests for
//! `om-ext-workspace`:
//! - Instant return on fast commands, background handoff, pipe-FD-leak immunity, output flood bounds
//! - Interactive newline-free prompts, `stdin` writes, `eof`, and `CancelToken` tree termination
//! - FIFO and symlink escape rejection without blocking
//! - Multi-workspace `Bot.labels` 3-state routing, hot `workspace.upsert`/`remove`, `extra_dirs`
//!   confinement, `BeforeInfer` `<workspace_context>` injection, node-unique `proc_id` with G5
//!   actor isolation, cloud `StateStore` restart recovery & `Unavailable` degradation, and offline reads
//! - Skill sync (`$OMACHINE_SKILLS_DIR`), `install_skill`/`delete_skill`, multi-instance control
//!   namespaces, 13 Control Plane RPCs, 4 custom `SignalSpec`s, and hot declarative `[config]` reload.

#[cfg(unix)]
mod call_bridge;
#[cfg(unix)]
mod multi_workspace;

use std::collections::{BTreeMap, VecDeque};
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
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, DEFAULT_WORKSPACE_GROUP, DEFAULT_WORKSPACE_ID,
    ExecRequest, LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, MirrorProfile, ProcRequest,
    ProcessManager, ProcessManagerConfig, ProcessState, PullBlobRequest, PushBlobRequest,
    SIGNAL_SUFFIX_PROC_EXITED, SIGNAL_SUFFIX_PROC_STARTED, SIGNAL_SUFFIX_SKILLS_SYNCED,
    SIGNAL_SUFFIX_WORKSPACES_CHANGED, SandboxMode, TOOL_DELETE_SKILL, TOOL_INSTALL_SKILL,
    WorkspaceConfig, WorkspaceControlClient, WorkspaceDirs, WorkspaceError, WorkspaceKillRequest,
    WorkspaceLimits, WorkspaceManager, WorkspaceProcsRequest, WorkspaceUpsertRequest, pull_blob,
    push_blob,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, Priority, Source};
use proto::hook::HookPoint;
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

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

#[cfg(unix)]
pub(crate) async fn wait_until<T, F, Fut>(
    timeout: Duration,
    label: &str,
    mut check: F,
) -> Result<T, Box<dyn Error>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<T>, Box<dyn Error>>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(value) = check().await? {
            return Ok(value);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(format!("timed out after {timeout:?} waiting for {label}").into());
        }
        tokio::time::sleep(Duration::from_millis(15).min(deadline - now)).await;
    }
}

/// Minimal valid 1×1 PNG payload so `infer::get` identifies `"image/png"` deterministically.
pub(crate) const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

pub(crate) fn test_limits() -> WorkspaceLimits {
    WorkspaceLimits {
        kill_grace_ms: 100,
        pipe_drain_grace_ms: 30,
        ..WorkspaceLimits::default()
    }
}

fn make_local_manager(
    root: &std::path::Path,
    limits: WorkspaceLimits,
) -> Result<(ProcessManager, Arc<WorkspaceDirs>), Box<dyn Error>> {
    let omc_sweep = root.join("omc-sweep");
    make_local_manager_with_stale_root(root, limits, &omc_sweep)
}

fn make_local_manager_with_stale_root(
    root: &std::path::Path,
    limits: WorkspaceLimits,
    stale_socket_root: &std::path::Path,
) -> Result<(ProcessManager, Arc<WorkspaceDirs>), Box<dyn Error>> {
    let ws = root.join("workspace");
    let spool_dir = root.join("spools");
    let dirs = Arc::new(WorkspaceDirs::open_default(&ws, &[])?);
    let pm = ProcessManager::new_with_stale_socket_root(
        ProcessManagerConfig {
            spool_dir,
            skills_dir: None,
            child_env: capture_sanitized_child_env(&[]),
            sandbox_mode: SandboxMode::None,
            self_exe: None,
            host_home: None,
            darwin_temp_dirs: Vec::new(),
            limits,
        },
        stale_socket_root,
    );
    Ok((pm, dirs))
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !is_pid_alive(pid) {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20).min(deadline - now)).await;
    }
}

#[tokio::test]
async fn fast_exec_returns_immediately_and_exited_kill_returns_false() -> TestResult {
    let tmp = tempdir()?;
    let (pm, dirs) = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();

    let started = Instant::now();
    let res = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            Arc::clone(&dirs),
            ExecRequest {
                cmd: "echo hello-workspace".to_owned(),
                cwd: None,
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Exited);
    assert_eq!(res.workspace_id, DEFAULT_WORKSPACE_ID);
    assert_eq!(res.cwd, ".");
    assert_eq!(res.exit_code, Some(0));
    assert_eq!(res.output.trim(), "hello-workspace");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "fast command must return immediately without stalling for yield_ms (took {:?})",
        started.elapsed()
    );

    std::fs::create_dir_all(tmp.path().join("workspace/nested"))?;
    let sub_res = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            Arc::clone(&dirs),
            ExecRequest {
                cmd: "echo in-nested".to_owned(),
                cwd: Some("nested".to_owned()),
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(sub_res.state, ProcessState::Exited);
    assert_eq!(sub_res.cwd, "nested");
    assert_eq!(sub_res.output.trim(), "in-nested");

    // Already-exited process must NOT be reported as newly killed.
    let listed = pm.list_procs_filtered(None, None, None);
    assert_eq!(listed.len(), 2);
    assert!(!pm.kill_proc(&listed[0].proc_id, None).await);

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn long_exec_auto_backgrounds_returns_buffered_unread_immediately_and_kills_tree()
-> TestResult {
    let tmp = tempdir()?;
    let (pm, dirs) = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();
    let owner = Actor::Foreground;

    let res = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            dirs,
            ExecRequest {
                cmd: "echo phase-1; read _; echo phase-2; read _".to_owned(),
                cwd: None,
                yield_ms: Some(1_200),
                background: false,
                interactive: true,
                notify_on_exit: None,
            },
            owner.clone(),
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Running);
    assert_eq!(res.handoff_reason.as_deref(), Some("yield_timeout"));
    let proc_id = res
        .proc_id
        .ok_or("expected proc_id on background handoff")?;
    assert!(
        res.output.contains("phase-1") && !res.output.contains("phase-2"),
        "expected phase-1 without premature phase-2, got {:?}",
        res.output
    );

    let bytes_before_phase2 = pm.get_proc_detail(&proc_id, 0)?.summary.total_output_bytes;
    pm.write_proc_input(&proc_id, Some("go\n"), false).await?;
    wait_until(
        Duration::from_secs(10),
        "phase-2 output buffered in spool",
        || async {
            let detail = pm.get_proc_detail(&proc_id, 256)?;
            let ready = detail.summary.total_output_bytes > bytes_before_phase2
                && detail.tail_preview.contains("phase-2");
            Ok(ready.then_some(()))
        },
    )
    .await?;
    let poll_start = Instant::now();
    let poll = pm
        .proc(
            ProcRequest {
                id: Some(proc_id.clone()),
                wait_ms: Some(15_000),
                ..ProcRequest::default()
            },
            &owner,
            &cancel,
            &CancelToken::new(),
        )
        .await?;
    assert!(
        poll_start.elapsed() < Duration::from_secs(8),
        "proc(wait_ms=15000) must return immediately when unread output is buffered (took {:?})",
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
            &owner,
            &cancel,
            &CancelToken::new(),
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
    let (pm, dirs) = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();

    let started = Instant::now();
    let res = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            dirs,
            ExecRequest {
                cmd: "sleep 60 & echo $! > grandchild.pid; echo done".to_owned(),
                cwd: None,
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;

    assert_eq!(res.state, ProcessState::Exited);
    assert_eq!(res.exit_code, Some(0));
    assert!(res.output.contains("done"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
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
    let (pm, dirs) = make_local_manager(tmp.path(), limits)?;
    let cancel = CancelToken::new();

    let cmd = "awk 'BEGIN{for(i=0;i<2000;i++) print \"flood-line-0123456789-abcdefghijklmnopqrstuvwxyz-0123456789\"}'";
    let res = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            dirs,
            ExecRequest {
                cmd: cmd.to_owned(),
                cwd: None,
                yield_ms: Some(15_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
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
    let (pm, dirs) = make_local_manager(tmp.path(), test_limits())?;
    let cancel = CancelToken::new();
    let owner = Actor::Foreground;

    let started = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            dirs,
            ExecRequest {
                cmd: "printf 'PROMPT> '; read line; echo \"GOT:$line\"".to_owned(),
                cwd: None,
                yield_ms: Some(1_000),
                background: false,
                interactive: true,
                notify_on_exit: None,
            },
            owner.clone(),
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(started.state, ProcessState::Running);
    let proc_id = started.proc_id.ok_or("expected proc_id")?;
    if !started.output.contains("PROMPT> ") {
        let prompt_buf = Arc::new(std::sync::Mutex::new(started.output));
        wait_until(
            Duration::from_secs(10),
            "newline-free interactive prompt via CR idle flush",
            || async {
                let poll = pm
                    .proc(
                        ProcRequest {
                            id: Some(proc_id.clone()),
                            wait_ms: Some(1_000),
                            ..ProcRequest::default()
                        },
                        &owner,
                        &cancel,
                        &CancelToken::new(),
                    )
                    .await?;
                let mut buf = prompt_buf
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                buf.push_str(&poll.output);
                Ok(buf.contains("PROMPT> ").then_some(()))
            },
        )
        .await?;
    }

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
            &owner,
            &cancel,
            &CancelToken::new(),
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
                &owner,
                &cancel,
                &CancelToken::new(),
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
    let (pm, dirs) = make_local_manager(tmp.path(), test_limits())?;
    let pm = Arc::new(pm);
    let cancel = CancelToken::new();

    let pm_bg = Arc::clone(&pm);
    let cancel_bg = cancel.clone();
    let handle = tokio::spawn(async move {
        pm_bg
            .exec(
                DEFAULT_WORKSPACE_ID,
                dirs,
                ExecRequest {
                    cmd:
                        "sleep 60 & echo $! > cancel.pid.tmp && mv cancel.pid.tmp cancel.pid; wait"
                            .to_owned(),
                    cwd: None,
                    yield_ms: Some(15_000),
                    background: false,
                    interactive: false,
                    notify_on_exit: None,
                },
                Actor::Foreground,
                &cancel_bg,
                &CancelToken::new(),
                None,
            )
            .await
    });

    let pid_file = tmp.path().join("workspace/cancel.pid");
    let pid = wait_until(
        Duration::from_secs(5),
        "cancel.pid to be atomically written",
        || async {
            let Ok(raw) = std::fs::read_to_string(&pid_file) else {
                return Ok(None);
            };
            Ok(raw.trim().parse::<u32>().ok())
        },
    )
    .await?;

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
    let dirs = Arc::new(WorkspaceDirs::open_default(&ws, &[])?);

    let mkfifo_ok = std::process::Command::new("mkfifo")
        .arg(ws.join("trap.fifo"))
        .status()?
        .success();
    assert!(mkfifo_ok, "mkfifo should succeed on Unix");

    let started = Instant::now();
    let fifo_err = dirs.read_regular_file("trap.fifo", 0);
    assert!(matches!(fifo_err, Err(WorkspaceError::PathViolation(_))));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "reading a FIFO must fail immediately without blocking"
    );

    let cancelled = CancelToken::new();
    cancelled.cancel();
    let dummy_client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:9", "tok"))?;
    let pull_err = pull_blob(
        Arc::clone(&dirs),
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
        Arc::clone(&dirs),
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

#[derive(Debug, Clone)]
pub(crate) struct CapturedInfer {
    pub(crate) system_text: String,
    pub(crate) items_text: String,
}

pub(crate) struct ScriptedOracle {
    pub(crate) turns: RwLock<VecDeque<Vec<CapabilityCall>>>,
    pub(crate) captured: RwLock<Vec<CapturedInfer>>,
}

impl ScriptedOracle {
    pub(crate) fn new(turns: Vec<Vec<CapabilityCall>>) -> Self {
        Self {
            turns: RwLock::new(turns.into()),
            captured: RwLock::new(Vec::new()),
        }
    }

    pub(crate) fn take_captured(&self) -> Vec<CapturedInfer> {
        std::mem::take(
            &mut *self
                .captured
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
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

fn collect_parts_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(Part::as_text)
        .collect::<Vec<_>>()
        .join("\n")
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
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let system_text = collect_parts_text(&req.context.system);
        let mut item_chunks = Vec::new();
        for item in &req.context.items {
            match item {
                EventKind::User { parts, .. } => item_chunks.push(collect_parts_text(parts)),
                EventKind::Assistant(turn) => item_chunks.push(collect_parts_text(&turn.parts)),
                EventKind::CapabilityResult { parts, .. } => {
                    item_chunks.push(collect_parts_text(parts));
                }
            }
        }
        self.captured
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(CapturedInfer {
                system_text,
                items_text: item_chunks.join("\n"),
            });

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
struct TrackedWorkspaceHandler {
    inner: Arc<WorkspaceManager>,
    proc_calls_entered: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(unix)]
#[async_trait]
impl sdk::ExtensionHandler for TrackedWorkspaceHandler {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.inner.on_registered(epoch, reconnected).await;
    }

    async fn on_disconnected(&self, will_retry: bool) {
        self.inner.on_disconnected(will_retry).await;
    }

    async fn on_config_changed(&self, config: Arc<proto::ExtensionConfigSnapshot>) {
        self.inner.on_config_changed(config).await;
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: sdk::ExtensionCallContext,
    ) -> Result<proto::CapabilityOutput, sdk::ExtensionHandlerError> {
        if name == "proc" {
            self.proc_calls_entered
                .fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        self.inner.invoke_capability(group, name, args, ctx).await
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: proto::hook::HookInput,
        ctx: sdk::ExtensionCallContext,
    ) -> Result<proto::hook::HookOutput, sdk::ExtensionHandlerError> {
        self.inner.invoke_hook(hook_id, input, ctx).await
    }

    async fn on_signal(&self, signal: proto::signal::Signal, ctx: sdk::ExtensionSignalContext) {
        self.inner.on_signal(signal, ctx).await;
    }

    async fn on_signal_lagged(&self, channel: proto::signal::SignalChannel, skipped: u64) {
        self.inner.on_signal_lagged(channel, skipped).await;
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: sdk::ExtensionCallContext,
    ) -> Result<Value, sdk::ExtensionHandlerError> {
        self.inner
            .invoke_control(namespace, action, payload, ctx)
            .await
    }
}

#[cfg(unix)]
pub(crate) struct SidecarE2eHarness {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) bundle: StorageBundle,
    pub(crate) endpoint: String,
    pub(crate) admin: OMachineClient,
    pub(crate) sidecar_token: String,
    pub(crate) manager: Arc<WorkspaceManager>,
    pub(crate) proc_calls_entered: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) ext_shutdown: CancelToken,
    pub(crate) ext_task: tokio::task::JoinHandle<()>,
    pub(crate) server: GatewayServer,
    pub(crate) server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

#[cfg(unix)]
fn build_sidecar_extension_permissions(ext_id: ExtensionId) -> ExtensionPermissions {
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    perms.upcalls.insert(UpcallKind::Hook);
    perms.upcalls.insert(UpcallKind::Control);
    perms.upcalls.insert(UpcallKind::Signal);
    perms.hook_points.insert(HookPoint::BeforeInfer);
    perms
        .control_provide
        .insert(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned());
    perms
        .signal_emit
        .insert(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned());
    perms.syscalls.insert(SyscallScope::Storage);
    perms.syscalls.insert(SyscallScope::CapabilityInvoke);
    perms
}

#[cfg(unix)]
impl SidecarE2eHarness {
    pub(crate) async fn start(
        root: &std::path::Path,
        oracle: Arc<dyn Oracle>,
        bundle: StorageBundle,
    ) -> Result<Self, Box<dyn Error>> {
        let default_ws = root.join("default_ws");
        let spool_dir = root.join("spools");
        std::fs::create_dir_all(&default_ws)?;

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
        let sidecar_token = "tok_sidecar_cloud_ws".to_owned();
        kernel.gateway().set_memory_token(
            &sidecar_token,
            TokenPolicy::extension(build_sidecar_extension_permissions(sidecar_ext_id))
                .with_label("cloud-sidecar"),
        )?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let server_handle = server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

        let admin = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;
        let sidecar_client = OMachineClient::new(ClientConfig::new(&endpoint, &sidecar_token))?;

        let manager = Arc::new(WorkspaceManager::new(WorkspaceConfig {
            source_id: sidecar_source.clone(),
            default_workdir: default_ws,
            custom_claim: None,
            spool_dir,
            skills_dir: None,
            omachine: Some(sidecar_client.clone()),
            allow_skill_write: false,
            child_env: capture_sanitized_child_env(&[]),
            mirror_profile: MirrorProfile::Global,
            sandbox_mode: SandboxMode::Auto,
            self_exe: Some(std::path::PathBuf::from(env!(
                "CARGO_BIN_EXE_oms-ext-workspace"
            ))),
            reap_on_bot_close: true,
            control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
            limits: test_limits(),
        })?);
        manager.sync_persisted_workspaces().await?;

        let registration =
            ExtensionRegistration::new(Source::new(sidecar_source.clone(), "extension"))
                .with_capability_groups(manager.capability_groups())
                .with_hooks(manager.hooks())
                .with_signal_filter(SignalFilter::topics([SignalTopic::Bots]))
                .with_signal_specs(manager.signal_specs())
                .with_control_services(manager.control_services());
        let ext_client = ExtensionClient::connect(sidecar_client, registration);
        manager.set_extension_sender(ext_client.sender());
        let ext_shutdown = CancelToken::new();
        let ext_shutdown_bg = ext_shutdown.clone();
        let proc_calls_entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tracked = Arc::new(TrackedWorkspaceHandler {
            inner: Arc::clone(&manager),
            proc_calls_entered: Arc::clone(&proc_calls_entered),
        });
        let ext_task = tokio::spawn(async move {
            ext_client.run(tracked, ext_shutdown_bg).await;
        });

        wait_until(
            Duration::from_secs(10),
            "sidecar registration on WS /v1/extension",
            || async {
                Ok(kernel
                    .gateway()
                    .extension_session_epoch(&sidecar_source)
                    .is_some()
                    .then_some(()))
            },
        )
        .await?;

        Ok(Self {
            kernel,
            bundle,
            endpoint,
            admin,
            sidecar_token,
            manager,
            proc_calls_entered,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    pub(crate) async fn wait_bot_idle(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<proto::event::Event>, Box<dyn Error>> {
        wait_until(
            Duration::from_secs(15),
            "bot workspace pipeline to finish",
            || async {
                let events_now = self
                    .bundle
                    .events
                    .list_since(Timeline::Bot(bot_id.as_str()), 0, 200)
                    .await?;
                let saw_final_turn = events_now
                    .iter()
                    .any(|e| matches!(&e.kind, EventKind::Assistant(t) if t.calls.is_empty()));
                if saw_final_turn
                    && let Some(rec) = self.kernel.bots().get(bot_id).await?
                    && rec.status == BotStatus::Idle
                {
                    return Ok(Some(events_now));
                }
                Ok(None)
            },
        )
        .await
    }

    pub(crate) async fn shutdown(self) {
        self.ext_shutdown.cancel();
        let _ = self.ext_task.await;
        self.manager.shutdown().await;
        self.server.shutdown();
        let _ = self.server_task.await;
    }
}

#[cfg(unix)]
fn build_blob_pipeline_scripted_oracle(
    sidecar_source: &SourceId,
    input_blob_id: &BlobId,
) -> Arc<ScriptedOracle> {
    let pull_ws =
        encode_remote_capability_name(sidecar_source, DEFAULT_WORKSPACE_GROUP, "pull_blob");
    let exec_ws = encode_remote_capability_name(sidecar_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let push_ws =
        encode_remote_capability_name(sidecar_source, DEFAULT_WORKSPACE_GROUP, "push_blob");

    Arc::new(ScriptedOracle::new(vec![
        vec![CapabilityCall::new(
            "c1",
            pull_ws,
            json!({
                "blob_id": input_blob_id.to_string(),
                "path": "data/input.csv"
            }),
        )],
        vec![CapabilityCall::new(
            "c2",
            exec_ws.clone(),
            json!({
                "cmd": "wc -l < data/input.csv > data/count.txt && cp seed.png data/chart.png && cat data/count.txt"
            }),
        )],
        vec![CapabilityCall::new(
            "c3",
            push_ws.clone(),
            json!({ "path": "data/chart.png" }),
        )],
        vec![CapabilityCall::new(
            "c3b",
            push_ws,
            json!({ "path": "data/chart.png", "attach": true }),
        )],
        vec![CapabilityCall::new(
            "c4",
            exec_ws.clone(),
            json!({ "cmd": "sleep 60", "background": true }),
        )],
        Vec::new(),
        vec![CapabilityCall::new(
            "c5",
            exec_ws,
            json!({ "cmd": "sleep 60", "background": true }),
        )],
        Vec::new(),
    ]))
}

#[cfg(unix)]
#[tokio::test]
async fn extension_plane_e2e_multi_workspace_blob_pipeline_bot_ownership_and_close_reap()
-> TestResult {
    let tmp = tempdir()?;
    let ws_a = tmp.path().join("proj_a");
    let ws_b = tmp.path().join("proj_b");
    std::fs::create_dir_all(&ws_a)?;
    std::fs::create_dir_all(&ws_b)?;
    std::fs::write(ws_a.join("seed.png"), TINY_PNG)?;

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
    let oracle = build_blob_pipeline_scripted_oracle(&sidecar_source, &input_blob_id);
    let h = SidecarE2eHarness::start(tmp.path(), oracle, bundle).await?;
    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);

    assert!(
        ws_ctrl
            .workspace_upsert(&WorkspaceUpsertRequest {
                workspace_id: "proj-a".to_owned(),
                name: Some("Project A".to_owned()),
                root: Some(ws_a),
                extra_dirs: Vec::new(),
                create_if_missing: false,
            })
            .await?
            .created
    );
    assert!(
        ws_ctrl
            .workspace_upsert(&WorkspaceUpsertRequest {
                workspace_id: "proj-b".to_owned(),
                name: Some("Project B".to_owned()),
                root: Some(ws_b),
                extra_dirs: Vec::new(),
                create_if_missing: false,
            })
            .await?
            .created
    );
    assert_eq!(ws_ctrl.status().await?.workspaces.len(), 3);

    let mut labels_a = BTreeMap::new();
    labels_a.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    labels_a.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-a".to_owned());
    let bot_a = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new(
                "ws-bot-a",
                "Process CSV and start background server A",
            )
            .with_labels(labels_a)
            .with_parts(vec![Part::text("Run the workspace pipeline now.")]),
        )
        .await?;
    let events_a = h.wait_bot_idle(&bot_a.id).await?;
    let (uploaded_id, saw_default_attached_png, saw_explicit_attached_png) =
        assert_pipeline_results(&events_a)?;
    assert!(!saw_default_attached_png);
    assert!(saw_explicit_attached_png);
    assert_eq!(
        h.bundle.blobs.get(&uploaded_id).await?.bytes.as_ref(),
        TINY_PNG
    );

    let procs_a_running = ws_ctrl
        .procs(&WorkspaceProcsRequest {
            workspace_id: Some("proj-a".to_owned()),
            bot_id: Some(bot_a.id.clone()),
            state: Some(ProcessState::Running),
        })
        .await?;
    assert_eq!(procs_a_running.procs.len(), 1);
    let bg_proc_id = procs_a_running.procs[0].proc_id.clone();
    assert_eq!(procs_a_running.procs[0].workspace_id, "proj-a");
    assert_eq!(procs_a_running.procs[0].owner.bot_id(), Some(&bot_a.id));

    verify_bot_close_reaping(&h, &bot_a.id, &bg_proc_id).await?;
    h.shutdown().await;
    Ok(())
}

#[cfg(unix)]
async fn verify_bot_close_reaping(
    h: &SidecarE2eHarness,
    primary_bot_id: &BotId,
    primary_bg_proc_id: &str,
) -> TestResult {
    let mut labels_b = BTreeMap::new();
    labels_b.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    labels_b.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-b".to_owned());
    let secondary_bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("ws-bot-b", "Start background server B")
                .with_labels(labels_b)
                .with_parts(vec![Part::text("Start server B.")]),
        )
        .await?;
    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    let _ = h.wait_bot_idle(&secondary_bot.id).await?;
    assert_eq!(ws_ctrl.status().await?.running_procs, 2);

    h.kernel.bots().close(primary_bot_id).await?;
    wait_until(
        Duration::from_secs(10),
        "primary bot processes to be reaped on close",
        || async {
            let report = ws_ctrl
                .procs(&WorkspaceProcsRequest {
                    workspace_id: Some("proj-a".to_owned()),
                    bot_id: Some(primary_bot_id.clone()),
                    state: None,
                })
                .await?;
            Ok(report
                .procs
                .iter()
                .all(|p| p.state != ProcessState::Running)
                .then_some(()))
        },
    )
    .await?;

    let primary_after = ws_ctrl
        .procs(&WorkspaceProcsRequest {
            workspace_id: Some("proj-a".to_owned()),
            bot_id: Some(primary_bot_id.clone()),
            state: None,
        })
        .await?;
    let bg_after = primary_after
        .procs
        .iter()
        .find(|p| p.proc_id == primary_bg_proc_id)
        .ok_or("primary background proc retained after reap")?;
    assert_eq!(bg_after.state, ProcessState::Killed);

    let secondary_after = ws_ctrl
        .procs(&WorkspaceProcsRequest {
            workspace_id: Some("proj-b".to_owned()),
            bot_id: Some(secondary_bot.id.clone()),
            state: None,
        })
        .await?;
    assert_eq!(secondary_after.procs.len(), 1);
    assert_eq!(secondary_after.procs[0].state, ProcessState::Running);

    let kill_secondary = ws_ctrl
        .kill(&WorkspaceKillRequest {
            workspace_id: Some("proj-b".to_owned()),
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
async fn child_home_persists_per_workspace_outside_workspace_while_tmpdir_is_ephemeral()
-> TestResult {
    let tmp = tempdir()?;
    let (pm, dirs_default) = make_local_manager(tmp.path(), test_limits())?;
    let dirs_other = Arc::new(WorkspaceDirs::open_default(
        &tmp.path().join("other_ws"),
        &[],
    )?);
    let cancel = CancelToken::new();

    let first = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            Arc::clone(&dirs_default),
            ExecRequest {
                cmd: "printf 'persisted' > \"$HOME/.tool-cache-marker\" && touch \"$TMPDIR/ephemeral.txt\" && printf '%s\\n%s' \"$HOME\" \"$TMPDIR\"".to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;

    assert_eq!(first.state, ProcessState::Exited);
    assert_eq!(first.exit_code, Some(0));
    let mut lines_1 = first.output.lines();
    let home_1 = lines_1.next().ok_or("missing HOME line in first exec")?;
    let tmp_1 = lines_1.next().ok_or("missing TMPDIR line in first exec")?;

    let ws_canon = std::fs::canonicalize(tmp.path().join("workspace"))?;
    assert_ne!(std::path::Path::new(home_1), ws_canon);
    assert!(!ws_canon.join(".tool-cache-marker").exists());
    assert!(!std::path::Path::new(tmp_1).exists());

    let second = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            dirs_default,
            ExecRequest {
                cmd:
                    "cat \"$HOME/.tool-cache-marker\" && printf '\\n%s\\n%s' \"$HOME\" \"$TMPDIR\""
                        .to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(second.exit_code, Some(0));
    let mut lines_2 = second.output.lines();
    assert_eq!(lines_2.next(), Some("persisted"));
    assert_eq!(lines_2.next(), Some(home_1));
    let tmp_2 = lines_2.next().ok_or("missing TMPDIR line in second exec")?;
    assert_ne!(tmp_1, tmp_2);

    // Distinct logical workspace receives its own isolated $HOME.
    let other_home = pm
        .exec(
            "proj-other",
            dirs_other,
            ExecRequest {
                cmd: "printf '%s' \"$HOME\"".to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_ne!(other_home.output.trim(), home_1);

    pm.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn truncated_spool_path_lives_under_workspace_logs_dir_and_gc_is_per_workspace() -> TestResult
{
    let tmp = tempdir()?;
    let limits = WorkspaceLimits {
        ram_ring_bytes: 8 * 1024,
        inline_output_bytes: 1024,
        max_exited_retained: 1,
        ..test_limits()
    };
    let (pm, dirs) = make_local_manager(tmp.path(), limits)?;
    let other_dirs = Arc::new(WorkspaceDirs::open_default(&tmp.path().join("other"), &[])?);
    let cancel = CancelToken::new();

    let flood = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            Arc::clone(&dirs),
            ExecRequest {
                cmd: "awk 'BEGIN{for(i=1;i<=120;i++) printf \"row-%03d-0123456789abcdef\\n\", i}'"
                    .to_owned(),
                cwd: None,
                yield_ms: Some(10_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(flood.state, ProcessState::Exited);
    assert!(flood.truncated_bytes > 0);
    let spool_path = flood
        .spool_path
        .ok_or("expected spool_path when output is truncated")?;
    let logs_dir = tmp.path().join("spools/default/logs");
    assert!(std::path::Path::new(&spool_path).starts_with(&logs_dir));

    // Activity in another logical workspace does NOT evict `default`'s retained exited log.
    let _other = pm
        .exec(
            "proj-other",
            other_dirs,
            ExecRequest {
                cmd: "echo other-ws".to_owned(),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert!(
        std::path::Path::new(&spool_path).exists(),
        "per-workspace exited retention must not evict default's spool when another workspace runs"
    );

    // Follow-up exec inside `default` reads spool_path before GC evicts it on the next default exit.
    let inspect = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            Arc::clone(&dirs),
            ExecRequest {
                cmd: format!("wc -l < \"{spool_path}\""),
                cwd: None,
                yield_ms: Some(5_000),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(inspect.exit_code, Some(0));
    assert_eq!(inspect.output.trim(), "120");
    assert!(!std::path::Path::new(&spool_path).exists());
    assert!(logs_dir.is_dir());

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
            source_id: spec.source_id.clone(),
            default_workdir: spec.workdir.to_path_buf(),
            custom_claim: None,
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

        wait_until(
            Duration::from_secs(10),
            &format!("workspace node '{}' registration", spec.source_id),
            || async {
                Ok(kernel
                    .gateway()
                    .extension_session_epoch(&spec.source_id)
                    .is_some()
                    .then_some(()))
            },
        )
        .await?;
        Ok(Self {
            manager,
            skills_dir: spec.skills_dir.to_path_buf(),
            shutdown,
            task,
        })
    }

    async fn wait_for_root(&self, expected_root: &str) -> TestResult {
        wait_until(
            Duration::from_secs(10),
            &format!(
                "skills_dir '{}' to sync root '{expected_root}'",
                self.skills_dir.display()
            ),
            || async {
                let status = self.manager.workspace_status();
                let synced = status.synced_root_sha256.as_deref() == Some(expected_root)
                    && status.last_skill_sync_error.is_none();
                Ok(synced.then_some(()))
            },
        )
        .await
    }

    async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
        self.manager.shutdown().await;
    }
}

#[cfg(unix)]
pub(crate) struct BotToolDriver {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) bundle: StorageBundle,
    pub(crate) oracle: Arc<ScriptedOracle>,
    pub(crate) bot_id: BotId,
    next_call: std::sync::atomic::AtomicU64,
}

#[cfg(unix)]
impl BotToolDriver {
    pub(crate) async fn spawn(
        kernel: Arc<Kernel>,
        bundle: StorageBundle,
        oracle: Arc<ScriptedOracle>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::spawn_with_labels(kernel, bundle, oracle, "skill-e2e-bot", BTreeMap::new()).await
    }

    pub(crate) async fn spawn_with_labels(
        kernel: Arc<Kernel>,
        bundle: StorageBundle,
        oracle: Arc<ScriptedOracle>,
        name: &str,
        labels: BTreeMap<String, String>,
    ) -> Result<Self, Box<dyn Error>> {
        let bot = kernel
            .bots()
            .spawn(
                &BotSender::Agent(Caller::Foreground),
                proto::control::BotSpawnRequest::new(name, "Workspace E2E runner")
                    .with_labels(labels),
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

    pub(crate) async fn call_raw(
        &self,
        cap_name: &str,
        args: Value,
    ) -> Result<(bool, String), Box<dyn Error>> {
        let seq = self
            .next_call
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let call_id = format!("ws_e2e_{}_{seq}", self.bot_id.as_str());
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

        let wait_res = wait_until(
            Duration::from_secs(15),
            &format!("Bot capability '{cap_name}' (call_id={call_id})"),
            || async {
                let events = self
                    .bundle
                    .events
                    .list_since(Timeline::Bot(self.bot_id.as_str()), 0, 400)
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
                    let text = parts
                        .iter()
                        .filter_map(Part::as_text)
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(Some((is_error, text)));
                }
                Ok(None)
            },
        )
        .await;
        match wait_res {
            Ok(pair) => Ok(pair),
            Err(err) => {
                let last_status = self
                    .kernel
                    .bots()
                    .get(&self.bot_id)
                    .await?
                    .map(|r| r.status);
                let events = self
                    .bundle
                    .events
                    .list_since(Timeline::Bot(self.bot_id.as_str()), 0, 400)
                    .await?;
                Err(format!(
                    "{err} (status={last_status:?}, events_len={}, tail={:?})",
                    events.len(),
                    events
                        .iter()
                        .rev()
                        .take(4)
                        .map(|e| &e.kind)
                        .collect::<Vec<_>>()
                )
                .into())
            }
        }
    }

    pub(crate) async fn call_text(
        &self,
        cap_name: &str,
        args: Value,
    ) -> Result<String, Box<dyn Error>> {
        let (is_error, text) = self.call_raw(cap_name, args).await?;
        assert!(
            !is_error,
            "capability '{cap_name}' failed in Bot turn: {text}"
        );
        Ok(text)
    }

    pub(crate) async fn call_json(
        &self,
        cap_name: &str,
        args: Value,
    ) -> Result<Value, Box<dyn Error>> {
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
            requires: Vec::new(),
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
        assert!(
            out.starts_with("state=exited workspace=default exit_code=0 "),
            "exec: {out}"
        );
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

    let local_v1 = bot
        .call_text(
            &local_exec,
            json!({ "cmd": "\"$OMACHINE_SKILLS_DIR/live-tool/scripts/calc.sh\"" }),
        )
        .await?;
    assert!(local_v1.contains("\n--- output ---\nV1"));

    let v1_root = kernel.skills().root_sha256();
    remote_node.wait_for_root(&v1_root).await?;
    let remote_v1 = bot
        .call_text(
            &remote_exec,
            json!({ "cmd": "\"$OMACHINE_SKILLS_DIR/live-tool/scripts/calc.sh\"" }),
        )
        .await?;
    assert!(remote_v1.contains("\n--- output ---\nV1"));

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
    assert!(remote_v2.contains("\n--- output ---\nV2"));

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

    let services = admin.runtime().controls().await?;
    assert!(services.iter().any(|s| s.namespace == "workspace"));
    assert!(services.iter().any(|s| s.namespace == "remote-ws"));
    assert!(!services.iter().any(|s| s.namespace == "cap-only-ws"));

    let local_ctrl = WorkspaceControlClient::default_namespace(admin);
    let remote_ctrl = WorkspaceControlClient::new(admin, "remote-ws")?;
    let local_status = local_ctrl.status().await?;
    let remote_status = remote_ctrl.status().await?;
    assert_eq!(
        local_status.workspaces[0].root,
        local_work.canonicalize()?.display().to_string()
    );
    assert!(local_status.allow_skill_write);
    assert_eq!(
        remote_status.workspaces[0].root,
        remote_work.canonicalize()?.display().to_string()
    );
    assert!(!remote_status.allow_skill_write);

    let remote_exec = encode_remote_capability_name(remote_source, "ws", "exec");
    let spawned = bot
        .call_text(
            &remote_exec,
            json!({ "cmd": "sleep 60", "background": true }),
        )
        .await?;
    let proc_id = extract_proc_id(&spawned)?;

    let local_procs = local_ctrl.procs(&WorkspaceProcsRequest::default()).await?;
    assert!(
        !local_procs
            .procs
            .iter()
            .any(|p| p.proc_id == proc_id && p.state == ProcessState::Running)
    );
    let remote_procs = remote_ctrl.procs(&WorkspaceProcsRequest::default()).await?;
    assert!(
        remote_procs
            .procs
            .iter()
            .any(|p| p.proc_id == proc_id && p.state == ProcessState::Running)
    );

    let killed = remote_ctrl
        .kill(&WorkspaceKillRequest {
            workspace_id: Some(DEFAULT_WORKSPACE_ID.to_owned()),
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
pub(crate) fn extract_proc_id(exec_text: &str) -> Result<String, Box<dyn Error>> {
    exec_text
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("proc_id="))
        .map(str::to_owned)
        .ok_or_else(|| format!("missing proc_id in exec output: {exec_text:?}").into())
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
            requires: Vec::new(),
            name: "mcp-remote-kit".to_owned(),
            description: "Remote MCP skill".to_owned(),
            files: vec![sdk::SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: blob.id,
                executable: false,
            }],
        }])
        .await?;

    wait_until(
        Duration::from_secs(10),
        "remote MCP skill mount to converge",
        || async {
            Ok(kernel
                .skills()
                .get("mcp-remote-kit")
                .is_some()
                .then_some(()))
        },
    )
    .await?;
    let mounted_root = kernel.skills().root_sha256();
    local_node.wait_for_root(&mounted_root).await?;
    remote_node.wait_for_root(&mounted_root).await?;

    for dir in [&local_node.skills_dir, &remote_node.skills_dir] {
        let content = std::fs::read_to_string(dir.join("mcp-remote-kit/SKILL.md"))?;
        assert!(content.contains("# MCP Remote Kit"));
    }

    mcp_conn.close().await;
    wait_until(
        Duration::from_secs(10),
        "remote MCP skill unmount to converge",
        || async {
            Ok(kernel
                .skills()
                .get("mcp-remote-kit")
                .is_none()
                .then_some(()))
        },
    )
    .await?;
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

    wait_until(
        Duration::from_secs(10),
        "oms-ext-workspace --token-file --allow-insecure-http connection",
        || async {
            Ok(kernel
                .gateway()
                .extension_session_epoch(&source_id)
                .is_some()
                .then_some(()))
        },
    )
    .await?;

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
    let pull_ws =
        encode_remote_capability_name(&sidecar_source, DEFAULT_WORKSPACE_GROUP, "pull_blob");
    let exec_ws = encode_remote_capability_name(&sidecar_source, DEFAULT_WORKSPACE_GROUP, "exec");

    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![
            CapabilityCall::new(
                "c_escape",
                pull_ws.clone(),
                json!({
                    "blob_id": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                    "path": "../escape.txt"
                }),
            ),
            CapabilityCall::new(
                "c_missing",
                pull_ws,
                json!({
                    "blob_id": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                    "path": "missing.bin"
                }),
            ),
            CapabilityCall::new(
                "c_typo",
                exec_ws,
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
        escape.starts_with("[path_violation]"),
        "expected [path_violation], got: {escape}"
    );

    let missing = find_text("c_missing").ok_or("missing c_missing")?;
    assert!(
        missing.starts_with("[not_found]"),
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
        CONFIG_KEY_ALLOW_SKILL_WRITE, CONFIG_KEY_DEFAULT_YIELD_MS, WorkspaceFsExportBlobRequest,
        WorkspaceFsListRequest, WorkspaceFsReadRequest, WorkspaceProcGetRequest,
        WorkspaceProcInputRequest, WorkspaceProcLogsRequest,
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
        source_id: ext_source.clone(),
        default_workdir: ws_root,
        custom_claim: None,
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
    manager.sync_persisted_workspaces().await?;

    let registration = ExtensionRegistration::new(Source::new(ext_source.clone(), "extension"))
        .with_name("Workspace Sandbox")
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_capability_groups(manager.capability_groups())
        .with_hooks(manager.hooks())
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

    wait_until(
        Duration::from_secs(10),
        "workspace extension registration",
        || async {
            Ok(kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some()
                .then_some(()))
        },
    )
    .await?;

    // 1. Self-discovery: Control Plane actions with input schemas + custom SignalSpecs.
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
    for expected_action in [
        "workspace.list",
        "workspace.upsert",
        "workspace.remove",
        "proc.logs",
    ] {
        assert!(
            ws_svc
                .actions
                .iter()
                .find(|a| a.name == expected_action)
                .and_then(|a| a.input_schema.as_ref())
                .is_some(),
            "action '{expected_action}' must publish JSON input_schema"
        );
    }
    let signals = admin.signals().list().await?;
    let expected_sig_contract = proto::SignalContract::new(
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
        proto::ContractVersion::new(1, 0),
    )?;
    for suffix in [
        SIGNAL_SUFFIX_PROC_STARTED,
        SIGNAL_SUFFIX_PROC_EXITED,
        SIGNAL_SUFFIX_SKILLS_SYNCED,
        SIGNAL_SUFFIX_WORKSPACES_CHANGED,
    ] {
        let expected = format!("{DEFAULT_WORKSPACE_CONTROL_NAMESPACE}.{suffix}");
        let spec = signals
            .iter()
            .find(|s| s.name == expected)
            .ok_or_else(|| format!("expected signal '{expected}' in signal.list"))?;
        assert_eq!(
            spec.contract.as_ref(),
            Some(&expected_sig_contract),
            "signal '{expected}' must declare signal:workspace@1.0 contract"
        );
    }

    let ws = WorkspaceControlClient::default_namespace(&admin);

    // 2. Enriched status (probe + limits) and test_config probe.
    let status = ws.status().await?;
    assert_eq!(status.node_id, "workspace");
    assert_eq!(status.workspaces.len(), 1);
    let probe = status.workspaces[0]
        .probe
        .as_ref()
        .ok_or("workspace.status missing workspace probe")?;
    assert!(probe.manifests.iter().any(|m| m == "Cargo.toml"));
    assert_ne!(probe.shell, "");

    let health = ws.test_config().await?;
    assert!(
        health.ok,
        "workspace.test_config failed: {}",
        health.message
    );
    assert_eq!(health.workspaces_checked, 1);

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
    let proc_id = extract_proc_id(&exec_text)?;

    let mut logs_cursor = 0_u64;
    let mut seen_ready = false;
    for _ in 0..20 {
        let chunk = ws
            .proc_logs(&WorkspaceProcLogsRequest {
                proc_id: proc_id.clone(),
                offset: Some(logs_cursor),
                tail_bytes: None,
                max_bytes: Some(4096),
                wait_ms: Some(1_000),
            })
            .await?;
        assert_eq!(chunk.workspace_id, DEFAULT_WORKSPACE_ID);
        logs_cursor = chunk.next_offset;
        if chunk.output.contains("READY") {
            seen_ready = true;
            break;
        }
    }
    assert!(seen_ready, "workspace.proc.logs should stream READY output");

    let input_receipt = ws
        .proc_input(&WorkspaceProcInputRequest {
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
    assert!(streamed.contains("ECHO:hello-client") && streamed.contains("BYE"));

    let detail = ws
        .proc_get(&WorkspaceProcGetRequest {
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
    assert!(bot_proc_text.contains("ECHO:hello-client"));

    let exited_list = ws
        .procs(&WorkspaceProcsRequest {
            workspace_id: None,
            bot_id: Some(driver.bot_id.clone()),
            state: Some(ProcessState::Exited),
        })
        .await?;
    assert_eq!(exited_list.procs.len(), 1);
    let running_list = ws
        .procs(&WorkspaceProcsRequest {
            workspace_id: None,
            bot_id: None,
            state: Some(ProcessState::Running),
        })
        .await?;
    assert_eq!(running_list.procs, Vec::new());

    let started_sig = format!("{DEFAULT_WORKSPACE_CONTROL_NAMESPACE}.{SIGNAL_SUFFIX_PROC_STARTED}");
    let exited_sig = format!("{DEFAULT_WORKSPACE_CONTROL_NAMESPACE}.{SIGNAL_SUFFIX_PROC_EXITED}");
    let mut saw_started = false;
    let mut saw_exited = false;
    for _ in 0..16 {
        let Ok(kernel::signal::SignalRecv::Signal(sig)) =
            tokio::time::timeout(Duration::from_secs(5), sig_sub.recv()).await
        else {
            break;
        };
        if let Signal::Custom(custom) = sig.as_ref() {
            if custom.name == started_sig {
                assert_eq!(
                    custom.payload.get("workspace_id").and_then(Value::as_str),
                    Some(DEFAULT_WORKSPACE_ID)
                );
                saw_started = true;
            } else if custom.name == exited_sig {
                assert_eq!(
                    custom.payload.get("workspace_id").and_then(Value::as_str),
                    Some(DEFAULT_WORKSPACE_ID)
                );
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
            workspace_id: None,
            path: None,
            recursive: true,
            max_depth: Some(3),
            include_hidden: false,
            limit: Some(50),
        })
        .await?;
    assert_eq!(ls.workspace_id, DEFAULT_WORKSPACE_ID);
    assert!(ls.entries.iter().any(|e| e.path == "docs/report.md"));

    let read_txt = ws
        .fs_read(&WorkspaceFsReadRequest {
            workspace_id: None,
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
            workspace_id: None,
            path: "chart.png".to_owned(),
            offset_bytes: 0,
            max_bytes: Some(128),
        })
        .await?;
    assert!(read_bin.is_binary);
    assert!(read_bin.content.is_none());

    let exported = ws
        .fs_export_blob(&WorkspaceFsExportBlobRequest {
            workspace_id: None,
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

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn background_exec_reaps_untracked_unix_grandchild_handles_max_yield_and_sweeps_stale_spools()
-> TestResult {
    use std::os::unix::net::UnixListener;

    let tmp = tempdir()?;
    let spool_dir = tmp.path().join("spools");
    let stale_tmp_file = spool_dir.join("default/tmp/p99/stale.txt");
    let stale_log_file = spool_dir.join("default/logs/p99.log");
    let persistent_home_file = spool_dir.join("default/home/.profile");
    let helper_bin_file = spool_dir.join(".bin/om-call");
    for path in [
        &stale_tmp_file,
        &stale_log_file,
        &persistent_home_file,
        &helper_bin_file,
    ] {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, b"keep-or-sweep")?;
    }

    let omc_root = tempfile::Builder::new().prefix("omcr").tempdir_in("/tmp")?;
    let nonce = u64::from(std::process::id());
    let stale_omc_dir = omc_root.path().join(format!("omc-dead0000{nonce:08x}"));
    let live_omc_dir = omc_root.path().join(format!("omc-live0000{nonce:08x}"));
    std::fs::create_dir_all(&stale_omc_dir)?;
    std::fs::create_dir_all(&live_omc_dir)?;
    {
        let dead_sock = stale_omc_dir.join("s");
        let _ = std::fs::remove_file(&dead_sock);
        let _dead_listener = UnixListener::bind(&dead_sock)?;
    }
    let live_sock = live_omc_dir.join("s");
    let _ = std::fs::remove_file(&live_sock);
    let _live_listener = UnixListener::bind(&live_sock)?;

    let (pm, dirs) =
        make_local_manager_with_stale_root(tmp.path(), test_limits(), omc_root.path())?;
    assert!(
        !stale_tmp_file.exists(),
        "ProcessManager::new must sweep stale spool tmp/ dir"
    );
    assert!(
        !stale_log_file.exists(),
        "ProcessManager::new must sweep stale spool logs/ dir"
    );
    assert!(
        persistent_home_file.exists(),
        "ProcessManager::new must preserve persistent workspace home/ dir"
    );
    assert!(
        helper_bin_file.exists(),
        "ProcessManager::new must preserve .bin/ helper dir"
    );
    assert!(
        !stale_omc_dir.exists(),
        "ProcessManager::new must sweep stale owned /tmp/omc-* dir"
    );
    assert!(
        live_omc_dir.exists(),
        "ProcessManager::new must preserve live bound /tmp/omc-* dir"
    );

    let cancel = CancelToken::new();

    // 1. Extreme `yield_ms = u64::MAX` must clamp cleanly without panicking in Instant::add.
    let clamped = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            Arc::clone(&dirs),
            ExecRequest {
                cmd: "echo clamped-ok".to_owned(),
                cwd: None,
                yield_ms: Some(u64::MAX),
                background: false,
                interactive: false,
                notify_on_exit: None,
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    assert_eq!(clamped.state, ProcessState::Exited);
    assert_eq!(clamped.output.trim(), "clamped-ok");

    // 2. Background exec whose leader exits cleanly after spawning a detached-FD grandchild must
    //    still reap the untracked grandchild via cleanup_residual_tree.
    let bg = pm
        .exec(
            DEFAULT_WORKSPACE_ID,
            dirs,
            ExecRequest {
                cmd: "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > bg_grandchild.pid; exit 0"
                    .to_owned(),
                cwd: None,
                yield_ms: None,
                background: true,
                interactive: false,
                notify_on_exit: Some(false),
            },
            Actor::Foreground,
            &cancel,
            &CancelToken::new(),
            None,
        )
        .await?;
    let proc_id = bg.proc_id.ok_or("expected proc_id for background exec")?;
    let waited = pm
        .proc(
            ProcRequest {
                id: Some(proc_id),
                wait_ms: Some(3_000),
                ..ProcRequest::default()
            },
            &Actor::Foreground,
            &cancel,
            &CancelToken::new(),
        )
        .await?;
    assert_eq!(waited.state, ProcessState::Exited);

    let pid_text = std::fs::read_to_string(tmp.path().join("workspace/bg_grandchild.pid"))?;
    let grandchild_pid: u32 = pid_text.trim().parse()?;
    assert!(
        wait_pid_dead(grandchild_pid).await,
        "untracked Unix grandchild PID {grandchild_pid} must be reaped when background leader exits"
    );

    pm.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn skill_sync_stages_downloads_before_removing_stale_dirs() -> TestResult {
    use om_ext_workspace::skill_sync::SkillSyncer;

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

    let ext_id = ExtensionId::new("skill-stage-ws")?;
    let mut with_storage = ExtensionPermissions::minimal(ext_id.clone());
    with_storage.syscalls.insert(SyscallScope::Storage);
    let token = "tok_skill_stage_test";
    kernel
        .gateway()
        .set_memory_token(token, TokenPolicy::extension(with_storage.clone()))?;

    let alpha_md = bundle
        .blobs
        .put(BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            Bytes::from_static(b"---\nname: alpha\ndescription: Alpha skill\n---\n# Alpha\n"),
        ))
        .await?;
    kernel
        .skills()
        .put(SkillPutRequest {
            name: "alpha".to_owned(),
            description: "Alpha skill".to_owned(),
            files: vec![SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: alpha_md,
                executable: false,
            }],
            content: None,
            requires: Vec::new(),
        })
        .await?;
    let root_v1 = kernel.skills().root_sha256();

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    let server_handle = server.clone();
    let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

    let omachine = OMachineClient::new(ClientConfig::new(&endpoint, token))?;
    let skills_dir = tmp.path().join("skills");
    let syncer = SkillSyncer::start_with_signal_namespace(&skills_dir, omachine, None)?;
    let cancel = CancelToken::new();

    let snap_v1 = syncer.sync_now(&cancel).await?;
    assert_eq!(snap_v1.root_sha256.as_deref(), Some(root_v1.as_str()));
    assert!(skills_dir.join("alpha/SKILL.md").exists());

    // Replace `alpha` with `beta` in cloud catalog, then strip `SyscallScope::Storage` so
    // `skill.list`/`skill.get` succeed while blob downloads fail with HTTP 403.
    let _ = kernel.skills().delete("alpha").await?;
    let beta_md = bundle
        .blobs
        .put(BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            Bytes::from_static(b"---\nname: beta\ndescription: Beta skill\n---\n# Beta\n"),
        ))
        .await?;
    kernel
        .skills()
        .put(SkillPutRequest {
            name: "beta".to_owned(),
            description: "Beta skill".to_owned(),
            files: vec![SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: beta_md,
                executable: false,
            }],
            content: None,
            requires: Vec::new(),
        })
        .await?;
    let root_v2 = kernel.skills().root_sha256();

    kernel.gateway().set_memory_token(
        token,
        TokenPolicy::extension(ExtensionPermissions::minimal(ext_id)),
    )?;
    let failed_sync = syncer.sync_now(&cancel).await;
    assert!(
        failed_sync.is_err(),
        "blob download without SyscallScope::Storage must fail reconcile"
    );
    assert!(
        skills_dir.join("alpha/SKILL.md").exists(),
        "stale local skill `alpha` must remain intact when staging `beta` fails"
    );
    assert!(
        !skills_dir.join("beta").exists(),
        "partially failed skill `beta` must not be committed"
    );

    // Restore Storage permission: next reconcile must commit `beta` and remove stale `alpha`.
    kernel
        .gateway()
        .set_memory_token(token, TokenPolicy::extension(with_storage))?;
    let snap_v2 = syncer.sync_now(&cancel).await?;
    assert_eq!(snap_v2.root_sha256.as_deref(), Some(root_v2.as_str()));
    assert!(!skills_dir.join("alpha").exists());
    assert!(skills_dir.join("beta/SKILL.md").exists());

    syncer.shutdown().await;
    server.shutdown();
    let _ = server_task.await;
    Ok(())
}
