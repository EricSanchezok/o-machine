// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Managed workspace process lifecycle engine ([`ProcessManager`]) powering `exec` and `proc`:
//! - Instant return on fast process exit (never stalling for `yield_ms`).
//! - Seamless foreground-to-background handoff past `yield_ms` or with `background: true`.
//! - Unforgeable [`Actor`] ownership tracking and per-[`BotId`] listing / cleanup.
//! - Incremental cursor reads + instant return when unread output is buffered + zero-busy-poll
//!   `wait_ms` wakeups via `tokio::sync::Notify`.
//! - Graceful process-tree termination (`SIGTERM -> SIGKILL` / `JobObject`) + residual pipe-FD-leak
//!   protection so grandchildren inheriting stdout/stderr never hang `exec`.
//! - Non-blocking defaults (`max_concurrent_procs = 0`, `max_proc_lifetime_secs = None`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use proto::{Actor, BotId};
use sdk::{CancelToken, ExtensionCallContext, OMachineClient};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::contract::{
    DEFAULT_CLIENT_READ_MAX_BYTES, DEFAULT_PROC_LOGS_TAIL_BYTES, MAX_CLIENT_READ_BYTES,
    MAX_PROC_LOGS_WAIT_MS, ProcessCounts, ProcessState, ProcessSummary, Result, SandboxMode,
    WorkspaceError, WorkspaceLimits, WorkspaceProcDetail, WorkspaceProcInputResponse,
    WorkspaceProcLogsRequest, WorkspaceProcLogsResponse,
};
use crate::path::WorkspaceDir;
use crate::platform::{
    ExitDiagnostics, LaunchSpec, cleanup_residual_tree, diagnose_exit, spawn_child, terminate_tree,
};
use crate::spool::{DiskSpoolWriter, OutputSpool, SpoolConfig};

/// Construction configuration for one per-mount [`ProcessManager`].
#[derive(Debug, Clone)]
pub struct ProcessManagerConfig {
    /// Registered `CapabilityGroup` name owning this mount (e.g. `"ws"`).
    pub group: String,
    /// Capability-confined handle to the mounted workspace directory.
    pub workspace_dir: Arc<WorkspaceDir>,
    /// Private root directory for process log spools and child `TMPDIR` (outside user workdirs).
    pub spool_dir: PathBuf,
    /// Optional read-only synced skills directory exposed as `$OMACHINE_SKILLS_DIR`.
    pub skills_dir: Option<PathBuf>,
    /// Sanitized baseline environment variables inherited by spawned child commands.
    pub child_env: BTreeMap<String, String>,
    /// Desired OS sandbox posture.
    pub sandbox_mode: SandboxMode,
    /// Optional path to `oms-ext-workspace` enabling Linux zero-`unsafe` self-reexec `_exec-child`.
    pub self_exe: Option<PathBuf>,
    /// Operational limits (`0` / `None` = unlimited by default).
    pub limits: WorkspaceLimits,
}

/// Parsed input arguments for the `exec` capability.
#[derive(Debug, Clone, Deserialize)]
pub struct ExecRequest {
    /// Shell command string executed inside the confined workspace.
    pub cmd: String,
    /// Optional relative working directory inside the mounted workspace.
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
}

/// Structured output returned by `exec`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResponse {
    /// Lifecycle state when `exec` returned (`Exited`, `Killed`, or `Running` on handoff).
    pub state: ProcessState,
    /// Workspace-relative working directory where the command ran (e.g. `"."` or `"crates/kernel"`).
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
    /// Optional reason why `exec` returned while still running (`"background"` or `"yield_timeout"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_reason: Option<String>,
}

/// Parsed input arguments for the `proc` capability.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct ProcRequest {
    /// Target process ID; when omitted, lists active and retained processes for this workspace.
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
}

const MAX_FULL_COMMAND_CHARS: usize = 4_096;

#[derive(Debug, Clone, Copy)]
struct ProcessSnapshot {
    state: ProcessState,
    exit_code: Option<i32>,
    signal: Option<i32>,
    oom_killed: bool,
    finished_at: Option<Instant>,
    finished_at_ms: Option<i64>,
}

struct ProcessEntry {
    proc_id: String,
    group: String,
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
    detached_background: Arc<AtomicBool>,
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
            group: self.group.clone(),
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

/// Canonical per-mount runtime layout under `<spool_dir>/<group>/`:
/// - `home/`: mount-scoped persistent `$HOME` (Landlock RW, outside user workdirs)
/// - `logs/`: mount-scoped spool log directory (Landlock RO for this mount's children only)
/// - `tmp/<proc_id>/`: per-process scratch directory (`TMPDIR`, Landlock RW per process)
#[derive(Debug, Clone)]
struct MountRuntimeDirs {
    home_dir: PathBuf,
    logs_dir: PathBuf,
    tmp_root: PathBuf,
}

impl MountRuntimeDirs {
    fn new(spool_dir: &Path, group: &str) -> Self {
        let base = spool_dir.join(group);
        Self {
            home_dir: base.join("home"),
            logs_dir: base.join("logs"),
            tmp_root: base.join("tmp"),
        }
    }

    fn ensure_mount_dirs(&self) -> Result<()> {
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

/// Per-mount process supervisor owning all active and retained workspace child processes.
pub struct ProcessManager {
    group: String,
    workspace_dir: Arc<WorkspaceDir>,
    runtime_dirs: MountRuntimeDirs,
    skills_dir: Option<PathBuf>,
    self_exe: Option<PathBuf>,
    policy: RwLock<ProcessRuntimePolicy>,
    signal_client: Option<OMachineClient>,
    signal_namespace: Option<String>,
    next_seq: AtomicU64,
    procs: Mutex<HashMap<String, Arc<ProcessEntry>>>,
}

impl std::fmt::Debug for ProcessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sandbox_mode = self.current_policy().sandbox_mode;
        f.debug_struct("ProcessManager")
            .field("group", &self.group)
            .field("workspace_root", &self.workspace_dir.canonical_root())
            .field("runtime_dirs", &self.runtime_dirs)
            .field("sandbox_mode", &sandbox_mode)
            .finish_non_exhaustive()
    }
}

impl ProcessManager {
    /// Creates a [`ProcessManager`] bound to one mounted workspace directory.
    #[must_use]
    pub fn new(config: ProcessManagerConfig) -> Self {
        let runtime_dirs = MountRuntimeDirs::new(&config.spool_dir, &config.group);
        Self {
            group: config.group,
            workspace_dir: config.workspace_dir,
            runtime_dirs,
            skills_dir: config.skills_dir,
            self_exe: config.self_exe,
            policy: RwLock::new(ProcessRuntimePolicy {
                child_env: config.child_env,
                sandbox_mode: config.sandbox_mode,
                limits: config.limits,
            }),
            signal_client: None,
            signal_namespace: None,
            next_seq: AtomicU64::new(0),
            procs: Mutex::new(HashMap::new()),
        }
    }

    /// Attaches an authenticated [`OMachineClient`] and signal namespace (e.g. `"workspace"` or
    /// `"workspace-macbook"`) for best-effort `<ns>.proc.*` Signal Bus broadcasts.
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

    /// Hot-updates limits, sandbox posture, and child environment for future commands without
    /// disrupting currently running background processes.
    pub fn update_policy(
        &self,
        limits: WorkspaceLimits,
        sandbox_mode: SandboxMode,
        child_env: BTreeMap<String, String>,
    ) {
        let mut guard = self
            .policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.limits = limits;
        guard.sandbox_mode = sandbox_mode;
        guard.child_env = child_env;
        drop(guard);
        self.gc_exited();
    }

    fn current_policy(&self) -> ProcessRuntimePolicy {
        self.policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns running and retained-exited counts after sweeping expired exited entries.
    #[must_use]
    pub fn counts(&self) -> ProcessCounts {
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

    /// Lists active and retained exited processes in this mount, optionally filtered by `bot_id`
    /// and/or `state`, sorted newest-first.
    #[must_use]
    pub fn list_procs_filtered(
        &self,
        bot_filter: Option<&BotId>,
        state_filter: Option<ProcessState>,
    ) -> Vec<ProcessSummary> {
        self.gc_exited();
        let entries: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|entry| bot_filter.is_none_or(|want| entry.owner.bot_id() == Some(want)))
            .filter(|entry| state_filter.is_none_or(|want| entry.snapshot().state == want))
            .cloned()
            .collect();
        let mut list: Vec<(Instant, ProcessSummary)> = entries
            .into_iter()
            .map(|e| (e.started_at, e.summary()))
            .collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.0));
        list.into_iter().map(|(_, summary)| summary).collect()
    }

    /// Lists active and retained exited processes in this mount, optionally filtered by `bot_id`,
    /// sorted newest-first.
    #[must_use]
    pub fn list_procs(&self, bot_filter: Option<&BotId>) -> Vec<ProcessSummary> {
        self.list_procs_filtered(bot_filter, None)
    }

    /// Returns full non-destructive inspection details and an optional trailing output preview
    /// for `proc_id` (never mutates the owning Bot's incremental `proc` cursor).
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
                group: self.group.clone(),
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
            group: self.group.clone(),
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
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!(
                    "process '{proc_id}' not found in workspace '{}'",
                    self.group
                ))
            })
    }

    /// Executes `req` under unforgeable `owner`, returning immediately on completion or handing off
    /// to background after `yield_ms` (or immediately when `req.background == true`).
    pub async fn exec(
        &self,
        req: ExecRequest,
        owner: Actor,
        cancel: &CancelToken,
        progress_ctx: Option<&ExtensionCallContext>,
    ) -> Result<ExecResponse> {
        let policy = self.current_policy();
        let (entry, spool_path) = self.spawn_managed_entry(&req, owner, &policy).await?;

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
            .await_sync_completion(&entry, yield_dur, cancel, progress_ctx, &policy.limits)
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
            SyncWaitOutcome::Yielded => {
                entry.detached_background.store(true, Ordering::Release);
                Ok(build_running_exec_response(
                    &entry,
                    &spool_path,
                    "yield_timeout",
                    &policy.limits,
                ))
            }
        }
    }

    /// Handles `proc(id, input?, eof?, wait_ms?, kill?)` for a specific process ID.
    pub async fn proc(&self, req: ProcRequest, cancel: &CancelToken) -> Result<ProcResponse> {
        let Some(id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(WorkspaceError::InvalidArgument(
                "missing 'id' for proc inspect/control".to_owned(),
            ));
        };
        let entry = self.lookup_entry(id)?;
        let limits = self.current_policy().limits;

        if req.kill {
            let _ = self.kill_entry(&entry).await;
        } else {
            let wrote_stdin = req.input.is_some() || req.eof;
            let pre_write_bytes = entry.spool.total_bytes();
            if let Some(ref input) = req.input {
                write_entry_stdin(&entry, input.as_bytes()).await?;
            }
            if req.eof {
                close_entry_stdin(&entry).await;
            }
            let wait_dur = limits.resolve_wait_duration(req.wait_ms);
            if !wait_dur.is_zero() {
                let min_bytes = wrote_stdin.then_some(pre_write_bytes);
                wait_for_output_or_exit(&entry, wait_dur, min_bytes, cancel).await?;
            }
        }

        let snap = entry.snapshot();
        let slice = entry
            .spool
            .read_incremental(limits.effective_inline_output_bytes());
        Ok(ProcResponse {
            proc_id: entry.proc_id.clone(),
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
        })
    }

    /// Terminates a single actively running process by `proc_id`, returning `true` only when it
    /// was actively running and terminated by this call.
    pub async fn kill_proc(&self, proc_id: &str) -> bool {
        let entry = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(proc_id)
            .cloned();
        let Some(entry) = entry else {
            return false;
        };
        self.kill_entry(&entry).await
    }

    /// Terminates every currently running process owned by `bot_id`, returning terminated IDs.
    pub async fn kill_by_bot(&self, bot_id: &BotId) -> Vec<String> {
        let running: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|e| {
                e.snapshot().state == ProcessState::Running && e.owner.bot_id() == Some(bot_id)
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

    /// Gracefully kills every currently running process in this mount, returning terminated IDs.
    pub async fn kill_all_running(&self) -> Vec<String> {
        let running: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|e| e.snapshot().state == ProcessState::Running)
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

    /// Terminates all active processes and removes private spool files owned by this mount.
    pub async fn shutdown(&self) {
        let _ = self.kill_all_running().await;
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
            let counts = self.counts();
            if counts.running >= limits.max_concurrent_procs {
                return Err(WorkspaceError::LimitExceeded(format!(
                    "workspace '{}' reached max_concurrent_procs ({})",
                    self.group, limits.max_concurrent_procs
                )));
            }
        }

        let resolved_cwd = self.workspace_dir.resolve_cwd(req.cwd.as_deref())?;
        let cwd_display = req
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
            .to_owned();
        Ok((resolved_cwd, cwd_display))
    }

    async fn spawn_managed_entry(
        &self,
        req: &ExecRequest,
        owner: Actor,
        policy: &ProcessRuntimePolicy,
    ) -> Result<(Arc<ProcessEntry>, PathBuf)> {
        let (resolved_cwd, cwd_display) = self.validate_exec_request(req, &policy.limits)?;
        self.runtime_dirs.ensure_mount_dirs()?;

        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let proc_id = format!("p{seq}");
        let temp_dir = self.runtime_dirs.proc_temp_dir(&proc_id);
        let spool_path = self.runtime_dirs.proc_log_path(&proc_id);

        let pipe_stdin = req.interactive || req.background;
        let spawned = spawn_child(&LaunchSpec {
            command: req.cmd.clone(),
            cwd: resolved_cwd,
            workspace_root: self.workspace_dir.canonical_root().to_path_buf(),
            home_dir: self.runtime_dirs.home_dir.clone(),
            temp_dir: temp_dir.clone(),
            spool_logs_dir: Some(self.runtime_dirs.logs_dir.clone()),
            skills_dir: self.skills_dir.clone(),
            env: policy.child_env.clone(),
            pipe_stdin,
            sandbox_mode: policy.sandbox_mode,
            self_exe: self.self_exe.clone(),
        })?;
        let pid = spawned.child.id();
        let (spool, disk_writer) =
            open_output_spool(&self.group, &proc_id, &spool_path, &policy.limits).await;
        let stdout_task = spawned.stdout.map(|stdout| {
            tokio::spawn(Arc::clone(&spool).drain_stream(stdout, disk_writer.clone()))
        });
        let stderr_task = spawned
            .stderr
            .map(|stderr| tokio::spawn(Arc::clone(&spool).drain_stream(stderr, disk_writer)));

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let owner_label = owner.label();
        let started_at_ms = system_now_ms();
        let command_preview = truncate_command_preview(&req.cmd, 160);
        let entry = Arc::new(ProcessEntry {
            proc_id: proc_id.clone(),
            group: self.group.clone(),
            owner,
            pid,
            command_preview: command_preview.clone(),
            full_command: truncate_full_command(&req.cmd, MAX_FULL_COMMAND_CHARS),
            cwd_display: cwd_display.clone(),
            started_at: Instant::now(),
            started_at_ms,
            spool,
            stdin: Arc::new(tokio::sync::Mutex::new(spawned.stdin)),
            stdin_open: Arc::new(AtomicBool::new(pipe_stdin)),
            detached_background: Arc::new(AtomicBool::new(req.background)),
            state: Arc::new(Mutex::new(ProcessSnapshot {
                state: ProcessState::Running,
                exit_code: None,
                signal: None,
                oom_killed: false,
                finished_at: None,
                finished_at_ms: None,
            })),
            exit_notify: Arc::new(Notify::new()),
            kill_tx: Mutex::new(Some(kill_tx)),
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
            self.signal_client.clone(),
            self.signal_namespace.clone(),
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
            group = %self.group,
            proc_id = %proc_id,
            owner = %owner_label,
            pid = ?pid,
            background = req.background,
            "workspace process spawned"
        );
        Ok((entry, spool_path))
    }

    async fn await_sync_completion(
        &self,
        entry: &Arc<ProcessEntry>,
        yield_dur: Duration,
        cancel: &CancelToken,
        progress_ctx: Option<&ExtensionCallContext>,
        limits: &WorkspaceLimits,
    ) -> Result<SyncWaitOutcome> {
        let deadline = tokio::time::Instant::now() + yield_dur;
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
            let notified = entry.exit_notify.notified();
            if entry.snapshot().state != ProcessState::Running {
                return Ok(SyncWaitOutcome::Exited);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(SyncWaitOutcome::Yielded);
            }

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let _ = self.kill_entry(entry).await;
                    return Err(WorkspaceError::Cancelled);
                }
                () = notified => {
                    if entry.snapshot().state != ProcessState::Running {
                        return Ok(SyncWaitOutcome::Exited);
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    if entry.snapshot().state != ProcessState::Running {
                        return Ok(SyncWaitOutcome::Exited);
                    }
                    return Ok(SyncWaitOutcome::Yielded);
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
        close_entry_stdin(entry).await;
        let notified = entry.exit_notify.notified();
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
                let mut exited: Vec<(Instant, String)> = guard
                    .iter()
                    .filter_map(|(id, e)| {
                        let snap = e.snapshot();
                        (snap.state != ProcessState::Running)
                            .then_some((snap.finished_at.unwrap_or(e.started_at), id.clone()))
                    })
                    .collect();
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

        for entry in to_cleanup {
            cleanup_entry_files(&entry);
        }
    }
}

async fn open_output_spool(
    group: &str,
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
            warn!(group = %group, proc_id = %proc_id, error = %err, "failed to open disk spool; continuing with RAM ring only");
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
        format!("{ns}.proc.started"),
        json!({
            "group": entry.group,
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
    Yielded,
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
    signal_client: Option<OMachineClient>,
    signal_namespace: Option<String>,
    cfg: SupervisorConfig,
) {
    let lifetime_deadline = cfg.max_lifetime.map(|d| tokio::time::Instant::now() + d);

    let (wait_res, was_killed) = tokio::select! {
        biased;
        res = child.wait() => (res, false),
        _ = &mut kill_rx => {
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
            warn!(group = %entry.group, proc_id = %entry.proc_id, "process exceeded max_proc_lifetime_secs; terminating tree");
            let res = terminate_tree(&mut child, cfg.kill_grace).await;
            (res, true)
        }
    };

    close_entry_stdin(&entry).await;

    let pipes_finished = drain_pipe_tasks(stdout_task, stderr_task, cfg.pipe_drain_grace).await;
    if !pipes_finished || was_killed || !entry.detached_background.load(Ordering::Acquire) {
        cleanup_residual_tree(&mut child).await;
    }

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
    let finished_at_ms = system_now_ms();
    {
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
    }

    let _ = std::fs::remove_dir_all(&entry.temp_dir);
    entry.exit_notify.notify_waiters();
    entry.spool.notifier().notify_waiters();

    let (total_output_bytes, dropped_bytes) = entry.spool.byte_counters();
    if let Some(ns) = signal_namespace.as_deref() {
        emit_workspace_signal(
            signal_client.as_ref(),
            format!("{ns}.proc.exited"),
            json!({
                "group": entry.group,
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

    info!(
        group = %entry.group,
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
) -> bool {
    let mut all_clean = true;
    for maybe_task in [stdout_task, stderr_task] {
        let Some(mut handle) = maybe_task else {
            continue;
        };
        if tokio::time::timeout(grace, &mut handle).await.is_err() {
            handle.abort();
            all_clean = false;
        }
    }
    all_clean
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
) -> Result<()> {
    let output_notify = entry.spool.notifier();
    let deadline = tokio::time::Instant::now() + wait_dur;

    // Register waiters BEFORE checking state/unread buffers so no notification can be missed.
    let out_fut = output_notify.notified();
    let exit_fut = entry.exit_notify.notified();

    if entry.snapshot().state != ProcessState::Running {
        return Ok(());
    }
    let already_ready = match min_bytes_after_write {
        Some(before) => entry.spool.total_bytes() > before,
        None => entry.spool.has_unread(),
    };
    if already_ready {
        return Ok(());
    }

    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(WorkspaceError::Cancelled),
        () = exit_fut => Ok(()),
        () = out_fut => Ok(()),
        () = tokio::time::sleep_until(deadline) => Ok(()),
    }
}

async fn wait_for_offset_or_exit(
    entry: &Arc<ProcessEntry>,
    offset: u64,
    wait_dur: Duration,
    cancel: &CancelToken,
) -> Result<()> {
    let output_notify = entry.spool.notifier();
    let deadline = tokio::time::Instant::now() + wait_dur;

    let out_fut = output_notify.notified();
    let exit_fut = entry.exit_notify.notified();

    if entry.snapshot().state != ProcessState::Running || entry.spool.total_bytes() > offset {
        return Ok(());
    }

    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(WorkspaceError::Cancelled),
        () = exit_fut => Ok(()),
        () = out_fut => Ok(()),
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
