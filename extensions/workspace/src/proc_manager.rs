// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Node-wide managed workspace process lifecycle engine ([`ProcessManager`]) powering `exec` and
//! `proc` across all logical workspaces on a node:
//! - Single monotonic `proc_id` sequence (`p1`, `p2`, ...) across the entire node, eliminating
//!   cross-workspace ID ambiguity and redundant `workspace_id` parameters on `proc.{get,logs,input}`.
//! - Strict per-workspace runtime isolation under `<spool_dir>/<workspace_id>/{home,logs,tmp}` and
//!   per-workspace concurrency/retention budgets.
//! - Unforgeable [`Actor`] ownership tracking: Bot-side `proc` listing and inspection/control are
//!   strictly scoped to `entry.owner == caller`, while Control Plane RPCs keep operator visibility.
//! - Instant return on fast process exit, seamless background handoff past `yield_ms`, incremental
//!   cursor reads with zero-busy-poll `wait_ms` wakeups, and graceful process-tree termination.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use proto::event::{Part, Priority};
use proto::{Actor, BotId};
use rand::Rng as _;
use sdk::{CancelToken, ExtensionCallContext, OMachineClient};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::call_bridge::{CallBridge, CallSessionLease, MaterializedCallBin, ensure_private_dir};
use crate::contract::{
    DEFAULT_CLIENT_READ_MAX_BYTES, DEFAULT_PROC_LOGS_TAIL_BYTES, MAX_CLIENT_READ_BYTES,
    MAX_PROC_LOGS_WAIT_MS, MAX_YIELD_MS, ProcessCounts, ProcessState, ProcessSummary, Result,
    SIGNAL_SUFFIX_PROC_EXITED, SIGNAL_SUFFIX_PROC_STARTED, SandboxMode, WorkspaceError,
    WorkspaceLimits, WorkspaceProcDetail, WorkspaceProcInputResponse, WorkspaceProcLogsRequest,
    WorkspaceProcLogsResponse,
};
use crate::env::prepend_path_dir;
use crate::path::WorkspaceDirs;
use crate::platform::{
    ExitDiagnostics, LaunchSpec, cleanup_residual_tree, diagnose_exit, spawn_child, terminate_tree,
};
use crate::spool::{DiskSpoolWriter, OutputSpool, SpoolConfig};

/// Construction configuration for the node-wide [`ProcessManager`].
#[derive(Debug, Clone)]
pub struct ProcessManagerConfig {
    /// Private root directory for per-workspace `$HOME`, log spools, and child `TMPDIR`.
    pub spool_dir: PathBuf,
    /// Optional read-only synced skills directory exposed as `$OMACHINE_SKILLS_DIR`.
    pub skills_dir: Option<PathBuf>,
    /// Sanitized baseline environment variables inherited by spawned child commands.
    pub child_env: BTreeMap<String, String>,
    /// Desired OS sandbox posture.
    pub sandbox_mode: SandboxMode,
    /// Optional path to `oms-ext-workspace` enabling Linux zero-`unsafe` self-reexec `_exec-child`.
    pub self_exe: Option<PathBuf>,
    /// Optional real host user `$HOME` captured once at startup (macOS red-line denies & `RUSTUP_HOME`).
    pub host_home: Option<PathBuf>,
    /// Optional per-user macOS Darwin temp/cache directories captured once at startup.
    pub darwin_temp_dirs: Vec<PathBuf>,
    /// Operational limits (`0` / `None` = unlimited by default).
    pub limits: WorkspaceLimits,
}

/// Parsed input arguments for the `exec` capability.
#[derive(Debug, Clone, Deserialize)]
pub struct ExecRequest {
    /// Shell command string executed inside the confined workspace.
    pub cmd: String,
    /// Optional working directory: relative to primary workspace root or absolute path inside the workspace.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional synchronous yield window in milliseconds (`None` uses `limits.default_yield_ms`).
    #[serde(default)]
    pub yield_ms: Option<u64>,
    /// When `true`, launches immediately into background and returns `proc_id`.
    #[serde(default)]
    pub background: bool,
    /// When `true`, keeps `stdin` open as a writable pipe (automatically enabled if `background` is `true`).
    #[serde(default)]
    pub interactive: bool,
    /// When `Some(false)`, disables automatic exit wakeup to the owning Bot on background completion
    /// (defaults to `true` when handed off to background; ignored for synchronous completions).
    #[serde(default)]
    pub notify_on_exit: Option<bool>,
}

/// Structured output returned by `exec`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResponse {
    /// Lifecycle state when `exec` returned (`Exited`, `Killed`, or `Running` on handoff).
    pub state: ProcessState,
    /// Logical workspace where the command ran.
    pub workspace_id: String,
    /// Working directory where the command ran (`"."`, relative path, or canonical `extra_dir` path).
    pub cwd: String,
    /// Assigned process identifier (always present when `state == ProcessState::Running`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_id: Option<String>,
    /// Normal process exit code when exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Unix termination signal number when killed by a signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// `true` when Linux cgroup diagnostics indicate an OOM kill.
    #[serde(default, skip_serializing_if = "is_false")]
    pub oom_killed: bool,
    /// Wall-clock duration elapsed in milliseconds.
    pub elapsed_ms: u64,
    /// Milliseconds since the last observed output byte (useful when deciding whether a running
    /// command is idle/listening vs actively compiling).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub silent_for_ms: u64,
    /// Bounded UTF-8 output captured so far.
    pub output: String,
    /// Middle output bytes omitted from `output` due to the inline budget.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub truncated_bytes: u64,
    /// Bytes dropped from the private disk spool after hitting `max_spool_file_bytes`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dropped_bytes: u64,
    /// Optional private on-disk spool log file path when spooling is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_path: Option<String>,
    /// Optional reason why `exec` returned while still running (`"background"`, `"yield_timeout"`, or `"detached"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_reason: Option<String>,
}

/// Parsed input arguments for the `proc` capability.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct ProcRequest {
    /// Target process ID; when omitted, lists active and retained processes owned by the caller.
    #[serde(default)]
    pub id: Option<String>,
    /// Optional text written into the process's `stdin` pipe.
    #[serde(default)]
    pub input: Option<String>,
    /// When `true`, closes `stdin` after writing `input` (or immediately if `input` is omitted).
    #[serde(default)]
    pub eof: bool,
    /// Optional wait duration in milliseconds for new output or process exit (`0` = immediate poll).
    #[serde(default)]
    pub wait_ms: Option<u64>,
    /// When `true`, terminates the process tree (`SIGTERM -> SIGKILL` / `JobObject`).
    #[serde(default)]
    pub kill: bool,
}

/// Structured output returned by `proc` when targeting a specific `id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcResponse {
    /// Target process ID.
    pub proc_id: String,
    /// Logical workspace where this process was spawned.
    pub workspace_id: String,
    /// Unforgeable calling [`Actor`] that spawned this process.
    pub owner: Actor,
    /// Current lifecycle state.
    pub state: ProcessState,
    /// Normal exit code when terminated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Termination signal number on Unix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// `true` when Linux cgroup diagnostics indicate an OOM kill.
    #[serde(default, skip_serializing_if = "is_false")]
    pub oom_killed: bool,
    /// Elapsed wall-clock runtime in milliseconds.
    pub elapsed_ms: u64,
    /// Milliseconds since the last observed output byte.
    pub silent_for_ms: u64,
    /// Fresh incremental UTF-8 output emitted since the previous cursor position.
    pub output: String,
    /// Bytes skipped because the bounded RAM ring wrapped before polling.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub skipped_bytes: u64,
    /// `true` when more buffered unread bytes remain immediately available.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_more: bool,
    /// Bytes dropped from the on-disk spool after hitting `max_spool_file_bytes`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dropped_bytes: u64,
    /// Whether `stdin` pipe is currently open for writes.
    pub stdin_open: bool,
    /// Optional private on-disk spool log path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_path: Option<String>,
    /// Optional reason why `proc(wait_ms=...)` returned early while still running (e.g. `"detached"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_reason: Option<String>,
}

const MAX_FULL_COMMAND_CHARS: usize = 4_096;
const EXIT_NOTIFY_TAIL_BYTES: usize = 4_096;

#[derive(Debug, Clone, Copy)]
struct ProcessSnapshot {
    state: ProcessState,
    exit_code: Option<i32>,
    signal: Option<i32>,
    oom_killed: bool,
    finished_at: Option<Instant>,
    finished_at_ms: Option<i64>,
    handed_off_to_background: bool,
    exit_notified: bool,
    active_proc_waiters: usize,
}

struct ProcessEntry {
    proc_id: String,
    workspace_id: String,
    owner: Actor,
    pid: Option<u32>,
    command_preview: String,
    full_command: String,
    cwd_display: String,
    started_at: Instant,
    started_at_ms: i64,
    spool: Arc<OutputSpool>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    stdin_open: Arc<AtomicBool>,
    notify_on_exit: bool,
    killed_by_caller: AtomicBool,
    state: Arc<Mutex<ProcessSnapshot>>,
    exit_notify: Arc<Notify>,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
    temp_dir: PathBuf,
}

impl ProcessEntry {
    fn snapshot(&self) -> ProcessSnapshot {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn elapsed_ms(&self) -> u64 {
        let snap = self.snapshot();
        let dur = snap.finished_at.map_or_else(
            || self.started_at.elapsed(),
            |end| end.saturating_duration_since(self.started_at),
        );
        u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
    }

    fn summary(&self) -> ProcessSummary {
        let snap = self.snapshot();
        let (total_output_bytes, dropped_bytes) = self.spool.byte_counters();
        ProcessSummary {
            workspace_id: self.workspace_id.clone(),
            proc_id: self.proc_id.clone(),
            owner: self.owner.clone(),
            pid: self.pid,
            command: self.command_preview.clone(),
            cwd: self.cwd_display.clone(),
            state: snap.state,
            exit_code: snap.exit_code,
            signal: snap.signal,
            oom_killed: snap.oom_killed,
            elapsed_ms: self.elapsed_ms(),
            silent_for_ms: self.spool.silent_for_ms(),
            total_output_bytes,
            dropped_bytes,
            stdin_open: self.stdin_open.load(Ordering::Acquire),
            spool_path: self.spool.spool_path().map(|p| p.display().to_string()),
        }
    }

    fn trigger_kill(&self) -> bool {
        let tx = self
            .kill_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(tx) = tx {
            let _ = tx.send(());
            true
        } else {
            false
        }
    }
}

/// Canonical per-workspace runtime layout under `<spool_dir>/<workspace_id>/`:
/// - `home/`: workspace-scoped persistent `$HOME` (Landlock RW, outside user workdirs)
/// - `logs/`: workspace-scoped spool log directory (Landlock RO for this workspace's children)
/// - `tmp/<proc_id>/`: per-process scratch directory (`TMPDIR`, Landlock RW per process)
#[derive(Debug, Clone)]
struct WorkspaceRuntimeDirs {
    home_dir: PathBuf,
    logs_dir: PathBuf,
    tmp_root: PathBuf,
}

impl WorkspaceRuntimeDirs {
    fn for_workspace(spool_dir: &Path, workspace_id: &str) -> Self {
        let base = spool_dir.join(workspace_id);
        Self {
            home_dir: base.join("home"),
            logs_dir: base.join("logs"),
            tmp_root: base.join("tmp"),
        }
    }

    fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(&self.home_dir)?;
        std::fs::create_dir_all(&self.logs_dir)?;
        std::fs::create_dir_all(&self.tmp_root)?;
        Ok(())
    }

    fn proc_temp_dir(&self, proc_id: &str) -> PathBuf {
        self.tmp_root.join(proc_id)
    }

    fn proc_log_path(&self, proc_id: &str) -> PathBuf {
        self.logs_dir.join(format!("{proc_id}.log"))
    }
}

#[derive(Debug, Clone)]
struct ProcessRuntimePolicy {
    child_env: BTreeMap<String, String>,
    sandbox_mode: SandboxMode,
    limits: WorkspaceLimits,
}

/// Single node-wide process supervisor owning all active and retained child processes across
/// every logical workspace on this node.
pub struct ProcessManager {
    spool_dir: PathBuf,
    skills_dir: Option<PathBuf>,
    self_exe: Option<PathBuf>,
    host_home: Option<PathBuf>,
    darwin_temp_dirs: Vec<PathBuf>,
    call_bin: Option<MaterializedCallBin>,
    call_bridge: Option<Arc<CallBridge>>,
    policy: RwLock<ProcessRuntimePolicy>,
    signal_client: Option<OMachineClient>,
    signal_namespace: Option<String>,
    boot_nonce: u64,
    next_seq: AtomicU64,
    procs: Mutex<HashMap<String, Arc<ProcessEntry>>>,
}

impl std::fmt::Debug for ProcessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sandbox_mode = self.current_policy().sandbox_mode;
        f.debug_struct("ProcessManager")
            .field("spool_dir", &self.spool_dir)
            .field("sandbox_mode", &sandbox_mode)
            .finish_non_exhaustive()
    }
}

impl ProcessManager {
    /// Creates a node-wide [`ProcessManager`], sweeping any stale per-process `tmp/`/`logs/`
    /// directories and dead owned `/tmp/omc-*` fallback socket directories left by prior runs.
    #[must_use]
    pub fn new(config: ProcessManagerConfig) -> Self {
        Self::new_with_stale_socket_root(config, Path::new("/tmp"))
    }

    /// Creates a node-wide [`ProcessManager`] using `stale_socket_root` instead of `/tmp` when
    /// sweeping dead `omc-*` fallback socket directories.
    #[must_use]
    pub fn new_with_stale_socket_root(
        config: ProcessManagerConfig,
        stale_socket_root: &Path,
    ) -> Self {
        sweep_stale_runtime_dirs(&config.spool_dir, stale_socket_root);
        let mut nonce_bytes = [0_u8; 8];
        rand::rng().fill_bytes(&mut nonce_bytes);
        Self {
            spool_dir: config.spool_dir,
            skills_dir: config.skills_dir,
            self_exe: config.self_exe,
            host_home: config.host_home,
            darwin_temp_dirs: config.darwin_temp_dirs,
            call_bin: None,
            call_bridge: None,
            policy: RwLock::new(ProcessRuntimePolicy {
                child_env: config.child_env,
                sandbox_mode: config.sandbox_mode,
                limits: config.limits,
            }),
            signal_client: None,
            signal_namespace: None,
            boot_nonce: u64::from_be_bytes(nonce_bytes),
            next_seq: AtomicU64::new(0),
            procs: Mutex::new(HashMap::new()),
        }
    }

    /// Attaches an authenticated [`OMachineClient`] and signal namespace (e.g. `"workspace"` or
    /// `"workspace-macbook"`) for best-effort `<ns>.proc.*` Signal Bus broadcasts and `notify_on_exit`
    /// Bot wakeups.
    #[must_use]
    pub fn with_signal_client(
        mut self,
        client: Option<OMachineClient>,
        namespace: Option<String>,
    ) -> Self {
        self.signal_client = client;
        self.signal_namespace = namespace;
        self
    }

    /// Attaches the materialized `om-call` helper directory prepended to child `PATH` and Landlock RO.
    #[must_use]
    pub(crate) fn with_call_bin(mut self, bin: Option<MaterializedCallBin>) -> Self {
        self.call_bin = bin;
        self
    }

    /// Attaches the process-isolated [`CallBridge`] supplying ephemeral per-process `om-call`
    /// transport credentials to Bot `exec` children.
    #[must_use]
    pub(crate) fn with_call_bridge(mut self, bridge: Option<Arc<CallBridge>>) -> Self {
        self.call_bridge = bridge;
        self
    }

    /// Hot-updates limits, sandbox posture, and child environment for future commands without
    /// disrupting currently running background processes.
    pub fn update_policy(
        &self,
        limits: WorkspaceLimits,
        sandbox_mode: SandboxMode,
        child_env: BTreeMap<String, String>,
    ) {
        let max_blob = limits.max_blob_transfer_bytes;
        let mut guard = self
            .policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.limits = limits;
        guard.sandbox_mode = sandbox_mode;
        guard.child_env = child_env;
        drop(guard);
        if let Some(ref bridge) = self.call_bridge {
            bridge.set_max_blob_transfer_bytes(max_blob);
        }
        self.gc_exited();
    }

    fn current_policy(&self) -> ProcessRuntimePolicy {
        self.policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns total running and retained-exited counts across all workspaces on this node.
    #[must_use]
    pub fn counts_all(&self) -> ProcessCounts {
        self.gc_exited();
        let guard = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut counts = ProcessCounts::default();
        for entry in guard.values() {
            if entry.snapshot().state == ProcessState::Running {
                counts.running += 1;
            } else {
                counts.exited += 1;
            }
        }
        counts
    }

    /// Returns running and retained-exited counts for one logical `workspace_id`.
    #[must_use]
    pub fn counts_for_workspace(&self, workspace_id: &str) -> ProcessCounts {
        self.gc_exited();
        let guard = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut counts = ProcessCounts::default();
        for entry in guard.values() {
            if entry.workspace_id != workspace_id {
                continue;
            }
            if entry.snapshot().state == ProcessState::Running {
                counts.running += 1;
            } else {
                counts.exited += 1;
            }
        }
        counts
    }

    /// Returns the number of actively running processes in `workspace_id`.
    #[must_use]
    pub fn running_count_for_workspace(&self, workspace_id: &str) -> usize {
        self.counts_for_workspace(workspace_id).running
    }

    /// Lists active and retained exited processes across this node, optionally filtered by
    /// `workspace_id`, `bot_id`, and/or `state`, sorted newest-first (operator Control Plane view).
    #[must_use]
    pub fn list_procs_filtered(
        &self,
        workspace_filter: Option<&str>,
        bot_filter: Option<&BotId>,
        state_filter: Option<ProcessState>,
    ) -> Vec<ProcessSummary> {
        self.gc_exited();
        let entries: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|entry| workspace_filter.is_none_or(|want| entry.workspace_id == want))
            .filter(|entry| bot_filter.is_none_or(|want| entry.owner.bot_id() == Some(want)))
            .filter(|entry| state_filter.is_none_or(|want| entry.snapshot().state == want))
            .cloned()
            .collect();
        sort_summaries_newest_first(entries)
    }

    /// Lists active and retained exited processes owned strictly by `owner`, sorted newest-first
    /// (Bot-side `proc()` view).
    #[must_use]
    pub fn list_procs_for_actor(&self, owner: &Actor) -> Vec<ProcessSummary> {
        self.gc_exited();
        let entries: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|entry| entry.owner == *owner)
            .cloned()
            .collect();
        sort_summaries_newest_first(entries)
    }

    /// Returns full non-destructive inspection details and an optional trailing output preview
    /// for `proc_id` (operator Control Plane view; never mutates the Bot's incremental cursor).
    pub fn get_proc_detail(&self, proc_id: &str, tail_bytes: usize) -> Result<WorkspaceProcDetail> {
        self.gc_exited();
        let entry = self.lookup_entry(proc_id)?;
        let snap = entry.snapshot();
        let summary = entry.summary();
        let tail = entry.spool.read_tail_readonly(tail_bytes);
        Ok(WorkspaceProcDetail {
            summary,
            full_command: entry.full_command.clone(),
            started_at_ms: entry.started_at_ms,
            finished_at_ms: snap.finished_at_ms,
            tail_preview: tail.text,
            tail_start_offset: tail.start_offset,
            tail_truncated_before: tail.start_offset,
        })
    }

    /// Reads bounded process output logs non-destructively (by tail or logical byte offset), with
    /// optional zero-busy-poll `wait_ms` when streaming live output (`offset >= total_bytes`).
    pub async fn read_proc_logs(
        &self,
        req: &WorkspaceProcLogsRequest,
        cancel: &CancelToken,
    ) -> Result<WorkspaceProcLogsResponse> {
        self.gc_exited();
        let entry = self.lookup_entry(req.proc_id.trim())?;

        if let Some(offset) = req.offset {
            let wait_ms = req.wait_ms.unwrap_or(0).min(MAX_PROC_LOGS_WAIT_MS);
            if wait_ms > 0 {
                wait_for_offset_or_exit(&entry, offset, Duration::from_millis(wait_ms), cancel)
                    .await?;
            }
            let max_bytes = req
                .max_bytes
                .unwrap_or(DEFAULT_CLIENT_READ_MAX_BYTES)
                .clamp(128, MAX_CLIENT_READ_BYTES);
            let slice = entry.spool.read_from_offset_readonly(offset, max_bytes);
            let state = entry.snapshot().state;
            let eof = state != ProcessState::Running && !slice.has_more;
            return Ok(WorkspaceProcLogsResponse {
                workspace_id: entry.workspace_id.clone(),
                proc_id: entry.proc_id.clone(),
                state,
                output: slice.text,
                start_offset: slice.start_offset,
                next_offset: slice.next_offset,
                total_bytes: slice.total_bytes,
                dropped_bytes: slice.dropped_bytes,
                skipped_bytes: slice.skipped_bytes,
                has_more: slice.has_more,
                eof,
            });
        }

        let tail_bytes = req
            .tail_bytes
            .unwrap_or(DEFAULT_PROC_LOGS_TAIL_BYTES)
            .min(MAX_CLIENT_READ_BYTES);
        let slice = entry.spool.read_tail_readonly(tail_bytes);
        let state = entry.snapshot().state;
        let eof = state != ProcessState::Running && !slice.has_more;
        Ok(WorkspaceProcLogsResponse {
            workspace_id: entry.workspace_id.clone(),
            proc_id: entry.proc_id.clone(),
            state,
            output: slice.text,
            start_offset: slice.start_offset,
            next_offset: slice.next_offset,
            total_bytes: slice.total_bytes,
            dropped_bytes: slice.dropped_bytes,
            skipped_bytes: slice.skipped_bytes,
            has_more: slice.has_more,
            eof,
        })
    }

    /// Writes operator stdin bytes and/or closes stdin for `proc_id` without touching the owning
    /// Bot's incremental output cursor.
    pub async fn write_proc_input(
        &self,
        proc_id: &str,
        input: Option<&str>,
        eof: bool,
    ) -> Result<WorkspaceProcInputResponse> {
        if input.is_none() && !eof {
            return Err(WorkspaceError::InvalidArgument(
                "workspace.proc.input requires 'input' and/or 'eof: true'".to_owned(),
            ));
        }
        let entry = self.lookup_entry(proc_id.trim())?;
        if entry.snapshot().state != ProcessState::Running {
            return Err(WorkspaceError::InvalidArgument(format!(
                "process '{}' is no longer running",
                entry.proc_id
            )));
        }
        let mut bytes_written = 0_usize;
        if let Some(text) = input {
            write_entry_stdin(&entry, text.as_bytes()).await?;
            bytes_written = text.len();
        }
        if eof {
            close_entry_stdin(&entry).await;
        }
        let summary = entry.summary();
        Ok(WorkspaceProcInputResponse {
            stdin_closed: !summary.stdin_open,
            proc: summary,
            bytes_written,
        })
    }

    fn lookup_entry(&self, proc_id: &str) -> Result<Arc<ProcessEntry>> {
        if proc_id.is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "missing 'proc_id'".to_owned(),
            ));
        }
        self.procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(proc_id)
            .cloned()
            .ok_or_else(|| WorkspaceError::NotFound(format!("process '{proc_id}' not found")))
    }

    /// Executes `req` inside `workspace_id` / `dirs` under unforgeable `owner`, returning
    /// immediately on completion or handing off to background after `yield_ms` (or immediately
    /// when `req.background == true`).
    #[allow(clippy::too_many_arguments)]
    pub async fn exec(
        &self,
        workspace_id: &str,
        dirs: Arc<WorkspaceDirs>,
        req: ExecRequest,
        owner: Actor,
        cancel: &CancelToken,
        detach: &CancelToken,
        progress_ctx: Option<&ExtensionCallContext>,
    ) -> Result<ExecResponse> {
        let policy = self.current_policy();
        let (entry, spool_path) = self
            .spawn_managed_entry(workspace_id, &dirs, &req, owner, &policy)
            .await?;

        if req.background {
            return Ok(build_running_exec_response(
                &entry,
                &spool_path,
                "background",
                &policy.limits,
            ));
        }

        let yield_dur = policy.limits.resolve_yield_duration(req.yield_ms);
        let outcome = self
            .await_sync_completion(
                &entry,
                yield_dur,
                cancel,
                detach,
                progress_ctx,
                &policy.limits,
            )
            .await?;

        match outcome {
            SyncWaitOutcome::Exited => {
                self.gc_exited();
                Ok(build_exited_exec_response(
                    &entry,
                    &spool_path,
                    &policy.limits,
                ))
            }
            SyncWaitOutcome::YieldedTimeout | SyncWaitOutcome::Detached => {
                let reason = match outcome {
                    SyncWaitOutcome::Detached => "detached",
                    SyncWaitOutcome::YieldedTimeout | SyncWaitOutcome::Exited => "yield_timeout",
                };
                let already_exited = {
                    let mut st = entry
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if st.state == ProcessState::Running {
                        st.handed_off_to_background = true;
                        false
                    } else {
                        true
                    }
                };
                if already_exited {
                    self.gc_exited();
                    return Ok(build_exited_exec_response(
                        &entry,
                        &spool_path,
                        &policy.limits,
                    ));
                }
                Ok(build_running_exec_response(
                    &entry,
                    &spool_path,
                    reason,
                    &policy.limits,
                ))
            }
        }
    }

    /// Handles Bot-side `proc(id, input?, eof?, wait_ms?, kill?)` for a specific process ID,
    /// enforcing strict ownership isolation (`entry.owner == *caller`).
    pub async fn proc(
        &self,
        req: ProcRequest,
        caller: &Actor,
        cancel: &CancelToken,
        detach: &CancelToken,
    ) -> Result<ProcResponse> {
        let Some(id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(WorkspaceError::InvalidArgument(
                "missing 'id' for proc inspect/control".to_owned(),
            ));
        };
        let entry = self.lookup_entry(id)?;
        if entry.owner != *caller {
            return Err(WorkspaceError::Unauthorized(format!(
                "process '{}' belongs to another actor and cannot be accessed by this caller",
                entry.proc_id
            )));
        }
        let limits = self.current_policy().limits;

        let (snap, detached_wait) = if req.kill {
            let _ = self.kill_entry(&entry).await;
            (entry.snapshot(), false)
        } else {
            let waiter_guard = ProcWaiterGuard::enter(&entry);
            let wrote_stdin = req.input.is_some() || req.eof;
            let pre_write_bytes = entry.spool.total_bytes();
            if let Some(ref input) = req.input {
                write_entry_stdin(&entry, input.as_bytes()).await?;
            }
            if req.eof {
                close_entry_stdin(&entry).await;
            }
            let wait_dur = limits.resolve_wait_duration(req.wait_ms);
            let detached = if wait_dur.is_zero() {
                false
            } else {
                let min_bytes = wrote_stdin.then_some(pre_write_bytes);
                wait_for_output_or_exit(&entry, wait_dur, min_bytes, cancel, detach).await?
            };
            (waiter_guard.finish_and_snapshot(), detached)
        };
        let slice = entry
            .spool
            .read_incremental(limits.effective_inline_output_bytes());
        Ok(ProcResponse {
            proc_id: entry.proc_id.clone(),
            workspace_id: entry.workspace_id.clone(),
            owner: entry.owner.clone(),
            state: snap.state,
            exit_code: snap.exit_code,
            signal: snap.signal,
            oom_killed: snap.oom_killed,
            elapsed_ms: entry.elapsed_ms(),
            silent_for_ms: entry.spool.silent_for_ms(),
            output: slice.text,
            skipped_bytes: slice.skipped_bytes,
            has_more: slice.has_more,
            dropped_bytes: slice.dropped_bytes,
            stdin_open: entry.stdin_open.load(Ordering::Acquire),
            spool_path: entry.spool.spool_path().map(|p| p.display().to_string()),
            handoff_reason: (detached_wait && snap.state == ProcessState::Running)
                .then(|| "detached".to_owned()),
        })
    }

    /// Terminates a single actively running process by `proc_id` (optionally scoped to
    /// `workspace_filter`), returning `true` only when it was actively running and terminated.
    pub async fn kill_proc(&self, proc_id: &str, workspace_filter: Option<&str>) -> bool {
        let entry = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(proc_id)
            .cloned();
        let Some(entry) = entry else {
            return false;
        };
        if workspace_filter.is_some_and(|want| entry.workspace_id != want) {
            return false;
        }
        self.kill_entry(&entry).await
    }

    /// Terminates every currently running process owned by `bot_id` (optionally scoped to
    /// `workspace_filter`), returning terminated IDs.
    pub async fn kill_by_bot(&self, bot_id: &BotId, workspace_filter: Option<&str>) -> Vec<String> {
        let running: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|e| {
                e.snapshot().state == ProcessState::Running
                    && e.owner.bot_id() == Some(bot_id)
                    && workspace_filter.is_none_or(|want| e.workspace_id == want)
            })
            .cloned()
            .collect();

        let mut killed = Vec::with_capacity(running.len());
        for entry in running {
            if self.kill_entry(&entry).await {
                killed.push(entry.proc_id.clone());
            }
        }
        killed
    }

    /// Terminates every currently running process belonging to `workspace_id`, returning terminated IDs.
    pub async fn kill_by_workspace(&self, workspace_id: &str) -> Vec<String> {
        self.kill_all_running(Some(workspace_id)).await
    }

    /// Gracefully kills every currently running process matching `workspace_filter` (or node-wide
    /// when `None`), returning terminated IDs.
    pub async fn kill_all_running(&self, workspace_filter: Option<&str>) -> Vec<String> {
        let running: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|e| {
                e.snapshot().state == ProcessState::Running
                    && workspace_filter.is_none_or(|want| e.workspace_id == want)
            })
            .cloned()
            .collect();

        let mut killed = Vec::with_capacity(running.len());
        for entry in running {
            if self.kill_entry(&entry).await {
                killed.push(entry.proc_id.clone());
            }
        }
        killed
    }

    /// Terminates all active processes and removes private spool files across this node.
    pub async fn shutdown(&self) {
        let _ = self.kill_all_running(None).await;
        let drained: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in drained {
            cleanup_entry_files(&entry);
        }
    }

    fn validate_exec_request(
        &self,
        workspace_id: &str,
        dirs: &WorkspaceDirs,
        req: &ExecRequest,
        limits: &WorkspaceLimits,
    ) -> Result<(PathBuf, String)> {
        if req.cmd.trim().is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "exec 'cmd' must not be empty".to_owned(),
            ));
        }

        self.gc_exited();
        if limits.max_concurrent_procs > 0 {
            let running = self.running_count_for_workspace(workspace_id);
            if running >= limits.max_concurrent_procs {
                return Err(WorkspaceError::LimitExceeded(format!(
                    "workspace '{workspace_id}' reached max_concurrent_procs ({})",
                    limits.max_concurrent_procs
                )));
            }
        }

        dirs.resolve_cwd(req.cwd.as_deref())
    }

    #[allow(clippy::too_many_lines)]
    async fn spawn_managed_entry(
        &self,
        workspace_id: &str,
        dirs: &Arc<WorkspaceDirs>,
        req: &ExecRequest,
        owner: Actor,
        policy: &ProcessRuntimePolicy,
    ) -> Result<(Arc<ProcessEntry>, PathBuf)> {
        let (resolved_cwd, cwd_display) =
            self.validate_exec_request(workspace_id, dirs, req, &policy.limits)?;
        let runtime_dirs = WorkspaceRuntimeDirs::for_workspace(&self.spool_dir, workspace_id);
        runtime_dirs.ensure_dirs()?;

        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let proc_id = format!("p{seq}");
        let temp_dir = runtime_dirs.proc_temp_dir(&proc_id);
        let spool_path = runtime_dirs.proc_log_path(&proc_id);
        ensure_private_dir(&temp_dir)?;

        let (child_env, call_session) =
            match self.prepare_child_env_and_session(policy, &owner, dirs, &proc_id, &temp_dir) {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    return Err(err);
                }
            };

        let pipe_stdin = req.interactive || req.background;
        let spawned = match spawn_child(&LaunchSpec {
            command: req.cmd.clone(),
            cwd: resolved_cwd,
            workspace_root: dirs.canonical_root().to_path_buf(),
            extra_dirs: dirs.extra_canonical_roots(),
            home_dir: runtime_dirs.home_dir.clone(),
            temp_dir: temp_dir.clone(),
            spool_logs_dir: Some(runtime_dirs.logs_dir.clone()),
            skills_dir: self.skills_dir.clone(),
            call_bin_dir: self.call_bin.as_ref().map(|b| b.bin_dir.clone()),
            call_bin_target_dir: self.call_bin.as_ref().and_then(|b| b.target_dir.clone()),
            env: child_env,
            pipe_stdin,
            sandbox_mode: policy.sandbox_mode,
            self_exe: self.self_exe.clone(),
            host_home: self.host_home.clone(),
            darwin_temp_dirs: self.darwin_temp_dirs.clone(),
        }) {
            Ok(spawned) => spawned,
            Err(err) => {
                drop(call_session);
                let _ = std::fs::remove_dir_all(&temp_dir);
                return Err(err);
            }
        };
        let pid = spawned.child.id();
        let (spool, disk_writer) =
            open_output_spool(workspace_id, &proc_id, &spool_path, &policy.limits).await;
        let stdout_task = spawned.stdout.map(|stdout| {
            tokio::spawn(Arc::clone(&spool).drain_stream(stdout, disk_writer.clone()))
        });
        let stderr_task = spawned
            .stderr
            .map(|stderr| tokio::spawn(Arc::clone(&spool).drain_stream(stderr, disk_writer)));

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let owner_label = owner.label();
        let entry = build_process_entry(ProcessEntryInit {
            proc_id: proc_id.clone(),
            workspace_id,
            owner,
            pid,
            cmd: &req.cmd,
            cwd_display,
            spool,
            stdin: spawned.stdin,
            pipe_stdin,
            background: req.background,
            notify_on_exit: req.notify_on_exit.unwrap_or(true),
            kill_tx,
            temp_dir,
        });

        self.procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(proc_id.clone(), Arc::clone(&entry));

        emit_proc_started_signal(
            self.signal_client.as_ref(),
            self.signal_namespace.as_deref(),
            &entry,
            req.background,
        );

        tokio::spawn(run_child_supervisor(
            Arc::clone(&entry),
            spawned.child,
            spawned.pre_oom_kill_count,
            stdout_task,
            stderr_task,
            kill_rx,
            call_session,
            self.signal_client.clone(),
            self.signal_namespace.clone(),
            self.boot_nonce,
            SupervisorConfig {
                pipe_drain_grace: Duration::from_millis(policy.limits.pipe_drain_grace_ms),
                kill_grace: Duration::from_millis(policy.limits.kill_grace_ms),
                max_lifetime: policy
                    .limits
                    .max_proc_lifetime_secs
                    .map(Duration::from_secs),
            },
        ));
        info!(
            workspace_id = %workspace_id,
            proc_id = %proc_id,
            owner = %owner_label,
            pid = ?pid,
            background = req.background,
            "workspace process spawned"
        );
        Ok((entry, spool_path))
    }

    fn prepare_child_env_and_session(
        &self,
        policy: &ProcessRuntimePolicy,
        owner: &Actor,
        dirs: &Arc<WorkspaceDirs>,
        proc_id: &str,
        temp_dir: &Path,
    ) -> Result<(BTreeMap<String, String>, Option<CallSessionLease>)> {
        let mut child_env = policy.child_env.clone();
        if let Some(ref call_bin) = self.call_bin {
            let next_path =
                prepend_path_dir(child_env.get("PATH").map(String::as_str), &call_bin.bin_dir);
            child_env.insert("PATH".to_owned(), next_path);
        }
        let call_session = match (&self.call_bridge, owner.bot_id()) {
            (Some(bridge), Some(bot_id)) => {
                let lease = bridge.mint_session(
                    bot_id.clone(),
                    Arc::clone(dirs),
                    proc_id.to_owned(),
                    temp_dir,
                )?;
                lease.inject_env(&mut child_env);
                Some(lease)
            }
            _ => None,
        };
        Ok((child_env, call_session))
    }

    async fn await_sync_completion(
        &self,
        entry: &Arc<ProcessEntry>,
        yield_dur: Duration,
        cancel: &CancelToken,
        detach: &CancelToken,
        progress_ctx: Option<&ExtensionCallContext>,
        limits: &WorkspaceLimits,
    ) -> Result<SyncWaitOutcome> {
        let deadline = bounded_deadline(yield_dur);
        let hb_ms = limits.progress_heartbeat_ms;
        let mut hb_interval = (hb_ms > 0).then(|| {
            let mut iv = tokio::time::interval(Duration::from_millis(hb_ms));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv
        });
        if let Some(ref mut iv) = hb_interval {
            iv.tick().await;
        }

        loop {
            let mut notified = std::pin::pin!(entry.exit_notify.notified());
            notified.as_mut().enable();
            if entry.snapshot().state != ProcessState::Running {
                return Ok(SyncWaitOutcome::Exited);
            }
            if cancel.is_cancelled() {
                let _ = self.kill_entry(entry).await;
                return Err(WorkspaceError::Cancelled);
            }
            if detach.is_cancelled() {
                return Ok(SyncWaitOutcome::Detached);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(SyncWaitOutcome::YieldedTimeout);
            }

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let _ = self.kill_entry(entry).await;
                    return Err(WorkspaceError::Cancelled);
                }
                () = detach.cancelled() => {
                    if entry.snapshot().state != ProcessState::Running {
                        return Ok(SyncWaitOutcome::Exited);
                    }
                    return Ok(SyncWaitOutcome::Detached);
                }
                () = &mut notified => {
                    if entry.snapshot().state != ProcessState::Running {
                        return Ok(SyncWaitOutcome::Exited);
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    if entry.snapshot().state != ProcessState::Running {
                        return Ok(SyncWaitOutcome::Exited);
                    }
                    return Ok(SyncWaitOutcome::YieldedTimeout);
                }
                () = async {
                    if let Some(ref mut iv) = hb_interval {
                        iv.tick().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if let Some(ctx) = progress_ctx {
                        let msg = format!(
                            "running '{}' ({}ms elapsed)",
                            entry.proc_id,
                            entry.elapsed_ms()
                        );
                        let _ = ctx.progress(Some(msg)).await;
                    }
                }
            }
        }
    }

    async fn kill_entry(&self, entry: &Arc<ProcessEntry>) -> bool {
        entry.killed_by_caller.store(true, Ordering::Release);
        close_entry_stdin(entry).await;
        let mut notified = std::pin::pin!(entry.exit_notify.notified());
        notified.as_mut().enable();
        if entry.snapshot().state != ProcessState::Running {
            return false;
        }
        let triggered = entry.trigger_kill();
        let limits = self.current_policy().limits;
        let wait_bound = Duration::from_millis(
            limits
                .kill_grace_ms
                .saturating_add(limits.pipe_drain_grace_ms)
                .saturating_add(2_000),
        );
        let _ = tokio::time::timeout(wait_bound, notified).await;
        triggered
    }

    fn gc_exited(&self) {
        let limits = self.current_policy().limits;
        let ttl = limits.exited_ttl_secs.map(Duration::from_secs);
        let max_keep = limits.max_exited_retained;
        let now = Instant::now();
        let mut to_cleanup = Vec::new();

        {
            let mut guard = self
                .procs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            if let Some(ttl_dur) = ttl {
                let expired: Vec<String> = guard
                    .iter()
                    .filter_map(|(id, e)| {
                        let snap = e.snapshot();
                        if snap.state != ProcessState::Running
                            && snap
                                .finished_at
                                .is_some_and(|t| now.saturating_duration_since(t) > ttl_dur)
                        {
                            Some(id.clone())
                        } else {
                            None
                        }
                    })
                    .collect();
                for id in expired {
                    if let Some(removed) = guard.remove(&id) {
                        to_cleanup.push(removed);
                    }
                }
            }

            if max_keep > 0 {
                let mut exited_by_ws: HashMap<String, Vec<(Instant, String)>> = HashMap::new();
                for (id, e) in guard.iter() {
                    let snap = e.snapshot();
                    if snap.state != ProcessState::Running {
                        exited_by_ws
                            .entry(e.workspace_id.clone())
                            .or_default()
                            .push((snap.finished_at.unwrap_or(e.started_at), id.clone()));
                    }
                }
                for mut exited in exited_by_ws.into_values() {
                    if exited.len() > max_keep {
                        exited.sort_by_key(|a| a.0);
                        let evict_count = exited.len() - max_keep;
                        for (_, id) in exited.into_iter().take(evict_count) {
                            if let Some(removed) = guard.remove(&id) {
                                to_cleanup.push(removed);
                            }
                        }
                    }
                }
            }
        }

        for entry in to_cleanup {
            cleanup_entry_files(&entry);
        }
    }
}

fn sort_summaries_newest_first(entries: Vec<Arc<ProcessEntry>>) -> Vec<ProcessSummary> {
    let mut list: Vec<(Instant, ProcessSummary)> = entries
        .into_iter()
        .map(|e| (e.started_at, e.summary()))
        .collect();
    list.sort_by_key(|a| std::cmp::Reverse(a.0));
    list.into_iter().map(|(_, summary)| summary).collect()
}

async fn open_output_spool(
    workspace_id: &str,
    proc_id: &str,
    spool_path: &Path,
    limits: &WorkspaceLimits,
) -> (
    Arc<OutputSpool>,
    Option<Arc<tokio::sync::Mutex<DiskSpoolWriter>>>,
) {
    let spool = Arc::new(OutputSpool::new(SpoolConfig {
        ram_ring_bytes: limits.effective_ram_ring_bytes(),
        head_preview_bytes: limits.effective_inline_output_bytes() / 3,
        spool_path: Some(spool_path.to_path_buf()),
        max_spool_file_bytes: limits.max_spool_file_bytes,
    }));
    let disk_writer = match DiskSpoolWriter::create(spool_path, limits.max_spool_file_bytes).await {
        Ok(writer) => Some(Arc::new(tokio::sync::Mutex::new(writer))),
        Err(err) => {
            warn!(workspace_id = %workspace_id, proc_id = %proc_id, error = %err, "failed to open disk spool; continuing with RAM ring only");
            None
        }
    };
    (spool, disk_writer)
}

fn build_exited_exec_response(
    entry: &ProcessEntry,
    spool_path: &Path,
    limits: &WorkspaceLimits,
) -> ExecResponse {
    let snap = entry.snapshot();
    let inline = entry
        .spool
        .snapshot_inline(limits.effective_inline_output_bytes());
    ExecResponse {
        state: snap.state,
        workspace_id: entry.workspace_id.clone(),
        cwd: entry.cwd_display.clone(),
        proc_id: None,
        exit_code: snap.exit_code,
        signal: snap.signal,
        oom_killed: snap.oom_killed,
        elapsed_ms: entry.elapsed_ms(),
        silent_for_ms: 0,
        output: inline.text,
        truncated_bytes: inline.truncated_bytes,
        dropped_bytes: inline.dropped_bytes,
        spool_path: (inline.truncated_bytes > 0).then(|| spool_path.display().to_string()),
        handoff_reason: None,
    }
}

fn build_running_exec_response(
    entry: &ProcessEntry,
    spool_path: &Path,
    reason: &str,
    limits: &WorkspaceLimits,
) -> ExecResponse {
    let inline = entry
        .spool
        .snapshot_inline_and_advance_cursor(limits.effective_inline_output_bytes());
    ExecResponse {
        state: ProcessState::Running,
        workspace_id: entry.workspace_id.clone(),
        cwd: entry.cwd_display.clone(),
        proc_id: Some(entry.proc_id.clone()),
        exit_code: None,
        signal: None,
        oom_killed: false,
        elapsed_ms: entry.elapsed_ms(),
        silent_for_ms: entry.spool.silent_for_ms(),
        output: inline.text,
        truncated_bytes: inline.truncated_bytes,
        dropped_bytes: inline.dropped_bytes,
        spool_path: Some(spool_path.display().to_string()),
        handoff_reason: Some(reason.to_owned()),
    }
}

fn emit_proc_started_signal(
    client: Option<&OMachineClient>,
    namespace: Option<&str>,
    entry: &ProcessEntry,
    background: bool,
) {
    let Some(ns) = namespace else {
        return;
    };
    emit_workspace_signal(
        client,
        format!("{ns}.{SIGNAL_SUFFIX_PROC_STARTED}"),
        json!({
            "workspace_id": entry.workspace_id,
            "proc_id": entry.proc_id,
            "owner": entry.owner,
            "pid": entry.pid,
            "command": entry.command_preview,
            "cwd": entry.cwd_display,
            "background": background,
            "started_at_ms": entry.started_at_ms,
        }),
    );
}

enum SyncWaitOutcome {
    Exited,
    YieldedTimeout,
    Detached,
}

struct SupervisorConfig {
    pipe_drain_grace: Duration,
    kill_grace: Duration,
    max_lifetime: Option<Duration>,
}

#[allow(clippy::too_many_arguments)]
async fn run_child_supervisor(
    entry: Arc<ProcessEntry>,
    mut child: Box<dyn process_wrap::tokio::ChildWrapper>,
    pre_oom_kill_count: Option<u64>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    mut kill_rx: oneshot::Receiver<()>,
    mut call_session: Option<CallSessionLease>,
    signal_client: Option<OMachineClient>,
    signal_namespace: Option<String>,
    boot_nonce: u64,
    cfg: SupervisorConfig,
) {
    let lifetime_deadline = cfg.max_lifetime.map(bounded_deadline);

    let (wait_res, was_killed) = tokio::select! {
        biased;
        res = child.wait() => (res, false),
        _ = &mut kill_rx => {
            // Revoke the process's `om-call` session immediately before `kill_grace` so a
            // terminating child cannot execute additional bridge calls during shutdown.
            call_session.take();
            let res = terminate_tree(&mut child, cfg.kill_grace).await;
            (res, true)
        }
        () = async {
            if let Some(deadline) = lifetime_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {
            warn!(workspace_id = %entry.workspace_id, proc_id = %entry.proc_id, "process exceeded max_proc_lifetime_secs; terminating tree");
            call_session.take();
            let res = terminate_tree(&mut child, cfg.kill_grace).await;
            (res, true)
        }
    };

    // Revoke the process's ephemeral `om-call` session immediately once the child ends.
    call_session.take();
    close_entry_stdin(&entry).await;

    drain_pipe_tasks(stdout_task, stderr_task, cfg.pipe_drain_grace).await;
    // Always reap any residual descendants in the process group / JobObject once the leader exits.
    cleanup_residual_tree(&mut child).await;

    let diag = match wait_res {
        Ok(status) => diagnose_exit(status, pre_oom_kill_count, was_killed),
        Err(_) => ExitDiagnostics {
            exit_code: None,
            signal: None,
            oom_killed: false,
        },
    };

    let final_state = if was_killed {
        ProcessState::Killed
    } else {
        ProcessState::Exited
    };
    let (finished_at_ms, should_notify_exit) = record_child_exit(&entry, final_state, diag);

    let _ = std::fs::remove_dir_all(&entry.temp_dir);
    entry.exit_notify.notify_waiters();
    entry.spool.notifier().notify_waiters();

    let (total_output_bytes, dropped_bytes) = entry.spool.byte_counters();
    if let Some(ns) = signal_namespace.as_deref() {
        emit_workspace_signal(
            signal_client.as_ref(),
            format!("{ns}.{SIGNAL_SUFFIX_PROC_EXITED}"),
            json!({
                "workspace_id": entry.workspace_id,
                "proc_id": entry.proc_id,
                "owner": entry.owner,
                "state": final_state,
                "exit_code": diag.exit_code,
                "signal": diag.signal,
                "oom_killed": diag.oom_killed,
                "elapsed_ms": entry.elapsed_ms(),
                "total_output_bytes": total_output_bytes,
                "dropped_bytes": dropped_bytes,
                "finished_at_ms": finished_at_ms,
            }),
        );
    }

    if should_notify_exit
        && let (Actor::Bot { id: bot_id, .. }, Some(client)) =
            (&entry.owner, signal_client.as_ref())
    {
        notify_bot_of_proc_exit(client, bot_id, &entry, final_state, diag, boot_nonce).await;
    }

    info!(
        workspace_id = %entry.workspace_id,
        proc_id = %entry.proc_id,
        owner = %entry.owner,
        exit_code = ?diag.exit_code,
        signal = ?diag.signal,
        oom_killed = diag.oom_killed,
        killed = was_killed,
        elapsed_ms = entry.elapsed_ms(),
        "workspace process finished"
    );
}

async fn drain_pipe_tasks(
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    grace: Duration,
) {
    for maybe_task in [stdout_task, stderr_task] {
        let Some(mut handle) = maybe_task else {
            continue;
        };
        if tokio::time::timeout(grace, &mut handle).await.is_err() {
            handle.abort();
        }
    }
}

async fn write_entry_stdin(entry: &Arc<ProcessEntry>, bytes: &[u8]) -> Result<()> {
    let mut guard = entry.stdin.lock().await;
    let Some(stdin) = guard.as_mut() else {
        return Err(WorkspaceError::InvalidArgument(format!(
            "stdin is not open for process '{}' (start exec with interactive=true or background=true)",
            entry.proc_id
        )));
    };
    stdin.write_all(bytes).await.map_err(|err| {
        WorkspaceError::Process(format!(
            "failed to write stdin for process '{}': {err}",
            entry.proc_id
        ))
    })?;
    stdin.flush().await.map_err(|err| {
        WorkspaceError::Process(format!(
            "failed to flush stdin for process '{}': {err}",
            entry.proc_id
        ))
    })?;
    Ok(())
}

async fn close_entry_stdin(entry: &Arc<ProcessEntry>) {
    let mut guard = entry.stdin.lock().await;
    if let Some(mut stdin) = guard.take() {
        let _ = stdin.shutdown().await;
    }
    entry.stdin_open.store(false, Ordering::Release);
}

async fn wait_for_output_or_exit(
    entry: &Arc<ProcessEntry>,
    wait_dur: Duration,
    min_bytes_after_write: Option<u64>,
    cancel: &CancelToken,
    detach: &CancelToken,
) -> Result<bool> {
    let output_notify = entry.spool.notifier();
    let deadline = bounded_deadline(wait_dur);

    // Register waiters BEFORE checking state/unread buffers so no `notify_waiters()` can be missed.
    let mut out_fut = std::pin::pin!(output_notify.notified());
    out_fut.as_mut().enable();
    let mut exit_fut = std::pin::pin!(entry.exit_notify.notified());
    exit_fut.as_mut().enable();

    if entry.snapshot().state != ProcessState::Running {
        return Ok(false);
    }
    let already_ready = match min_bytes_after_write {
        Some(before) => entry.spool.total_bytes() > before,
        None => entry.spool.has_unread(),
    };
    if already_ready {
        return Ok(false);
    }
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }
    if detach.is_cancelled() {
        return Ok(true);
    }

    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(WorkspaceError::Cancelled),
        () = detach.cancelled() => Ok(true),
        () = &mut exit_fut => Ok(false),
        () = &mut out_fut => Ok(false),
        () = tokio::time::sleep_until(deadline) => Ok(false),
    }
}

async fn wait_for_offset_or_exit(
    entry: &Arc<ProcessEntry>,
    offset: u64,
    wait_dur: Duration,
    cancel: &CancelToken,
) -> Result<()> {
    let output_notify = entry.spool.notifier();
    let deadline = bounded_deadline(wait_dur);

    let mut out_fut = std::pin::pin!(output_notify.notified());
    out_fut.as_mut().enable();
    let mut exit_fut = std::pin::pin!(entry.exit_notify.notified());
    exit_fut.as_mut().enable();

    if entry.snapshot().state != ProcessState::Running || entry.spool.total_bytes() > offset {
        return Ok(());
    }

    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(WorkspaceError::Cancelled),
        () = &mut exit_fut => Ok(()),
        () = &mut out_fut => Ok(()),
        () = tokio::time::sleep_until(deadline) => Ok(()),
    }
}

fn emit_workspace_signal(
    client: Option<&OMachineClient>,
    name: String,
    payload: serde_json::Value,
) {
    let Some(client) = client.cloned() else {
        return;
    };
    tokio::spawn(async move {
        if let Err(err) = client.signals().emit_simple(&name, payload).await {
            debug!(signal = %name, error = %err, "best-effort workspace signal emit skipped");
        }
    });
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn truncate_full_command(cmd: &str, max_chars: usize) -> String {
    if cmd.chars().count() <= max_chars {
        cmd.to_owned()
    } else {
        let mut out: String = cmd.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

struct ProcessEntryInit<'a> {
    proc_id: String,
    workspace_id: &'a str,
    owner: Actor,
    pid: Option<u32>,
    cmd: &'a str,
    cwd_display: String,
    spool: Arc<OutputSpool>,
    stdin: Option<tokio::process::ChildStdin>,
    pipe_stdin: bool,
    background: bool,
    notify_on_exit: bool,
    kill_tx: oneshot::Sender<()>,
    temp_dir: PathBuf,
}

fn build_process_entry(init: ProcessEntryInit<'_>) -> Arc<ProcessEntry> {
    Arc::new(ProcessEntry {
        proc_id: init.proc_id,
        workspace_id: init.workspace_id.to_owned(),
        owner: init.owner,
        pid: init.pid,
        command_preview: truncate_command_preview(init.cmd, 160),
        full_command: truncate_full_command(init.cmd, MAX_FULL_COMMAND_CHARS),
        cwd_display: init.cwd_display,
        started_at: Instant::now(),
        started_at_ms: system_now_ms(),
        spool: init.spool,
        stdin: Arc::new(tokio::sync::Mutex::new(init.stdin)),
        stdin_open: Arc::new(AtomicBool::new(init.pipe_stdin)),
        notify_on_exit: init.notify_on_exit,
        killed_by_caller: AtomicBool::new(false),
        state: Arc::new(Mutex::new(ProcessSnapshot {
            state: ProcessState::Running,
            exit_code: None,
            signal: None,
            oom_killed: false,
            finished_at: None,
            finished_at_ms: None,
            handed_off_to_background: init.background,
            exit_notified: false,
            active_proc_waiters: 0,
        })),
        exit_notify: Arc::new(Notify::new()),
        kill_tx: Mutex::new(Some(init.kill_tx)),
        temp_dir: init.temp_dir,
    })
}

struct ProcWaiterGuard<'a> {
    entry: &'a ProcessEntry,
    active: bool,
}

impl<'a> ProcWaiterGuard<'a> {
    fn enter(entry: &'a ProcessEntry) -> Self {
        entry
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_proc_waiters += 1;
        Self {
            entry,
            active: true,
        }
    }

    fn finish_and_snapshot(mut self) -> ProcessSnapshot {
        let mut st = self
            .entry
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.active_proc_waiters = st.active_proc_waiters.saturating_sub(1);
        if st.state != ProcessState::Running {
            st.exit_notified = true;
        }
        let snap = *st;
        self.active = false;
        snap
    }
}

impl Drop for ProcWaiterGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut st = self
                .entry
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.active_proc_waiters = st.active_proc_waiters.saturating_sub(1);
        }
    }
}

fn record_child_exit(
    entry: &ProcessEntry,
    final_state: ProcessState,
    diag: ExitDiagnostics,
) -> (i64, bool) {
    let finished_at_ms = system_now_ms();
    let mut st = entry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.state = final_state;
    st.exit_code = diag.exit_code;
    st.signal = diag.signal;
    st.oom_killed = diag.oom_killed;
    st.finished_at = Some(Instant::now());
    st.finished_at_ms = Some(finished_at_ms);
    let waiter_observing = st.active_proc_waiters > 0;
    let notify = st.handed_off_to_background
        && entry.notify_on_exit
        && !st.exit_notified
        && !waiter_observing
        && !entry.killed_by_caller.load(Ordering::Acquire);
    if notify || waiter_observing {
        st.exit_notified = true;
    }
    (finished_at_ms, notify)
}

async fn notify_bot_of_proc_exit(
    client: &OMachineClient,
    bot_id: &BotId,
    entry: &ProcessEntry,
    final_state: ProcessState,
    diag: ExitDiagnostics,
    boot_nonce: u64,
) {
    let tail = entry.spool.read_tail_readonly(EXIT_NOTIFY_TAIL_BYTES);
    let mut msg = format!(
        "[background process {} {}] workspace={} elapsed_ms={}",
        entry.proc_id,
        match final_state {
            ProcessState::Exited => "exited",
            ProcessState::Killed => "killed",
            ProcessState::Running => "running",
        },
        entry.workspace_id,
        entry.elapsed_ms(),
    );
    if let Some(code) = diag.exit_code {
        let _ = write!(msg, " exit_code={code}");
    }
    if let Some(sig) = diag.signal {
        let _ = write!(msg, " signal={sig}");
    }
    if diag.oom_killed {
        msg.push_str(" oom_killed=true");
    }
    if tail.start_offset > 0
        && let Some(spool_path) = entry.spool.spool_path()
    {
        let _ = write!(msg, " spool_path={}", spool_path.display());
    }
    if !tail.text.trim().is_empty() {
        msg.push('\n');
        msg.push_str(tail.text.trim_end());
    }
    let talk_req = proto::control::BotTalkRequest {
        bot_id: bot_id.clone(),
        parts: vec![Part::text(msg)],
        priority: Priority::Normal,
        idempotency_key: Some(format!("ws:proc_exit:{boot_nonce:016x}:{}", entry.proc_id)),
    };
    if let Err(err) = client.bots().talk(&talk_req).await {
        debug!(
            bot_id = %bot_id,
            proc_id = %entry.proc_id,
            error = %err,
            "background process exit wakeup skipped"
        );
    }
}

fn bounded_deadline(dur: Duration) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    now.checked_add(dur).unwrap_or_else(|| {
        now.checked_add(Duration::from_millis(MAX_YIELD_MS))
            .unwrap_or(now)
    })
}

fn sweep_stale_runtime_dirs(spool_dir: &Path, stale_socket_root: &Path) {
    if let Ok(entries) = std::fs::read_dir(spool_dir) {
        for entry in entries.flatten() {
            let ws_dir = entry.path();
            if entry
                .file_name()
                .to_str()
                .is_some_and(|s| s.starts_with('.'))
            {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&ws_dir) else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            for sub in ["tmp", "logs"] {
                let target = ws_dir.join(sub);
                if let Ok(sub_meta) = std::fs::symlink_metadata(&target)
                    && sub_meta.is_dir()
                    && !sub_meta.file_type().is_symlink()
                {
                    let _ = std::fs::remove_dir_all(&target);
                }
            }
        }
    }

    #[cfg(unix)]
    if let Some(uid) = current_process_uid(spool_dir) {
        sweep_stale_omc_dirs_in(stale_socket_root, uid);
    }
    #[cfg(not(unix))]
    let _ = stale_socket_root;
}

#[cfg(unix)]
fn current_process_uid(spool_dir: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;
    if let Ok(meta) = std::fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    if let Ok(meta) = std::fs::metadata(spool_dir) {
        return Some(meta.uid());
    }
    if std::fs::create_dir_all(spool_dir).is_ok()
        && let Ok(meta) = std::fs::metadata(spool_dir)
    {
        return Some(meta.uid());
    }
    None
}

#[cfg(unix)]
fn sweep_stale_omc_dirs_in(base_dir: &Path, expected_uid: u32) {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::net::UnixStream;

    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let (is_staging, hex) = if let Some(hex) = name_str.strip_prefix("omc-") {
            (false, hex)
        } else if let Some(hex) = name_str.strip_prefix(".omc-init-") {
            (true, hex)
        } else {
            continue;
        };
        if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let dir_path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&dir_path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != expected_uid {
            continue;
        }
        let is_old_orphan = || {
            meta.modified()
                .ok()
                .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
                .is_some_and(|age| age >= Duration::from_secs(60))
        };
        if is_staging {
            if is_old_orphan() {
                let _ = std::fs::remove_dir_all(&dir_path);
            }
            continue;
        }
        let sock_path = dir_path.join("s");
        match std::fs::symlink_metadata(&sock_path) {
            Ok(_) => match UnixStream::connect(&sock_path) {
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => {}
                Ok(_) | Err(_) => continue,
            },
            Err(_) => {
                if !is_old_orphan() {
                    continue;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir_path);
    }
}

fn cleanup_entry_files(entry: &ProcessEntry) {
    let _ = std::fs::remove_dir_all(&entry.temp_dir);
    if let Some(spool_path) = entry.spool.spool_path() {
        let _ = std::fs::remove_file(spool_path);
    }
}

fn truncate_command_preview(cmd: &str, max_chars: usize) -> String {
    let compact: String = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let mut out: String = compact.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
