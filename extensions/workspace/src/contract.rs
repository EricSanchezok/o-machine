// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical error types, capability/control identifiers, limits, and wire payloads for
//! `om-ext-workspace`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use proto::capability::is_valid_group_name;
use proto::{Actor, BotId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default capability group short name exposed per mounted workspace.
pub const DEFAULT_WORKSPACE_GROUP: &str = "ws";

/// Default Control Plane namespace owned by a primary workspace instance (`workspace.*`).
pub const DEFAULT_WORKSPACE_CONTROL_NAMESPACE: &str = "workspace";

/// Capability name for foreground/background command execution.
pub const TOOL_EXEC: &str = "exec";
/// Capability name for background process inspection, stdin writes, and termination.
pub const TOOL_PROC: &str = "proc";
/// Capability name for downloading a `BlobStore` asset into the workspace.
pub const TOOL_PULL_BLOB: &str = "pull_blob";
/// Capability name for uploading a workspace file into `BlobStore`.
pub const TOOL_PUSH_BLOB: &str = "push_blob";
/// Capability name for publishing or updating a cloud Skill directly from a workspace directory/file.
pub const TOOL_INSTALL_SKILL: &str = "install_skill";
/// Capability name for deleting a cloud Skill from OMS by name.
pub const TOOL_DELETE_SKILL: &str = "delete_skill";

/// Control Plane action returning live workspace mounts, sandbox status, and process totals.
pub const CONTROL_STATUS: &str = "status";
/// Control Plane action listing active and recently exited processes across mounts.
pub const CONTROL_PROCS: &str = "procs";
/// Control Plane action terminating a specific process or all active processes.
pub const CONTROL_KILL: &str = "kill";

/// Default synchronous wait window (`20` seconds) when `exec` omits `yield_ms`.
pub const DEFAULT_YIELD_MS: u64 = 20_000;
/// Default per-response inline UTF-8 output budget (`64 KiB`).
pub const DEFAULT_INLINE_OUTPUT_BYTES: usize = 64 * 1024;
/// Default per-process bounded in-memory output ring capacity (`256 KiB`).
pub const DEFAULT_RAM_RING_BYTES: usize = 256 * 1024;
/// Default per-process on-disk spool log cap (`64 MiB`).
pub const DEFAULT_MAX_SPOOL_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Default number of exited process records retained per mounted workspace (`64`).
pub const DEFAULT_MAX_EXITED_RETAINED: usize = 64;
/// Default retention TTL (`3600` seconds) for exited process records and spool logs.
pub const DEFAULT_EXITED_TTL_SECS: u64 = 3_600;
/// Default grace period (`100` ms) to drain residual pipe output after main child exit.
pub const DEFAULT_PIPE_DRAIN_GRACE_MS: u64 = 100;
/// Default grace period (`2_000` ms) between `SIGTERM` and `SIGKILL` during graceful termination.
pub const DEFAULT_KILL_GRACE_MS: u64 = 2_000;
/// Default interval (`5_000` ms) between `CapabilityProgress` heartbeats during sync `exec`.
pub const DEFAULT_PROGRESS_HEARTBEAT_MS: u64 = 5_000;

/// Typed errors produced by `om-ext-workspace`.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// Invalid user/model argument, group name, or configuration value.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Path escaped the mounted workspace boundary or referenced a disallowed file type.
    #[error("path boundary violation: {0}")]
    PathViolation(String),
    /// Requested workspace mount or process ID was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Configured resource or safety ceiling was exceeded.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// Requested OS sandbox policy could not be satisfied (e.g. `SandboxMode::Strict`).
    #[error("sandbox unavailable: {0}")]
    SandboxUnavailable(String),
    /// Subprocess spawn, signaling, or I/O failure.
    #[error("process error: {0}")]
    Process(String),
    /// Local filesystem I/O failure.
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    /// Network, SDK, or Control/Blob transport failure.
    #[error("transport error: {0}")]
    Transport(String),
    /// Invocation was denied due to disabled write posture or insufficient token scope.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Invocation was cooperatively cancelled before completion.
    #[error("cancelled")]
    Cancelled,
}

impl WorkspaceError {
    /// Stable `snake_case` machine-readable error code for `ExtensionHandlerError`.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::PathViolation(_) => "path_violation",
            Self::NotFound(_) => "not_found",
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::SandboxUnavailable(_) => "sandbox_unavailable",
            Self::Process(_) | Self::Io(_) => "process_failed",
            Self::Transport(_) => "transport_failed",
            Self::Unauthorized(_) => "unauthorized",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Convenience result alias for `om-ext-workspace`.
pub type Result<T> = std::result::Result<T, WorkspaceError>;

/// Desired package-registry mirror selection policy for child workspace commands.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorMode {
    /// Probe global upstream vs Mainland China mirrors once at startup and select automatically.
    #[default]
    Auto,
    /// Use default upstream package registries without injecting mirror overrides.
    Global,
    /// Inject Mainland China package registry mirrors for unset environment variables.
    Cn,
}

/// Resolved effective package-registry mirror profile applied to child workspace commands.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorProfile {
    /// Default global upstream registries.
    #[default]
    Global,
    /// Mainland China mirror defaults (`mirrors.aliyun.com`, `registry.npmmirror.com`, `goproxy.cn`, `rsproxy.cn`, `hf-mirror.com`).
    Cn,
}

impl MirrorProfile {
    /// Stable lowercase wire label matching serde serialization.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Cn => "cn",
        }
    }
}

impl std::fmt::Display for MirrorProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Desired OS-level sandbox enforcement posture for spawned workspace commands.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// Enable the strongest safe OS-native isolation supported on the current host (e.g. Linux
    /// `oom_score_adj=+1000` + `landlock`) and degrade transparently with explicit diagnostics
    /// when a kernel feature is unavailable.
    #[default]
    Auto,
    /// Require OS-native filesystem sandboxing (e.g. Linux Landlock) and fail fast if unavailable.
    Strict,
    /// Disable OS-native filesystem sandboxing (retains `process-wrap` process-group/JobObject
    /// cleanup and `cap-std` blob path confinement; typical when outer container isolation suffices).
    None,
}

/// Effective OS-native isolation level detected at startup and reported via `workspace.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxLevel {
    /// Linux `landlock` filesystem confinement + `oom_score_adj=+1000` + POSIX `ProcessGroup`.
    LinuxLandlock,
    /// Linux `oom_score_adj=+1000` + POSIX `ProcessGroup` (Landlock unavailable or disabled).
    LinuxProcessGroup,
    /// POSIX `ProcessGroup` isolation only (e.g. macOS host pending Seatbelt seam).
    ProcessGroupOnly,
    /// Windows `JobObject` isolation only (zero `unsafe` Win32 ACL mutation).
    JobObjectOnly,
}

impl SandboxLevel {
    /// Stable lowercase wire label matching serde serialization.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxLandlock => "linux_landlock",
            Self::LinuxProcessGroup => "linux_process_group",
            Self::ProcessGroupOnly => "process_group_only",
            Self::JobObjectOnly => "job_object_only",
        }
    }
}

impl std::fmt::Display for SandboxLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Startup self-check describing the active OS execution & isolation posture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxReport {
    /// Host operating system (`"linux"`, `"macos"`, `"windows"`).
    pub os: String,
    /// Host CPU architecture (`"x86_64"`, `"aarch64"`, etc.).
    pub arch: String,
    /// Requested [`SandboxMode`].
    pub requested_mode: SandboxMode,
    /// Effective [`SandboxLevel`] active for child commands.
    pub effective_level: SandboxLevel,
    /// `true` when Linux Landlock LSM rules are actively applied to child processes.
    pub landlock_active: bool,
    /// `true` when Linux child processes raise `/proc/self/oom_score_adj` to `+1000`.
    pub oom_score_adj_active: bool,
    /// Concise human-readable explanation of active isolation or degradation reason.
    pub note: String,
}

/// Configurable operational limits for `extensions/workspace`.
///
/// Follows O-Machine's anti-stumbling-block convention (`0` / `None` = unlimited) so concurrency,
/// process lifetimes, `yield_ms`, `wait_ms`, and client-side blob sizes never impose artificial
/// walls while bounded output rings keep node memory strictly `O(1)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceLimits {
    /// Default synchronous wait window (`ms`) when `exec` omits `yield_ms` (`20_000` default).
    pub default_yield_ms: u64,
    /// Optional ceiling for caller-requested `exec.yield_ms` (`0` = unlimited default).
    pub max_yield_ms: u64,
    /// Optional ceiling for caller-requested `proc.wait_ms` (`0` = unlimited default).
    pub max_wait_ms: u64,
    /// Maximum concurrent running processes per workspace (`0` = unlimited default).
    pub max_concurrent_procs: usize,
    /// Optional maximum wall-clock lifetime per background process (`None` = unlimited default).
    pub max_proc_lifetime_secs: Option<u64>,
    /// Maximum exited process entries retained in memory per workspace (`64` default; `0` = unlimited).
    pub max_exited_retained: usize,
    /// Optional retention TTL for exited process entries and spool logs (`Some(3600)` default; `None` = until shutdown).
    pub exited_ttl_secs: Option<u64>,
    /// Maximum UTF-8 bytes returned inline inside one `CapabilityResult` frame (`64 KiB` default).
    pub inline_output_bytes: usize,
    /// Per-process bounded in-memory ring capacity (`256 KiB` default; guarantees `O(1)` node RAM).
    pub ram_ring_bytes: usize,
    /// Optional per-process on-disk spool cap (`64 MiB` default; `0` = unlimited).
    pub max_spool_file_bytes: u64,
    /// Optional client-side blob transfer cap (`0` = unlimited default, deferring to server ceiling).
    pub max_blob_transfer_bytes: u64,
    /// Grace window (`ms`) to drain residual pipe bytes after main child exit (`100` default).
    pub pipe_drain_grace_ms: u64,
    /// Grace window (`ms`) between `SIGTERM` and `SIGKILL` during graceful termination (`2_000` default).
    pub kill_grace_ms: u64,
    /// Periodic `CapabilityProgress` heartbeat interval (`ms`) during sync waits (`5_000` default; `0` = disabled).
    pub progress_heartbeat_ms: u64,
}

impl Default for WorkspaceLimits {
    fn default() -> Self {
        Self {
            default_yield_ms: DEFAULT_YIELD_MS,
            max_yield_ms: 0,
            max_wait_ms: 0,
            max_concurrent_procs: 0,
            max_proc_lifetime_secs: None,
            max_exited_retained: DEFAULT_MAX_EXITED_RETAINED,
            exited_ttl_secs: Some(DEFAULT_EXITED_TTL_SECS),
            inline_output_bytes: DEFAULT_INLINE_OUTPUT_BYTES,
            ram_ring_bytes: DEFAULT_RAM_RING_BYTES,
            max_spool_file_bytes: DEFAULT_MAX_SPOOL_FILE_BYTES,
            max_blob_transfer_bytes: 0,
            pipe_drain_grace_ms: DEFAULT_PIPE_DRAIN_GRACE_MS,
            kill_grace_ms: DEFAULT_KILL_GRACE_MS,
            progress_heartbeat_ms: DEFAULT_PROGRESS_HEARTBEAT_MS,
        }
    }
}

impl WorkspaceLimits {
    /// Resolves the effective synchronous yield window for an `exec` call.
    #[must_use]
    pub fn resolve_yield_duration(&self, requested_ms: Option<u64>) -> Duration {
        let raw = requested_ms.unwrap_or(self.default_yield_ms);
        let effective = if self.max_yield_ms > 0 {
            raw.min(self.max_yield_ms)
        } else {
            raw
        };
        Duration::from_millis(effective)
    }

    /// Resolves the effective wait duration for a `proc` call.
    #[must_use]
    pub fn resolve_wait_duration(&self, requested_ms: Option<u64>) -> Duration {
        let raw = requested_ms.unwrap_or(0);
        let effective = if self.max_wait_ms > 0 {
            raw.min(self.max_wait_ms)
        } else {
            raw
        };
        Duration::from_millis(effective)
    }

    /// Returns the effective inline UTF-8 cap (floored to `512` bytes so diagnostics remain readable).
    #[must_use]
    pub fn effective_inline_output_bytes(&self) -> usize {
        self.inline_output_bytes.max(512)
    }

    /// Returns the effective RAM ring buffer capacity (floored to `4 KiB`).
    #[must_use]
    pub fn effective_ram_ring_bytes(&self) -> usize {
        self.ram_ring_bytes.max(4 * 1024)
    }
}

/// Declarative definition of one mounted workspace exposed as a `CapabilityGroup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMount {
    /// Valid `CapabilityGroup` name (`1..=30` ASCII `[a-zA-Z0-9_-]`, no `"__"`, e.g. `"ws"`).
    pub group: String,
    /// Host directory confined as this workspace's root.
    pub root: PathBuf,
    /// Concise capability claim surfaced in Foreground's `Zone 0B`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
}

impl WorkspaceMount {
    /// Creates a new [`WorkspaceMount`] after validating `group`.
    pub fn new(
        group: impl Into<String>,
        root: impl Into<PathBuf>,
        claim: Option<String>,
    ) -> Result<Self> {
        let group = group.into();
        if !is_valid_group_name(&group) || group == proto::capability::KERNEL_GROUP_NAME {
            return Err(WorkspaceError::InvalidArgument(format!(
                "invalid workspace group name '{group}' (must be 1..=30 ASCII [a-zA-Z0-9_-], without '__' or 'kernel')"
            )));
        }
        let root = root.into();
        if root.as_os_str().is_empty() {
            return Err(WorkspaceError::InvalidArgument(format!(
                "workspace mount '{group}' root path must not be empty"
            )));
        }
        Ok(Self { group, root, claim })
    }

    /// Parses a CLI `--mount <group>=<dir>` specification.
    pub fn parse_spec(spec: &str) -> Result<Self> {
        let Some((group, raw_path)) = spec.split_once('=') else {
            return Err(WorkspaceError::InvalidArgument(format!(
                "invalid mount spec '{spec}' (expected '<group>=<dir>')"
            )));
        };
        let trimmed_group = group.trim();
        let trimmed_path = raw_path.trim();
        if trimmed_path.is_empty() {
            return Err(WorkspaceError::InvalidArgument(format!(
                "mount spec '{spec}' has an empty directory path"
            )));
        }
        Self::new(trimmed_group, PathBuf::from(trimmed_path), None)
    }
}

/// Complete runtime configuration for [`crate::WorkspaceManager`].
#[derive(Debug, Clone)]
pub struct WorkspaceConfig {
    /// One or more named workspace mounts exposed by this extension instance.
    pub mounts: Vec<WorkspaceMount>,
    /// Private directory for process log spools and child `TMPDIR` (strictly outside user workdirs).
    pub spool_dir: PathBuf,
    /// Optional read-only directory where cloud skills are incrementally synced and injected as
    /// `$OMACHINE_SKILLS_DIR` into every spawned child process (`None` disables skill syncing).
    pub skills_dir: Option<PathBuf>,
    /// Optional authenticated [`sdk::OMachineClient`] backing background `$OMACHINE_SKILLS_DIR` sync.
    pub omachine: Option<sdk::OMachineClient>,
    /// When `true`, exposes one-step `install_skill` and `delete_skill` tools on each mount
    /// (defaults to `true` in `oms`-supervised mode, `false` in standalone/remote sidecar mode).
    pub allow_skill_write: bool,
    /// Sanitized baseline environment variables inherited by spawned child commands.
    pub child_env: BTreeMap<String, String>,
    /// Resolved package-registry mirror profile applied to child commands (`Global` by default).
    pub mirror_profile: MirrorProfile,
    /// Desired OS sandbox posture (`Auto` by default).
    pub sandbox_mode: SandboxMode,
    /// Optional path to the current executable used by Linux self-reexec (`_exec-child`).
    pub self_exe: Option<PathBuf>,
    /// When `true` (default), automatically kills running processes owned by a `Bot` upon
    /// `Signal::BotStatusChanged { status: BotStatus::Closed, .. }` (never on `Idle`).
    pub reap_on_bot_close: bool,
    /// Optional Control Plane namespace served by this workspace node (e.g. `Some("workspace")`
    /// or `Some("workspace-macbook")`). `None` runs as a capability-only node without registering
    /// any Control Plane namespace.
    pub control_namespace: Option<String>,
    /// Operational limits (`0` / `None` = unlimited by default).
    pub limits: WorkspaceLimits,
}

/// Running and retained-exited process counts for a workspace mount.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessCounts {
    /// Currently running processes.
    pub running: usize,
    /// Exited or killed processes retained within TTL/retention limits.
    pub exited: usize,
}

/// Lifecycle state of a tracked workspace process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    /// Process is currently running.
    Running,
    /// Process exited cleanly or with a non-zero exit code / signal.
    Exited,
    /// Process was explicitly terminated via `proc(kill=true)`, `Cancel`, or `workspace.kill`.
    Killed,
}

/// Concise process summary returned by `proc()` (list mode) and `workspace.procs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSummary {
    /// Workspace group owning this process (e.g. `"ws"`).
    pub group: String,
    /// Unique process handle within the mount (e.g. `"p1"`).
    pub proc_id: String,
    /// Unforgeable calling [`Actor`] that spawned this process (`Foreground` or `Bot { id, .. }`).
    pub owner: Actor,
    /// OS process ID if still available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Truncated command string for human/model readability.
    pub command: String,
    /// Relative working directory inside the workspace.
    pub cwd: String,
    /// Current lifecycle state.
    pub state: ProcessState,
    /// Process exit code when terminated normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Unix termination signal number when killed by a signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// `true` when OS/cgroup signals strongly indicate an OOM kill.
    #[serde(default, skip_serializing_if = "is_false")]
    pub oom_killed: bool,
    /// Elapsed wall-clock duration in milliseconds.
    pub elapsed_ms: u64,
    /// Milliseconds since the last observed stdout/stderr byte.
    pub silent_for_ms: u64,
    /// Total output bytes captured so far.
    pub total_output_bytes: u64,
    /// Bytes dropped after exceeding `max_spool_file_bytes`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dropped_bytes: u64,
    /// Whether interactive `stdin` pipe is currently open.
    pub stdin_open: bool,
    /// Optional private spool log file path when on-disk spooling is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_path: Option<String>,
}

/// Structured status response for Control Plane `"workspace.status"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceStatusReport {
    /// Active OS isolation self-check report.
    pub sandbox: SandboxReport,
    /// Effective package-registry mirror profile (`global` or `cn`).
    #[serde(default)]
    pub mirror_profile: MirrorProfile,
    /// Private spool root directory.
    pub spool_dir: String,
    /// Optional read-only `$OMACHINE_SKILLS_DIR` sync root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_dir: Option<String>,
    /// Last reconciled cloud skill catalog `root_sha256` (when skill sync is active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_root_sha256: Option<String>,
    /// Number of skills currently materialized under `skills_dir`.
    #[serde(default)]
    pub synced_skills: usize,
    /// Whether `install_skill` / `delete_skill` write tools are exposed on this node.
    #[serde(default)]
    pub allow_skill_write: bool,
    /// Most recent background skill sync error, if any (cleared on next successful sync).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_skill_sync_error: Option<String>,
    /// Active mounts and per-mount process counts.
    pub mounts: Vec<WorkspaceMountStatus>,
    /// Total currently running processes across all mounts.
    pub running_procs: usize,
    /// Total retained exited processes across all mounts.
    pub exited_procs: usize,
}

/// Per-mount summary included in [`WorkspaceStatusReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMountStatus {
    /// Registered group name.
    pub group: String,
    /// Canonical root path on the node.
    pub root: String,
    /// Running process count in this mount.
    pub running_procs: usize,
    /// Exited retained process count in this mount.
    pub exited_procs: usize,
}

/// Structured filter payload for Control Plane `"workspace.procs"`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcsRequest {
    /// Optional workspace mount group filter (e.g. `"ws"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Optional owning [`BotId`] filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
}

/// Structured process list response for Control Plane `"workspace.procs"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcsReport {
    /// Active and retained processes sorted newest-first.
    pub procs: Vec<ProcessSummary>,
}

/// Structured kill request payload for Control Plane `"workspace.kill"`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceKillRequest {
    /// Optional workspace mount group filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Optional specific process identifier to terminate (e.g. `"p1"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_id: Option<String>,
    /// Optional owning [`BotId`] whose running processes should be terminated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// When `true`, terminates every currently running process across matching mounts.
    #[serde(default)]
    pub all: bool,
}

/// Structured kill response for Control Plane `"workspace.kill"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceKillReport {
    /// Process IDs actively running and terminated by this request.
    pub killed: Vec<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
