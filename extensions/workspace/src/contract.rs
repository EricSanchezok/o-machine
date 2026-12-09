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

/// Control Plane action returning live workspace mounts, sandbox status, environment probe, and process totals.
pub const CONTROL_STATUS: &str = "status";
/// Control Plane action running configuration, mount, and sandbox health checks (`ext.config.test`).
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// Control Plane action listing active and recently exited processes across mounts.
pub const CONTROL_PROCS: &str = "procs";
/// Control Plane action returning full details and an inline tail preview for one workspace process.
pub const CONTROL_PROC_GET: &str = "proc.get";
/// Control Plane action reading bounded process output logs non-destructively (by tail or byte offset).
pub const CONTROL_PROC_LOGS: &str = "proc.logs";
/// Control Plane action writing operator stdin bytes and/or EOF into a running interactive process.
pub const CONTROL_PROC_INPUT: &str = "proc.input";
/// Control Plane action terminating a specific process or all active processes.
pub const CONTROL_KILL: &str = "kill";
/// Control Plane action listing directory entries inside a confined workspace mount.
pub const CONTROL_FS_LIST: &str = "fs.list";
/// Control Plane action reading a bounded UTF-8 text preview of a confined workspace file.
pub const CONTROL_FS_READ: &str = "fs.read";
/// Control Plane action exporting a confined workspace file into `BlobStore` for multi-client download.
pub const CONTROL_FS_EXPORT_BLOB: &str = "fs.export_blob";

/// Custom Signal Bus event emitted when a workspace process spawns.
pub const SIGNAL_PROC_STARTED: &str = "workspace.proc.started";
/// Custom Signal Bus event emitted when a workspace process exits or is killed.
pub const SIGNAL_PROC_EXITED: &str = "workspace.proc.exited";
/// Custom Signal Bus event emitted when `$OMACHINE_SKILLS_DIR` completes a catalog change or error transition.
pub const SIGNAL_SKILLS_SYNCED: &str = "workspace.skills.synced";

/// Declarative `[config]` key selecting package-registry mirror policy (`auto`, `global`, `cn`).
pub const CONFIG_KEY_MIRROR_MODE: &str = "mirror_mode";
/// Declarative `[config]` key selecting OS sandbox posture (`auto`, `strict`, `none`).
pub const CONFIG_KEY_SANDBOX_MODE: &str = "sandbox_mode";
/// Declarative `[config]` key toggling `install_skill` / `delete_skill` tools.
pub const CONFIG_KEY_ALLOW_SKILL_WRITE: &str = "allow_skill_write";
/// Declarative `[config]` key toggling automatic Bot-close process reaping.
pub const CONFIG_KEY_REAP_ON_BOT_CLOSE: &str = "reap_on_bot_close";
/// Declarative `[config]` key setting default synchronous `exec` wait window (`ms`).
pub const CONFIG_KEY_DEFAULT_YIELD_MS: &str = "default_yield_ms";
/// Declarative `[config]` key capping concurrent running processes per mount (`0` = unlimited).
pub const CONFIG_KEY_MAX_CONCURRENT_PROCS: &str = "max_concurrent_procs";
/// Declarative `[config]` key capping background process lifetime in seconds (`0` = unlimited).
pub const CONFIG_KEY_MAX_PROC_LIFETIME_SECS: &str = "max_proc_lifetime_secs";
/// Declarative `[config]` key capping retained exited process summaries per mount (`0` = unlimited).
pub const CONFIG_KEY_MAX_EXITED_RETAINED: &str = "max_exited_retained";
/// Declarative `[config]` key setting exited process retention TTL in seconds (`0` = until shutdown).
pub const CONFIG_KEY_EXITED_TTL_SECS: &str = "exited_ttl_secs";

/// Default tail preview window (`4 KiB`) included in `workspace.proc.get`.
pub const DEFAULT_PROC_DETAIL_TAIL_BYTES: usize = 4 * 1024;
/// Default tail window (`16 KiB`) returned by `workspace.proc.logs` when neither `offset` nor `tail_bytes` is set.
pub const DEFAULT_PROC_LOGS_TAIL_BYTES: usize = 16 * 1024;
/// Default byte budget (`64 KiB`) returned per `workspace.proc.logs` / `workspace.fs.read` response.
pub const DEFAULT_CLIENT_READ_MAX_BYTES: usize = 64 * 1024;
/// Hard ceiling (`256 KiB`) for a single `workspace.proc.logs` or `workspace.fs.read` response.
pub const MAX_CLIENT_READ_BYTES: usize = 256 * 1024;
/// Hard ceiling (`30` seconds) for a single `workspace.proc.logs` long-poll `wait_ms`.
pub const MAX_PROC_LOGS_WAIT_MS: u64 = 30_000;
/// Default entry limit for `workspace.fs.list`.
pub const DEFAULT_FS_LIST_LIMIT: usize = 200;
/// Hard ceiling on entries returned by a single `workspace.fs.list` call.
pub const MAX_FS_LIST_LIMIT: usize = 1_000;
/// Hard ceiling on recursive directory traversal depth for `workspace.fs.list`.
pub const MAX_FS_LIST_DEPTH: usize = 8;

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

impl MirrorMode {
    /// Stable lowercase wire label matching serde serialization.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Global => "global",
            Self::Cn => "cn",
        }
    }
}

impl std::fmt::Display for MirrorMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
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

impl SandboxMode {
    /// Stable lowercase wire label matching serde serialization.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Strict => "strict",
            Self::None => "none",
        }
    }
}

impl std::fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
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
    /// Active host-managed declarative configuration revision (`0` when running standalone/unmanaged).
    #[serde(default)]
    pub config_revision: u64,
    /// Whether processes owned by a `Bot` are reaped automatically upon `BotStatus::Closed`.
    #[serde(default = "default_true")]
    pub reap_on_bot_close: bool,
    /// Active operational limits enforced by this workspace node.
    #[serde(default)]
    pub limits: WorkspaceLimits,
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
    /// Active mounts, environment probes, and per-mount process counts.
    pub mounts: Vec<WorkspaceMountStatus>,
    /// Total currently running processes across all mounts.
    pub running_procs: usize,
    /// Total retained exited processes across all mounts.
    pub exited_procs: usize,
}

/// Serializable read-only environment probe summary attached to each [`WorkspaceMountStatus`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMountProbe {
    /// Basename of the mounted workspace root.
    #[serde(default)]
    pub root_name: String,
    /// Active shell executable invoked by `exec` (e.g. `"/bin/bash"`).
    #[serde(default)]
    pub shell: String,
    /// Whether `.git` exists at the workspace root.
    #[serde(default)]
    pub is_git_repo: bool,
    /// Compact project tags derived from root metadata (`["git", "rust", ...]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_tags: Vec<String>,
    /// Root instruction/documentation files detected (`AGENTS.md`, `CLAUDE.md`, `README.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guidance_files: Vec<String>,
    /// Recognized build/package manifests detected at root (`Cargo.toml`, `package.json`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifests: Vec<String>,
    /// Curated CLI tools detected on the child `PATH` (`rg`, `fd`, `git`, `python3`, `uv`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_tools: Vec<String>,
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
    /// Startup environment and CLI toolchain probe for this mount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<WorkspaceMountProbe>,
}

/// Single diagnostic check item returned by Control Plane `"workspace.test_config"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceHealthCheck {
    /// Short identifier of the probed subsystem (e.g. `"sandbox"`, `"spool_dir"`, `"mount:ws"`).
    pub name: String,
    /// `true` when this check passed.
    pub ok: bool,
    /// Concise diagnostic detail.
    pub detail: String,
}

/// Structured probe response for Control Plane `"workspace.test_config"` (`ext.config.test`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfigTestReport {
    /// Overall health result (`true` when every critical check passed).
    pub ok: bool,
    /// Active declarative configuration revision (`0` when unmanaged/standalone).
    pub config_revision: u64,
    /// Effective OS sandbox isolation level.
    pub sandbox_level: SandboxLevel,
    /// Effective package-registry mirror profile.
    pub mirror_profile: MirrorProfile,
    /// Number of mounted workspaces verified.
    pub mounts_checked: usize,
    /// Individual health check diagnostics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<WorkspaceHealthCheck>,
    /// Concise one-line summary for `om ext config workspace test`.
    pub message: String,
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
    /// Optional lifecycle state filter (`running`, `exited`, `killed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ProcessState>,
}

/// Structured process list response for Control Plane `"workspace.procs"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcsReport {
    /// Active and retained processes sorted newest-first.
    pub procs: Vec<ProcessSummary>,
}

/// Structured detail request for Control Plane `"workspace.proc.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcGetRequest {
    /// Optional workspace mount group (auto-resolved when the node has exactly one mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Target process identifier (e.g. `"p1"`).
    pub proc_id: String,
    /// Optional inline tail preview budget in bytes (`None` defaults to `4 KiB`, `0` skips preview).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_bytes: Option<usize>,
}

/// Full inspection record returned by Control Plane `"workspace.proc.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcDetail {
    /// Standard summary counters and status metadata.
    pub summary: ProcessSummary,
    /// Full (bounded up to `4 KiB`) shell command string launched for this process.
    pub full_command: String,
    /// Unix epoch millisecond timestamp when the process started.
    pub started_at_ms: i64,
    /// Unix epoch millisecond timestamp when the process finished, if terminated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    /// Non-destructive recent UTF-8 tail preview (empty when `tail_bytes == 0`).
    #[serde(default)]
    pub tail_preview: String,
    /// Logical byte offset of the first byte in `tail_preview`.
    #[serde(default)]
    pub tail_start_offset: u64,
    /// Bytes preceding `tail_start_offset` not shown in `tail_preview`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tail_truncated_before: u64,
}

/// Non-destructive log read request for Control Plane `"workspace.proc.logs"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcLogsRequest {
    /// Optional workspace mount group (auto-resolved when the node has exactly one mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Target process identifier (e.g. `"p1"`).
    pub proc_id: String,
    /// Optional starting logical byte offset; when `None`, returns the trailing `tail_bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Trailing byte window used when `offset` is `None` (default `16 KiB`, capped at `256 KiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_bytes: Option<usize>,
    /// Maximum bytes returned in a single cursor-mode response (default `64 KiB`, capped at `256 KiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
    /// Optional zero-busy-poll long-poll duration in ms when `offset >= total_bytes` and running (max `30_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

/// Non-destructive log chunk returned by Control Plane `"workspace.proc.logs"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcLogsResponse {
    /// Owning workspace mount group.
    pub group: String,
    /// Target process identifier.
    pub proc_id: String,
    /// Current lifecycle state at snapshot time.
    pub state: ProcessState,
    /// UTF-8 log slice (never mutates the owning Bot's incremental `proc` cursor).
    pub output: String,
    /// Logical byte offset of the first byte in `output`.
    pub start_offset: u64,
    /// Logical byte offset immediately after `output` (pass back as `offset` for `--follow` streaming).
    pub next_offset: u64,
    /// Total logical bytes captured by the spool so far.
    pub total_bytes: u64,
    /// Bytes dropped from on-disk spooling after hitting `max_spool_file_bytes`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dropped_bytes: u64,
    /// Bytes skipped because the requested `offset` fell behind both disk spool and RAM ring.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub skipped_bytes: u64,
    /// `true` when additional buffered bytes already exist past `next_offset`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_more: bool,
    /// `true` when the process has terminated and `next_offset >= total_bytes`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub eof: bool,
}

/// Operator stdin input request for Control Plane `"workspace.proc.input"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcInputRequest {
    /// Optional workspace mount group (auto-resolved when the node has exactly one mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Target process identifier (e.g. `"p1"`).
    pub proc_id: String,
    /// Optional UTF-8 text written to the process's `stdin` pipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// When `true`, closes `stdin` after writing `input` (or immediately if `input` is omitted).
    #[serde(default)]
    pub eof: bool,
}

/// Operator stdin write receipt returned by Control Plane `"workspace.proc.input"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProcInputResponse {
    /// Updated process summary snapshot.
    pub proc: ProcessSummary,
    /// Exact number of bytes written to `stdin`.
    pub bytes_written: usize,
    /// `true` when `stdin` is closed after this operation.
    pub stdin_closed: bool,
}

/// Entry kind returned by Control Plane `"workspace.fs.list"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceFsEntryKind {
    /// Regular file.
    File,
    /// Subdirectory.
    Dir,
    /// Symbolic link (never followed outside the workspace boundary).
    Symlink,
    /// Any other special entry (FIFO, socket, device).
    Other,
}

impl WorkspaceFsEntryKind {
    /// Stable lowercase wire label matching serde serialization.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::Symlink => "symlink",
            Self::Other => "other",
        }
    }
}

/// One filesystem entry inside a mounted workspace returned by `"workspace.fs.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsEntry {
    /// Normalized POSIX relative path from workspace root (e.g. `"src/lib.rs"`).
    pub path: String,
    /// Entry basename (e.g. `"lib.rs"`).
    pub name: String,
    /// Entry type (`file`, `dir`, `symlink`, `other`).
    pub kind: WorkspaceFsEntryKind,
    /// File byte size (`0` for directories, symlinks, and non-regular entries).
    pub size_bytes: u64,
    /// Optional modification timestamp in Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<i64>,
    /// `true` when Unix executable bits (`0o111`) are set on a regular file.
    #[serde(default, skip_serializing_if = "is_false")]
    pub executable: bool,
}

/// Directory listing request for Control Plane `"workspace.fs.list"`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsListRequest {
    /// Optional workspace mount group (auto-resolved when the node has exactly one mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Optional workspace-relative directory path (defaults to `"."`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// When `true`, recursively traverses subdirectories up to `max_depth`.
    #[serde(default)]
    pub recursive: bool,
    /// Maximum traversal depth (default `1` when non-recursive, `3` when recursive; hard cap `8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<usize>,
    /// When `true`, includes dot-prefixed hidden files and directories (default `false`).
    #[serde(default)]
    pub include_hidden: bool,
    /// Maximum number of entries returned (default `200`, hard cap `1_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Directory listing response for Control Plane `"workspace.fs.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsListResponse {
    /// Owning workspace mount group.
    pub group: String,
    /// Normalized listed directory path (`"."` for root).
    pub path: String,
    /// Deterministic entries sorted directories-first then lexicographically by path.
    pub entries: Vec<WorkspaceFsEntry>,
    /// `true` when additional entries existed beyond `limit`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

/// Bounded file preview request for Control Plane `"workspace.fs.read"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsReadRequest {
    /// Optional workspace mount group (auto-resolved when the node has exactly one mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Workspace-relative path to a regular file.
    pub path: String,
    /// Byte offset to start reading from (default `0`).
    #[serde(default)]
    pub offset_bytes: u64,
    /// Maximum UTF-8 bytes returned (default `64 KiB`, hard cap `256 KiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

/// Bounded file preview response for Control Plane `"workspace.fs.read"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsReadResponse {
    /// Owning workspace mount group.
    pub group: String,
    /// Normalized workspace-relative file path.
    pub path: String,
    /// Detected MIME type (`infer` magic bytes + text-extension fallback).
    pub mime: String,
    /// Total file size in bytes.
    pub size_bytes: u64,
    /// Starting byte offset of this slice.
    pub offset_bytes: u64,
    /// Exact number of source bytes covered by `content` (0 when `is_binary == true`).
    pub bytes_read: usize,
    /// `true` when binary data was detected (`content` is omitted; use `workspace.fs.export_blob`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_binary: bool,
    /// `true` when additional bytes remain past `offset_bytes + bytes_read`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// UTF-8 file text slice (`None` when `is_binary == true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// File export request for Control Plane `"workspace.fs.export_blob"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsExportBlobRequest {
    /// Optional workspace mount group (auto-resolved when the node has exactly one mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Workspace-relative path to a regular file to upload into `oms` `BlobStore`.
    pub path: String,
    /// Optional explicit MIME type override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Optional filename metadata recorded on the blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// File export receipt returned by Control Plane `"workspace.fs.export_blob"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFsExportBlobResponse {
    /// Owning workspace mount group.
    pub group: String,
    /// Content-addressed `BlobId` downloadable via `/v1/blobs/{blob_id}`.
    pub blob_id: String,
    /// Normalized workspace-relative source path.
    pub path: String,
    /// Resolved MIME type uploaded to `BlobStore`.
    pub mime: String,
    /// Optional filename metadata stored with the blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Exact uploaded byte size.
    pub size_bytes: u64,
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

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
