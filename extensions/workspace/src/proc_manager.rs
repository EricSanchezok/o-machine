// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Managed workspace process lifecycle engine (`ProcessManager`) powering `exec` and `proc`:
//! - Instant return on fast process exit (never stalling for `yield_ms`).
//! - Seamless foreground-to-background handoff past `yield_ms` or with `background: true`.
//! - Incremental cursor reads + zero-busy-poll `wait_ms` wakeups via `tokio::sync::Notify`.
//! - Graceful process-tree termination (`SIGTERM -> SIGKILL` / `JobObject`) + residual pipe-FD-leak
//!   protection so grandchildren inheriting stdout/stderr never hang `exec`.
//! - Non-blocking defaults (`max_concurrent_procs = 0`, `max_proc_lifetime_secs = None`).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sdk::{CancelToken, ExtensionCallContext};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::contract::{
    ProcessState, ProcessSummary, Result, SandboxMode, WorkspaceError, WorkspaceLimits,
};
use crate::path::WorkspaceDir;
use crate::platform::{
    ExitDiagnostics, LaunchSpec, cleanup_residual_tree, diagnose_exit, spawn_child, terminate_tree,
};
use crate::spool::{DiskSpoolWriter, OutputSpool, SpoolConfig};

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
    /// `"exited"` when completed within `yield_ms`, `"running"` when handed off to background.
    pub status: String,
    /// Assigned process identifier (always present when `status == "running"`).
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
    pub log_path: Option<String>,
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
pub struct ProcInspectResponse {
    /// Target process ID.
    pub proc_id: String,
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
    pub log_path: Option<String>,
}

struct ProcessStateSnapshot {
    state: ProcessState,
    exit_code: Option<i32>,
    signal: Option<i32>,
    oom_killed: bool,
    finished_at: Option<Instant>,
}

struct ProcessEntry {
    proc_id: String,
    group: String,
    pid: Option<u32>,
    command_preview: String,
    cwd_display: String,
    started_at: Instant,
    spool: Arc<OutputSpool>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    stdin_open: Arc<AtomicBool>,
    detached_background: Arc<AtomicBool>,
    state: Arc<Mutex<ProcessStateSnapshot>>,
    exit_notify: Arc<Notify>,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
    temp_dir: PathBuf,
}

impl ProcessEntry {
    fn snapshot(
        &self,
    ) -> (
        ProcessState,
        Option<i32>,
        Option<i32>,
        bool,
        Option<Instant>,
    ) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.state,
            guard.exit_code,
            guard.signal,
            guard.oom_killed,
            guard.finished_at,
        )
    }

    fn elapsed_ms(&self) -> u64 {
        let (_, _, _, _, finished) = self.snapshot();
        let dur = finished.map_or_else(
            || self.started_at.elapsed(),
            |end| end.saturating_duration_since(self.started_at),
        );
        u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
    }

    fn summary(&self) -> ProcessSummary {
        let (state, exit_code, signal, oom_killed, _) = self.snapshot();
        let (total_output_bytes, dropped_bytes) = self.spool.byte_counters();
        ProcessSummary {
            group: self.group.clone(),
            proc_id: self.proc_id.clone(),
            pid: self.pid,
            command: self.command_preview.clone(),
            cwd: self.cwd_display.clone(),
            state,
            exit_code,
            signal,
            oom_killed,
            elapsed_ms: self.elapsed_ms(),
            silent_for_ms: self.spool.silent_for_ms(),
            total_output_bytes,
            dropped_bytes,
            stdin_open: self.stdin_open.load(Ordering::Acquire),
            log_path: self.spool.spool_path().map(|p| p.display().to_string()),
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

/// Per-mount process supervisor owning all active and retained workspace child processes.
pub struct ProcessManager {
    group: String,
    workspace_dir: Arc<WorkspaceDir>,
    spool_root: PathBuf,
    child_env: BTreeMap<String, String>,
    sandbox_mode: SandboxMode,
    self_exe: Option<PathBuf>,
    limits: WorkspaceLimits,
    next_seq: AtomicU64,
    procs: Mutex<HashMap<String, Arc<ProcessEntry>>>,
}

impl std::fmt::Debug for ProcessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessManager")
            .field("group", &self.group)
            .field("workspace_root", &self.workspace_dir.canonical_root())
            .field("spool_root", &self.spool_root)
            .field("sandbox_mode", &self.sandbox_mode)
            .finish_non_exhaustive()
    }
}

impl ProcessManager {
    /// Creates a [`ProcessManager`] bound to one mounted workspace directory.
    #[must_use]
    pub fn new(
        group: String,
        workspace_dir: Arc<WorkspaceDir>,
        spool_root: PathBuf,
        child_env: BTreeMap<String, String>,
        sandbox_mode: SandboxMode,
        self_exe: Option<PathBuf>,
        limits: WorkspaceLimits,
    ) -> Self {
        Self {
            group,
            workspace_dir,
            spool_root,
            child_env,
            sandbox_mode,
            self_exe,
            limits,
            next_seq: AtomicU64::new(0),
            procs: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `(running_count, exited_count)` after sweeping expired exited entries.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        self.gc_exited();
        let guard = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut running = 0_usize;
        let mut exited = 0_usize;
        for entry in guard.values() {
            let (st, _, _, _, _) = entry.snapshot();
            if st == ProcessState::Running {
                running += 1;
            } else {
                exited += 1;
            }
        }
        (running, exited)
    }

    /// Lists all active and retained exited processes in this mount, sorted newest-first.
    #[must_use]
    pub fn list_procs(&self) -> Vec<ProcessSummary> {
        self.gc_exited();
        let entries: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let mut list: Vec<(Instant, ProcessSummary)> = entries
            .into_iter()
            .map(|e| (e.started_at, e.summary()))
            .collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.0));
        list.into_iter().map(|(_, summary)| summary).collect()
    }

    /// Executes `req`, returning immediately on completion or handing off to background after
    /// `yield_ms` (or immediately when `req.background == true`).
    pub async fn exec(
        &self,
        req: ExecRequest,
        cancel: &CancelToken,
        progress_ctx: Option<&ExtensionCallContext>,
    ) -> Result<ExecResponse> {
        let (entry, log_path) = self.spawn_managed_entry(&req).await?;

        if req.background {
            return Ok(self.build_running_exec_response(&entry, &log_path, "background"));
        }

        let yield_dur = self.limits.resolve_yield_duration(req.yield_ms);
        let outcome = self
            .await_sync_completion(&entry, yield_dur, cancel, progress_ctx)
            .await?;

        match outcome {
            SyncWaitOutcome::Exited => {
                self.gc_exited();
                Ok(self.build_exited_exec_response(&entry, &log_path))
            }
            SyncWaitOutcome::Yielded => {
                entry.detached_background.store(true, Ordering::Release);
                Ok(self.build_running_exec_response(&entry, &log_path, "yield_timeout"))
            }
        }
    }

    fn validate_exec_request(&self, req: &ExecRequest) -> Result<(PathBuf, String)> {
        if req.cmd.trim().is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "exec 'cmd' must not be empty".to_owned(),
            ));
        }

        self.gc_exited();
        if self.limits.max_concurrent_procs > 0 {
            let (running, _) = self.counts();
            if running >= self.limits.max_concurrent_procs {
                return Err(WorkspaceError::LimitExceeded(format!(
                    "workspace '{}' reached max_concurrent_procs ({})",
                    self.group, self.limits.max_concurrent_procs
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

    async fn spawn_managed_entry(&self, req: &ExecRequest) -> Result<(Arc<ProcessEntry>, PathBuf)> {
        let (resolved_cwd, cwd_display) = self.validate_exec_request(req)?;

        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let proc_id = format!("p{seq}");
        let proc_spool_root = self.spool_root.join(&self.group).join(&proc_id);
        let temp_dir = proc_spool_root.join("tmp");
        let log_path = proc_spool_root.join("output.log");

        let pipe_stdin = req.interactive || req.background;
        let spawned = spawn_child(&LaunchSpec {
            command: req.cmd.clone(),
            cwd: resolved_cwd,
            workspace_root: self.workspace_dir.canonical_root().to_path_buf(),
            temp_dir: temp_dir.clone(),
            env: self.child_env.clone(),
            pipe_stdin,
            sandbox_mode: self.sandbox_mode,
            self_exe: self.self_exe.clone(),
        })?;
        let pid = spawned.child.id();
        let spool = Arc::new(OutputSpool::new(SpoolConfig {
            ram_ring_bytes: self.limits.effective_ram_ring_bytes(),
            head_preview_bytes: self.limits.effective_inline_output_bytes() / 3,
            spool_path: Some(log_path.clone()),
            max_spool_file_bytes: self.limits.max_spool_file_bytes,
        }));

        let disk_writer = match DiskSpoolWriter::create(&log_path, self.limits.max_spool_file_bytes)
            .await
        {
            Ok(writer) => Some(Arc::new(tokio::sync::Mutex::new(writer))),
            Err(err) => {
                warn!(group = %self.group, proc_id = %proc_id, error = %err, "failed to open disk spool; continuing with RAM ring only");
                None
            }
        };
        let stdout_task = spawned.stdout.map(|stdout| {
            tokio::spawn(Arc::clone(&spool).drain_stream(stdout, disk_writer.clone()))
        });
        let stderr_task = spawned
            .stderr
            .map(|stderr| tokio::spawn(Arc::clone(&spool).drain_stream(stderr, disk_writer)));

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let entry = Arc::new(ProcessEntry {
            proc_id: proc_id.clone(),
            group: self.group.clone(),
            pid,
            command_preview: truncate_command_preview(&req.cmd, 160),
            cwd_display,
            started_at: Instant::now(),
            spool,
            stdin: Arc::new(tokio::sync::Mutex::new(spawned.stdin)),
            stdin_open: Arc::new(AtomicBool::new(pipe_stdin)),
            detached_background: Arc::new(AtomicBool::new(req.background)),
            state: Arc::new(Mutex::new(ProcessStateSnapshot {
                state: ProcessState::Running,
                exit_code: None,
                signal: None,
                oom_killed: false,
                finished_at: None,
            })),
            exit_notify: Arc::new(Notify::new()),
            kill_tx: Mutex::new(Some(kill_tx)),
            temp_dir,
        });

        self.procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(proc_id.clone(), Arc::clone(&entry));

        tokio::spawn(run_child_supervisor(
            Arc::clone(&entry),
            spawned.child,
            spawned.pre_oom_kill_count,
            stdout_task,
            stderr_task,
            kill_rx,
            SupervisorConfig {
                pipe_drain_grace: Duration::from_millis(self.limits.pipe_drain_grace_ms),
                kill_grace: Duration::from_millis(self.limits.kill_grace_ms),
                max_lifetime: self.limits.max_proc_lifetime_secs.map(Duration::from_secs),
            },
        ));
        info!(group = %self.group, proc_id = %proc_id, pid = ?pid, background = req.background, "workspace process spawned");
        Ok((entry, log_path))
    }

    fn build_exited_exec_response(
        &self,
        entry: &ProcessEntry,
        log_path: &std::path::Path,
    ) -> ExecResponse {
        let (_, exit_code, signal, oom_killed, _) = entry.snapshot();
        let inline = entry
            .spool
            .snapshot_inline(self.limits.effective_inline_output_bytes());
        ExecResponse {
            status: "exited".to_owned(),
            proc_id: None,
            exit_code,
            signal,
            oom_killed,
            elapsed_ms: entry.elapsed_ms(),
            silent_for_ms: 0,
            output: inline.text,
            truncated_bytes: inline.truncated_bytes,
            dropped_bytes: inline.dropped_spool_bytes,
            log_path: (inline.truncated_bytes > 0).then(|| log_path.display().to_string()),
            handoff_reason: None,
        }
    }

    fn build_running_exec_response(
        &self,
        entry: &ProcessEntry,
        log_path: &std::path::Path,
        reason: &str,
    ) -> ExecResponse {
        let inline = entry
            .spool
            .snapshot_inline(self.limits.effective_inline_output_bytes());
        entry.spool.mark_cursor_at_end();
        ExecResponse {
            status: "running".to_owned(),
            proc_id: Some(entry.proc_id.clone()),
            exit_code: None,
            signal: None,
            oom_killed: false,
            elapsed_ms: entry.elapsed_ms(),
            silent_for_ms: entry.spool.silent_for_ms(),
            output: inline.text,
            truncated_bytes: inline.truncated_bytes,
            dropped_bytes: inline.dropped_spool_bytes,
            log_path: Some(log_path.display().to_string()),
            handoff_reason: Some(reason.to_owned()),
        }
    }

    /// Handles `proc(id, input?, eof?, wait_ms?, kill?)` for a specific process ID.
    pub async fn inspect_or_control(
        &self,
        req: ProcRequest,
        cancel: &CancelToken,
    ) -> Result<ProcInspectResponse> {
        let Some(id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(WorkspaceError::InvalidArgument(
                "missing 'id' for proc inspect/control".to_owned(),
            ));
        };
        let entry = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!(
                    "process '{id}' not found in workspace '{}'",
                    self.group
                ))
            })?;

        if req.kill {
            self.kill_entry(&entry).await;
        } else {
            if let Some(ref input) = req.input {
                write_entry_stdin(&entry, input.as_bytes()).await?;
            }
            if req.eof {
                close_entry_stdin(&entry).await;
            }
            let wait_dur = self.limits.resolve_wait_duration(req.wait_ms);
            if !wait_dur.is_zero() {
                wait_for_output_or_exit(&entry, wait_dur, cancel).await?;
            }
        }

        let (state, exit_code, signal, oom_killed, _) = entry.snapshot();
        let slice = entry
            .spool
            .read_incremental(self.limits.effective_inline_output_bytes());
        Ok(ProcInspectResponse {
            proc_id: entry.proc_id.clone(),
            state,
            exit_code,
            signal,
            oom_killed,
            elapsed_ms: entry.elapsed_ms(),
            silent_for_ms: entry.spool.silent_for_ms(),
            output: slice.text,
            skipped_bytes: slice.skipped_bytes,
            has_more: slice.has_more,
            dropped_bytes: slice.dropped_spool_bytes,
            stdin_open: entry.stdin_open.load(Ordering::Acquire),
            log_path: entry.spool.spool_path().map(|p| p.display().to_string()),
        })
    }

    /// Kills a single tracked process by `proc_id`, returning `true` if found.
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
        self.kill_entry(&entry).await;
        true
    }

    /// Gracefully kills every currently running process in this mount, returning killed IDs.
    pub async fn kill_all_running(&self) -> Vec<String> {
        let running: Vec<Arc<ProcessEntry>> = self
            .procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|e| e.snapshot().0 == ProcessState::Running)
            .cloned()
            .collect();

        let mut killed = Vec::with_capacity(running.len());
        for entry in running {
            killed.push(entry.proc_id.clone());
            self.kill_entry(&entry).await;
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

    async fn await_sync_completion(
        &self,
        entry: &Arc<ProcessEntry>,
        yield_dur: Duration,
        cancel: &CancelToken,
        progress_ctx: Option<&ExtensionCallContext>,
    ) -> Result<SyncWaitOutcome> {
        let deadline = tokio::time::Instant::now() + yield_dur;
        let hb_ms = self.limits.progress_heartbeat_ms;
        let mut hb_interval = (hb_ms > 0).then(|| {
            let mut iv = tokio::time::interval(Duration::from_millis(hb_ms));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv
        });
        if let Some(ref mut iv) = hb_interval {
            // Consume immediate initial tick so first heartbeat fires after `hb_ms`.
            iv.tick().await;
        }

        loop {
            // Register waiter BEFORE checking state so exit notifications can never be missed.
            let notified = entry.exit_notify.notified();
            if entry.snapshot().0 != ProcessState::Running {
                return Ok(SyncWaitOutcome::Exited);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(SyncWaitOutcome::Yielded);
            }

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    self.kill_entry(entry).await;
                    return Err(WorkspaceError::Cancelled);
                }
                () = notified => {
                    if entry.snapshot().0 != ProcessState::Running {
                        return Ok(SyncWaitOutcome::Exited);
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    if entry.snapshot().0 != ProcessState::Running {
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

    async fn kill_entry(&self, entry: &Arc<ProcessEntry>) {
        close_entry_stdin(entry).await;
        let notified = entry.exit_notify.notified();
        if entry.snapshot().0 != ProcessState::Running {
            return;
        }
        entry.trigger_kill();
        let wait_bound = Duration::from_millis(
            self.limits
                .kill_grace_ms
                .saturating_add(self.limits.pipe_drain_grace_ms)
                .saturating_add(2_000),
        );
        let _ = tokio::time::timeout(wait_bound, notified).await;
    }

    fn gc_exited(&self) {
        let ttl = self.limits.exited_ttl_secs.map(Duration::from_secs);
        let max_keep = self.limits.max_exited_retained;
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
                        let (st, _, _, _, fin) = e.snapshot();
                        if st != ProcessState::Running
                            && fin.is_some_and(|t| now.saturating_duration_since(t) > ttl_dur)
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
                        let (st, _, _, _, fin) = e.snapshot();
                        (st != ProcessState::Running)
                            .then_some((fin.unwrap_or(e.started_at), id.clone()))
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

enum SyncWaitOutcome {
    Exited,
    Yielded,
}

struct SupervisorConfig {
    pipe_drain_grace: Duration,
    kill_grace: Duration,
    max_lifetime: Option<Duration>,
}

async fn run_child_supervisor(
    entry: Arc<ProcessEntry>,
    mut child: Box<dyn process_wrap::tokio::ChildWrapper>,
    pre_oom_kill_count: Option<u64>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    mut kill_rx: oneshot::Receiver<()>,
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

    // Close stdin handle once main child exits.
    close_entry_stdin(&entry).await;

    // Drain stdout/stderr up to `pipe_drain_grace` so legitimate trailing output is captured,
    // while grandchildren inheriting pipe FDs can NEVER hang `exec` waiting for EOF.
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
    }

    let _ = std::fs::remove_dir_all(&entry.temp_dir);
    entry.exit_notify.notify_waiters();
    entry.spool.notifier().notify_waiters();

    info!(
        group = %entry.group,
        proc_id = %entry.proc_id,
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
    cancel: &CancelToken,
) -> Result<()> {
    if entry.snapshot().0 != ProcessState::Running {
        return Ok(());
    }
    let output_notify = entry.spool.notifier();
    let deadline = tokio::time::Instant::now() + wait_dur;
    let out_fut = output_notify.notified();
    let exit_fut = entry.exit_notify.notified();

    if entry.snapshot().0 != ProcessState::Running {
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

fn cleanup_entry_files(entry: &ProcessEntry) {
    let _ = std::fs::remove_dir_all(&entry.temp_dir);
    if let Some(log_path) = entry.spool.spool_path() {
        let _ = std::fs::remove_file(log_path);
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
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
