// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Honest multi-platform process launcher and OS sandbox seams:
//! - [`unix`] (shared POSIX `process-wrap` `ProcessGroup::leader()` + `SIGTERM -> SIGKILL`):
//!   - [`unix::linux`]: Cloud Linux Sidecar hardening (`oom_score_adj=+1000` + `landlock 0.4` via
//!     zero-`unsafe` self-reexec `_exec-child`, plus cgroup `memory.events` OOM diagnostics).
//!   - [`unix::macos`]: Reserved macOS Seatbelt seam (runs cleanly under POSIX `ProcessGroup`).
//! - [`windows`]: Reserved Windows `JobObject` seam (zero `unsafe` Win32 ACL mutation).

#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use process_wrap::tokio::ChildWrapper;
use serde::{Deserialize, Serialize};

use crate::contract::{Result, SandboxMode, SandboxReport};

/// Platform-independent launch specification for a single workspace command.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// Raw shell command string passed to the host shell (`sh -c` / `pwsh -Command`).
    pub command: String,
    /// Canonical working directory strictly inside the mounted workspace.
    pub cwd: PathBuf,
    /// Canonical root of the logical workspace (used as Landlock RW boundary).
    pub workspace_root: PathBuf,
    /// Additional canonical host directories attached to the logical workspace (Landlock RW).
    pub extra_dirs: Vec<PathBuf>,
    /// Workspace-scoped isolated child `$HOME` directory outside user workdirs (Landlock RW).
    pub home_dir: PathBuf,
    /// Private per-process temporary directory (`TMPDIR` / `TEMP` / `TMP`; Landlock RW for this process only).
    pub temp_dir: PathBuf,
    /// Optional workspace-scoped spool log directory (`<spool_dir>/<workspace_id>/logs`; Landlock RO).
    pub spool_logs_dir: Option<PathBuf>,
    /// Optional read-only synced skills root exposed as `$OMACHINE_SKILLS_DIR` and confined RO in Landlock.
    pub skills_dir: Option<PathBuf>,
    /// Sanitized environment variables (already stripped of `OMACHINE_*` and secrets).
    pub env: BTreeMap<String, String>,
    /// When `true`, keeps `stdin` piped for `proc(input=...)`; otherwise binds `Stdio::null()`.
    pub pipe_stdin: bool,
    /// Desired OS sandbox posture.
    pub sandbox_mode: SandboxMode,
    /// Optional path to `oms-ext-workspace` enabling Linux zero-`unsafe` self-reexec `_exec-child`.
    pub self_exe: Option<PathBuf>,
}

/// Spawned OS process handle with separated stdio streams and pre-spawn OOM diagnostic baseline.
pub struct SpawnedChild {
    /// `process-wrap` handle owning the process group / Job Object (`KillOnDrop`).
    pub child: Box<dyn ChildWrapper>,
    /// Optional writable stdin pipe (present only when `LaunchSpec::pipe_stdin == true`).
    pub stdin: Option<tokio::process::ChildStdin>,
    /// Captured stdout pipe.
    pub stdout: Option<tokio::process::ChildStdout>,
    /// Captured stderr pipe.
    pub stderr: Option<tokio::process::ChildStderr>,
    /// Pre-spawn cgroup `oom_kill` baseline counter on Linux containers (when readable).
    pub pre_oom_kill_count: Option<u64>,
}

impl std::fmt::Debug for SpawnedChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnedChild")
            .field("pid", &self.child.id())
            .field("has_stdin", &self.stdin.is_some())
            .field("pre_oom_kill_count", &self.pre_oom_kill_count)
            .finish_non_exhaustive()
    }
}

/// Normalized exit metadata extracted from `std::process::ExitStatus` + OS OOM heuristics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitDiagnostics {
    /// Normal exit code (`Some(0)` on success).
    pub exit_code: Option<i32>,
    /// Unix termination signal number when terminated by a signal (e.g. `9` = `SIGKILL`).
    pub signal: Option<i32>,
    /// `true` when cgroup `oom_kill` incremented or process received unrequested `SIGKILL` under OOM.
    pub oom_killed: bool,
}

/// Pure, cross-platform description of the Linux Landlock filesystem rule plan applied inside
/// `_exec-child` (unit-tested on every OS, enforced on Linux).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxSandboxPlan {
    /// Shell command string executed after confinement.
    pub command: String,
    /// Canonical working directory (`chdir` target).
    pub cwd: PathBuf,
    /// Directories granted read-only Landlock access.
    pub read_only_paths: Vec<PathBuf>,
    /// Directories/devices granted read-write Landlock access.
    pub read_write_paths: Vec<PathBuf>,
    /// Whether to apply Landlock filesystem confinement.
    pub enable_landlock: bool,
    /// When `true`, abort child launch if Landlock cannot be enforced on this kernel.
    pub strict_landlock: bool,
    /// Whether to write `+1000` to `/proc/self/oom_score_adj`.
    pub raise_oom_score_adj: bool,
}

/// Standard Linux read-only system paths required for common CLI/Python/Node/Rust toolchains
/// inside unprivileged containers without exposing host secrets, `oms` directories, or `/var/lib`
/// service/spool state.
pub const LINUX_LANDLOCK_RO_DEFAULTS: &[&str] = &[
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/etc",
    "/opt",
    "/proc",
    "/sys",
    "/var/cache",
    "/dev",
];

/// Classification of a Landlock rule target so non-directory files (such as `/dev/null`) never
/// receive directory-only `AccessFs` flags (which cause `EINVAL` on Linux `landlock_add_rule`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandlockRuleKind {
    /// Directory granted read-only traversal and file read/exec rights (`AccessFs::from_read`).
    ReadOnlyDir,
    /// Non-directory file/device granted read-only file rights (`from_read & from_file`).
    ReadOnlyFile,
    /// Directory granted full read-write rights (`AccessFs::from_all`).
    ReadWriteDir,
    /// Non-directory file/device granted file read-write rights (`from_all & from_file`).
    ReadWriteFile,
}

/// Classifies a Landlock target path by `(is_dir, writable)` into its safe [`LandlockRuleKind`].
#[inline]
#[must_use]
pub const fn classify_landlock_rule(is_dir: bool, writable: bool) -> LandlockRuleKind {
    match (is_dir, writable) {
        (true, false) => LandlockRuleKind::ReadOnlyDir,
        (false, false) => LandlockRuleKind::ReadOnlyFile,
        (true, true) => LandlockRuleKind::ReadWriteDir,
        (false, true) => LandlockRuleKind::ReadWriteFile,
    }
}

/// Standard Linux scratch paths granted read-write access alongside `workspace_root`, `home_dir`,
/// and `temp_dir`.
pub const LINUX_LANDLOCK_RW_DEFAULTS: &[&str] = &["/tmp", "/dev/null", "/dev/shm"];

/// Builds a deterministic [`LinuxSandboxPlan`] directly from a [`LaunchSpec`].
#[must_use]
pub fn build_linux_sandbox_plan(spec: &LaunchSpec) -> LinuxSandboxPlan {
    let mut read_only_paths: Vec<PathBuf> = LINUX_LANDLOCK_RO_DEFAULTS
        .iter()
        .map(PathBuf::from)
        .collect();
    if let Some(dir) = &spec.skills_dir {
        push_unique_path(&mut read_only_paths, dir.clone());
    }
    if let Some(dir) = &spec.spool_logs_dir {
        push_unique_path(&mut read_only_paths, dir.clone());
    }

    let mut read_write_paths: Vec<PathBuf> = LINUX_LANDLOCK_RW_DEFAULTS
        .iter()
        .map(PathBuf::from)
        .collect();
    push_unique_path(&mut read_write_paths, spec.workspace_root.clone());
    for extra in &spec.extra_dirs {
        push_unique_path(&mut read_write_paths, extra.clone());
    }
    push_unique_path(&mut read_write_paths, spec.home_dir.clone());
    push_unique_path(&mut read_write_paths, spec.temp_dir.clone());

    LinuxSandboxPlan {
        command: spec.command.clone(),
        cwd: spec.cwd.clone(),
        read_only_paths,
        read_write_paths,
        enable_landlock: spec.sandbox_mode != SandboxMode::None,
        strict_landlock: spec.sandbox_mode == SandboxMode::Strict,
        raise_oom_score_adj: true,
    }
}

/// Returns the active host shell executable invoked by [`spawn_child`] on the current platform.
#[must_use]
pub fn active_shell() -> &'static str {
    #[cfg(unix)]
    {
        unix::select_posix_shell()
    }
    #[cfg(windows)]
    {
        "powershell.exe"
    }
}

/// Parses `oom_kill <count>` from Linux cgroup v2 `/sys/fs/cgroup/memory.events`.
#[must_use]
pub fn parse_cgroup_oom_kill_count(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("oom_kill") {
            return parts.next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    None
}

/// Non-interactive guard environment variables always layered onto child commands so CLIs fail
/// fast or print plain output rather than hanging on prompts or pagers.
pub const NON_INTERACTIVE_ENV_DEFAULTS: &[(&str, &str)] = &[
    ("CI", "true"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("PIP_NO_INPUT", "1"),
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("TERM", "dumb"),
    ("PYTHONUNBUFFERED", "1"),
];

/// Applies OS-specific daemon-process hardening at startup (on Linux, sets
/// `PR_SET_DUMPABLE = NotDumpable` via safe `rustix` so same-UID child commands cannot read
/// `/proc/<daemon_pid>/environ` or inspect daemon memory). Returns `true` when applied.
#[must_use]
pub fn harden_daemon_process() -> bool {
    #[cfg(target_os = "linux")]
    {
        unix::linux::harden_daemon_process()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Probes the current OS sandbox posture at startup, failing fast if `SandboxMode::Strict` cannot
/// be satisfied on this host.
pub fn probe_sandbox(mode: SandboxMode, self_exe_available: bool) -> Result<SandboxReport> {
    #[cfg(target_os = "linux")]
    {
        unix::linux::probe_sandbox(mode, self_exe_available)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = self_exe_available;
        unix::macos::probe_sandbox(mode)
    }
    #[cfg(windows)]
    {
        let _ = self_exe_available;
        windows::probe_sandbox(mode)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = self_exe_available;
        if mode == SandboxMode::Strict {
            return Err(crate::contract::WorkspaceError::SandboxUnavailable(
                format!(
                    "strict sandbox unsupported on OS '{}'",
                    std::env::consts::OS
                ),
            ));
        }
        Ok(SandboxReport {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            requested_mode: mode,
            effective_level: crate::contract::SandboxLevel::ProcessGroupOnly,
            landlock_active: false,
            oom_score_adj_active: false,
            note: "running with basic process-group isolation".to_owned(),
        })
    }
}

/// Spawns a workspace child command under the active platform launcher & process-tree wrapper.
pub fn spawn_child(spec: &LaunchSpec) -> Result<SpawnedChild> {
    #[cfg(unix)]
    {
        unix::spawn_child(spec)
    }
    #[cfg(windows)]
    {
        windows::spawn_child(spec)
    }
}

/// Gracefully terminates a child process tree (`SIGTERM` -> `kill_grace` -> `SIGKILL` on Unix;
/// Job Object kill on Windows) and awaits final reap.
pub async fn terminate_tree(
    child: &mut Box<dyn ChildWrapper>,
    kill_grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    #[cfg(unix)]
    {
        unix::terminate_tree(child, kill_grace).await
    }
    #[cfg(windows)]
    {
        windows::terminate_tree(child, kill_grace).await
    }
}

/// Force-kills any remaining descendants in the child's process group / Job Object after exit.
pub async fn cleanup_residual_tree(child: &mut Box<dyn ChildWrapper>) {
    #[cfg(unix)]
    {
        unix::cleanup_residual_tree(child).await;
    }
    #[cfg(windows)]
    {
        windows::cleanup_residual_tree(child).await;
    }
}

/// Extracts normalized exit code, signal, and OOM diagnostics from a completed process status.
#[must_use]
pub fn diagnose_exit(
    status: std::process::ExitStatus,
    pre_oom_kill_count: Option<u64>,
    was_explicitly_killed: bool,
) -> ExitDiagnostics {
    #[cfg(unix)]
    {
        unix::diagnose_exit(status, pre_oom_kill_count, was_explicitly_killed)
    }
    #[cfg(windows)]
    {
        let _ = (pre_oom_kill_count, was_explicitly_killed);
        ExitDiagnostics {
            exit_code: status.code(),
            signal: None,
            oom_killed: false,
        }
    }
}

fn push_unique_path(dst: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !dst.iter().any(|existing| existing == &candidate) {
        dst.push(candidate);
    }
}
