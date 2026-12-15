// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Honest multi-platform process launcher and OS sandbox seams:
//! - [`unix`] (shared POSIX `process-wrap` `ProcessGroup::leader()` + `SIGTERM -> SIGKILL`):
//!   - [`unix::linux`]: Cloud Linux Sidecar hardening (`oom_score_adj=+1000` + `landlock 0.4` via
//!     zero-`unsafe` self-reexec `_exec-child`, plus cgroup `memory.events` OOM diagnostics).
//!   - [`unix::macos`]: Native macOS Seatbelt confinement via Apple's `/usr/bin/sandbox-exec`
//!     with `-D` parameterized SBPL rules (zero `unsafe`, zero extra crates, strict write allowlist
//!     + open read/exec + red-line credential/Keychain denies).
//! - [`windows`]: Reserved Windows `JobObject` seam (zero `unsafe` Win32 ACL mutation).

#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use process_wrap::tokio::ChildWrapper;
use serde::{Deserialize, Serialize};

use crate::contract::{Result, SandboxMode, SandboxReport, WorkspaceError};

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
    /// Optional runtime helper directory containing `om-call` (Landlock RO).
    pub call_bin_dir: Option<PathBuf>,
    /// Optional symlink-target directory for `om-call` when symlinked (Landlock RO).
    pub call_bin_target_dir: Option<PathBuf>,
    /// Sanitized environment variables (already stripped of `OMACHINE_*` and secrets).
    pub env: BTreeMap<String, String>,
    /// When `true`, keeps `stdin` piped for `proc(input=...)`; otherwise binds `Stdio::null()`.
    pub pipe_stdin: bool,
    /// Desired OS sandbox posture.
    pub sandbox_mode: SandboxMode,
    /// Optional path to `oms-ext-workspace` enabling Linux zero-`unsafe` self-reexec `_exec-child`.
    pub self_exe: Option<PathBuf>,
    /// Optional real host user `$HOME` directory captured once at daemon startup (used on macOS for
    /// red-line sensitive deny paths and `RUSTUP_HOME` continuity under isolated child `$HOME`).
    pub host_home: Option<PathBuf>,
    /// Optional per-user macOS Darwin temp/cache directories (`DARWIN_USER_TEMP_DIR` /
    /// `DARWIN_USER_CACHE_DIR`) captured once at startup for native Apple/Clang/Swift tools.
    pub darwin_temp_dirs: Vec<PathBuf>,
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
    if let Some(dir) = &spec.call_bin_dir {
        push_unique_path(&mut read_only_paths, dir.clone());
    }
    if let Some(dir) = &spec.call_bin_target_dir {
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

/// Pure, cross-platform description of the macOS Seatbelt confinement plan compiled into a
/// `-D`-parameterized `/usr/bin/sandbox-exec` profile (unit-tested on every OS, enforced on macOS).
///
/// Follows the strict-write / open-read / red-line-deny model aligned with Codex and Claude Code:
/// writes are strictly confined to `read_write_paths`, system/toolchain reads and exec stay open
/// for zero developer friction, and sensitive host credentials/keychains/private stores in
/// `deny_paths` are blocked at the kernel layer via last-match-wins Seatbelt rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacosSandboxPlan {
    /// Shell command string executed after confinement.
    pub command: String,
    /// Canonical working directory (`chdir` target).
    pub cwd: PathBuf,
    /// Directories and character devices granted read-write Seatbelt access (strict write allowlist).
    pub read_write_paths: Vec<PathBuf>,
    /// Red-line sensitive host paths denied for read/write/exec/socket access (last-match-wins).
    pub deny_paths: Vec<PathBuf>,
    /// Whether to apply macOS Seatbelt kernel confinement.
    pub enable_seatbelt: bool,
    /// When `true`, abort child launch if Seatbelt cannot be enforced on this host.
    pub strict_seatbelt: bool,
}

/// Concrete read-write target passed into [`compile_macos_seatbelt_profile`], distinguishing
/// directories (`subpath`) from files/character devices (`literal`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosRwEntry {
    /// Host path to allow for `file-write*` and `file-ioctl`.
    pub path: PathBuf,
    /// `true` for directories (`subpath`), `false` for regular files or `/dev/*` devices (`literal`).
    pub is_dir: bool,
}

/// Compiled `/usr/bin/sandbox-exec` invocation (`-p <policy>` + `-D<key>=<value>` bindings).
///
/// All dynamic host paths are bound strictly via `(param "<KEY>")` and `-D<KEY>=<VALUE>` (adopted
/// from `openai/codex`), eliminating SBPL string-interpolation injection by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosSeatbeltInvocation {
    /// Pure ASCII SBPL policy referencing dynamic paths solely through `(param "...")`.
    pub policy: String,
    /// `(key, value)` pairs passed to `/usr/bin/sandbox-exec` as `-D<key>=<value>`.
    pub params: Vec<(String, String)>,
}

/// Static SBPL base ruleset shared by every confined macOS command.
///
/// Combines Apache-2.0 hardened primitives from `openai/codex` (`seatbelt_base_policy.sbpl`:
/// `kern.grade_cputype` JVM sysctl, same-sandbox signal/process-info) and `always-further/nono`
/// (`crates/nono/src/sandbox/macos.rs`: all 5 legacy + modern Keychain Mach IPC daemon denies,
/// `ipc-posix-sem*` for Python multiprocessing, TTY/PTY `file-ioctl`, `(deny mach-priv*)`).
const MACOS_SEATBELT_BASE_POLICY: &str = "\
(version 1)\n\
(deny default)\n\
(allow process-fork)\n\
(allow process-exec*)\n\
(allow file-map-executable)\n\
(allow process-info* (target self))\n\
(allow process-info* (target same-sandbox))\n\
(allow signal (target self))\n\
(allow signal (target same-sandbox))\n\
(allow sysctl-read)\n\
(allow sysctl-write (sysctl-name \"kern.grade_cputype\"))\n\
(allow mach-lookup)\n\
(deny mach-lookup (global-name \"com.apple.SecurityServer\"))\n\
(deny mach-lookup (global-name \"com.apple.securityd\"))\n\
(deny mach-lookup (global-name \"com.apple.security.keychaind\"))\n\
(deny mach-lookup (global-name \"com.apple.secd\"))\n\
(deny mach-lookup (global-name \"com.apple.security.agent\"))\n\
(allow mach-per-user-lookup)\n\
(allow mach-task-name)\n\
(deny mach-priv*)\n\
(allow ipc-posix-shm-read-data)\n\
(allow ipc-posix-shm-write-data)\n\
(allow ipc-posix-shm-write-create)\n\
(allow ipc-posix-sem*)\n\
(allow system-fsctl)\n\
(allow system-info)\n\
(allow pseudo-tty)\n\
(allow file-ioctl (literal \"/dev/tty\"))\n\
(allow file-ioctl (regex #\"^/dev/ttys[0-9]+$\"))\n\
(allow file-ioctl (regex #\"^/dev/pty[a-z][0-9a-f]+$\"))\n\
(allow file-read*)\n";

/// Standard macOS scratch directories and character devices granted read-write access alongside
/// `workspace_root`, `extra_dirs`, isolated `home_dir`, `temp_dir`, and per-user Darwin temp dirs.
pub const MACOS_SEATBELT_RW_DEFAULTS: &[&str] = &[
    "/tmp",
    "/private/tmp",
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/full",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/dtracehelper",
];

/// Minimal red-line sensitive subpaths under the real host `$HOME` blocked at the macOS Seatbelt
/// kernel layer (keychains, cloud/SSH/registry credentials, browser stores, private messages/mail,
/// and O-Machine daemon/client secrets).
///
/// O-Machine paths target exact sensitive subpaths rather than `~/.o-machine-server` as a whole so
/// supervised `oms ExtensionHost` workspaces (`~/.o-machine-server/workspace` and
/// `~/.o-machine-server/extensions/<id>/data/...`) are never shadowed.
pub const MACOS_REDLINE_DENY_SUBDIRS: &[&str] = &[
    // Cryptographic keys, cloud/registry/CLI credentials, and password managers
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".gcloud",
    ".kube",
    ".docker",
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".vault-token",
    ".terraform.d",
    ".config/op",
    ".1password",
    ".password-store",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    // macOS Keychains & 1Password containers (Mach IPC daemons are also blocked in MACOS_SEATBELT_BASE_POLICY)
    "Library/Keychains",
    "Library/Group Containers/2BUA8C4S2C.com.1password",
    "Library/Application Support/1Password",
    "Library/Containers/com.1password.1password",
    // Browser cookies/passwords & private personal stores
    "Library/Safari",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Application Support/Firefox",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Arc",
    "Library/Application Support/BraveSoftware",
    "Library/Messages",
    "Library/Mail",
    "Library/Cookies",
    // O-Machine client tokens & server secrets (precise subpaths)
    ".o-machine/tokens",
    ".o-machine/machines.toml",
    ".o-machine-server/identity",
    ".o-machine-server/secrets",
    ".o-machine-server/data",
    ".o-machine-server/backups",
    ".o-machine-server/extensions",
    ".o-machine-server/extensions/trust.json",
    ".o-machine-server/extensions/extensions.lock",
    ".o-machine-server/secrets.env",
];

/// Collects strict ancestor directories of `deny_paths` that lie inside any directory in
/// `writable_dirs` (excluding `/`), so [`compile_macos_seatbelt_profile`] can pin them with
/// `(deny file-write-unlink (require-all (vnode-type DIRECTORY) (literal ...)))` and prevent
/// `mv`/rename bypasses when a broad parent directory (such as `$HOME`) is explicitly mounted RW.
#[must_use]
pub fn collect_protected_deny_ancestors(
    deny_paths: &[PathBuf],
    writable_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut ancestors = Vec::new();
    for deny in deny_paths {
        let mut cur = deny.parent();
        while let Some(anc) = cur {
            if anc != Path::new("/") && writable_dirs.iter().any(|rw| anc.starts_with(rw)) {
                push_unique_path(&mut ancestors, anc.to_path_buf());
            }
            cur = anc.parent();
        }
    }
    ancestors
}

/// Compiles resolved macOS Seatbelt read-write targets, red-line deny paths, and move-protected
/// ancestor directories into a `-D`-parameterized [`MacosSeatbeltInvocation`].
pub fn compile_macos_seatbelt_profile(
    rw_entries: &[MacosRwEntry],
    deny_paths: &[PathBuf],
    protected_ancestors: &[PathBuf],
) -> Result<MacosSeatbeltInvocation> {
    let mut policy = String::from(MACOS_SEATBELT_BASE_POLICY);
    let mut params =
        Vec::with_capacity(rw_entries.len() + deny_paths.len() + protected_ancestors.len());

    let mut seen_rw = Vec::<(String, bool)>::new();
    for entry in rw_entries {
        let val = validate_seatbelt_param_path(&entry.path)?;
        if seen_rw
            .iter()
            .any(|(existing, is_dir)| existing == &val && *is_dir == entry.is_dir)
        {
            continue;
        }
        let idx = seen_rw.len();
        seen_rw.push((val.clone(), entry.is_dir));
        let key = format!("RW_{idx}");
        let matcher = if entry.is_dir { "subpath" } else { "literal" };
        let _ = writeln!(policy, "(allow file-write* ({matcher} (param \"{key}\")))");
        let _ = writeln!(policy, "(allow file-ioctl ({matcher} (param \"{key}\")))");
        params.push((key, val));
    }

    policy.push_str("(allow network*)\n(allow system-socket)\n");

    let mut seen_deny = Vec::<String>::new();
    for path in deny_paths {
        let val = validate_seatbelt_param_path(path)?;
        if seen_deny.iter().any(|existing| existing == &val) {
            continue;
        }
        let idx = seen_deny.len();
        seen_deny.push(val.clone());
        let key = format!("DENY_{idx}");
        let _ = writeln!(
            policy,
            "(allow file-read-metadata (subpath (param \"{key}\")))"
        );
        let _ = writeln!(policy, "(deny file-read-data (subpath (param \"{key}\")))");
        let _ = writeln!(policy, "(deny file-write* (subpath (param \"{key}\")))");
        let _ = writeln!(policy, "(deny process-exec* (subpath (param \"{key}\")))");
        let _ = writeln!(
            policy,
            "(deny file-map-executable (subpath (param \"{key}\")))"
        );
        let _ = writeln!(
            policy,
            "(deny network-outbound (subpath (param \"{key}\")))"
        );
        params.push((key, val));
    }

    let mut seen_anc = Vec::<String>::new();
    for anc in protected_ancestors {
        let val = validate_seatbelt_param_path(anc)?;
        if seen_anc.iter().any(|existing| existing == &val) {
            continue;
        }
        let idx = seen_anc.len();
        seen_anc.push(val.clone());
        let key = format!("DENY_ANC_{idx}");
        let _ = writeln!(
            policy,
            "(deny file-write-unlink (require-all (vnode-type DIRECTORY) (literal (param \"{key}\"))))"
        );
        params.push((key, val));
    }

    Ok(MacosSeatbeltInvocation { policy, params })
}

fn validate_seatbelt_param_path(path: &Path) -> Result<String> {
    let Some(raw) = path.to_str() else {
        return Err(WorkspaceError::Process(format!(
            "Seatbelt path '{}' is not valid UTF-8",
            path.display()
        )));
    };
    if raw.is_empty() || raw.contains('\0') {
        return Err(WorkspaceError::Process(
            "Seatbelt path must be non-empty and contain no NUL bytes".to_owned(),
        ));
    }
    Ok(raw.to_owned())
}

/// Builds a deterministic [`MacosSandboxPlan`] directly from a [`LaunchSpec`], enforcing a strict
/// write allowlist and shadow-guarded red-line sensitive denies.
#[must_use]
pub fn build_macos_sandbox_plan(spec: &LaunchSpec) -> MacosSandboxPlan {
    let mut read_write_paths: Vec<PathBuf> = MACOS_SEATBELT_RW_DEFAULTS
        .iter()
        .map(PathBuf::from)
        .collect();
    for dir in &spec.darwin_temp_dirs {
        if !dir.as_os_str().is_empty() {
            push_unique_path(&mut read_write_paths, dir.clone());
        }
    }
    push_unique_path(&mut read_write_paths, spec.workspace_root.clone());
    for extra in &spec.extra_dirs {
        push_unique_path(&mut read_write_paths, extra.clone());
    }
    push_unique_path(&mut read_write_paths, spec.home_dir.clone());
    push_unique_path(&mut read_write_paths, spec.temp_dir.clone());

    let mut granted_roots: Vec<PathBuf> = Vec::with_capacity(3 + spec.extra_dirs.len());
    push_granted_root_variants(&mut granted_roots, &spec.workspace_root);
    for extra in &spec.extra_dirs {
        push_granted_root_variants(&mut granted_roots, extra);
    }
    push_granted_root_variants(&mut granted_roots, &spec.home_dir);
    push_granted_root_variants(&mut granted_roots, &spec.temp_dir);

    let mut deny_paths = Vec::new();
    let system_keychains = PathBuf::from("/Library/Keychains");
    if !deny_shadows_granted_root(&system_keychains, &granted_roots) {
        push_unique_path(&mut deny_paths, system_keychains);
    }
    if let Some(host_home) = &spec.host_home
        && !host_home.as_os_str().is_empty()
    {
        for rel in MACOS_REDLINE_DENY_SUBDIRS {
            let candidate = host_home.join(rel);
            if !deny_shadows_granted_root(&candidate, &granted_roots) {
                push_unique_path(&mut deny_paths, candidate);
            }
        }
    }

    MacosSandboxPlan {
        command: spec.command.clone(),
        cwd: spec.cwd.clone(),
        read_write_paths,
        deny_paths,
        enable_seatbelt: spec.sandbox_mode != SandboxMode::None,
        strict_seatbelt: spec.sandbox_mode == SandboxMode::Strict,
    }
}

/// Detects per-user OS scratch/cache directories needed by native toolchains once at startup
/// (on macOS, queries per-user `DARWIN_USER_TEMP_DIR` / `DARWIN_USER_CACHE_DIR`; empty elsewhere).
#[must_use]
pub fn detect_host_temp_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        unix::macos::detect_darwin_user_temp_dirs()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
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
            return Err(WorkspaceError::SandboxUnavailable(format!(
                "strict sandbox unsupported on OS '{}'",
                std::env::consts::OS
            )));
        }
        Ok(SandboxReport {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            requested_mode: mode,
            effective_level: crate::contract::SandboxLevel::ProcessGroupOnly,
            landlock_active: false,
            seatbelt_active: false,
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

fn push_granted_root_variants(dst: &mut Vec<PathBuf>, root: &Path) {
    push_unique_path(dst, root.to_path_buf());
    if let Ok(canon) = std::fs::canonicalize(root) {
        push_unique_path(dst, canon);
    }
}

/// Shadow-Guard: returns `true` when `deny_candidate` equals or is an ancestor of any explicitly
/// granted writable root, preventing Seatbelt last-match-wins deny rules from accidentally
/// blocking a user-authorized or `oms ExtensionHost`-supervised workspace root.
fn deny_shadows_granted_root(deny_candidate: &Path, granted_roots: &[PathBuf]) -> bool {
    let canonical = std::fs::canonicalize(deny_candidate).ok();
    let parent_canonical = deny_candidate
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .and_then(|canon_parent| {
            deny_candidate
                .file_name()
                .map(|name| canon_parent.join(name))
        });

    granted_roots.iter().any(|root| {
        root.starts_with(deny_candidate)
            || canonical.as_deref().is_some_and(|c| root.starts_with(c))
            || parent_canonical
                .as_deref()
                .is_some_and(|c| root.starts_with(c))
    })
}
