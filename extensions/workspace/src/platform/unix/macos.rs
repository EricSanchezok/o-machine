// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native macOS Seatbelt confinement via Apple's `/usr/bin/sandbox-exec` with `-D` parameterized
//! SBPL rules (zero `unsafe`, zero third-party sandbox crates, aligned with `openai/codex` and
//! Anthropic Claude Code).
//!
//! Architecture & policy (strict-write / open-read / red-line-deny):
//! - Hardcodes `/usr/bin/sandbox-exec` (never resolves from `$PATH`) and binds every dynamic host
//!   path strictly via `-D<KEY>=<VALUE>` + `(param "<KEY>")`, making SBPL syntax injection
//!   impossible by construction.
//! - `/usr/bin/sandbox-exec` applies `sandbox_init()` and immediately `execve`s the target shell
//!   in-place, preserving PID and `process-wrap` `ProcessGroup::leader()` + `KillOnDrop` without
//!   requiring `_exec-child` self-reexec or `self_exe` (working identically in embedded desktop
//!   apps and standalone daemons).
//! - Startup `probe_sandbox` executes a cached one-shot `/usr/bin/sandbox-exec ... /usr/bin/true`
//!   check (`OnceLock`) to honestly detect nested App Sandbox / Seatbelt environments: `Strict`
//!   fails closed, while `Auto` degrades cleanly to `ProcessGroupOnly`.
//! - Source attribution (Apache-2.0): `-D` parameterization, ancestor `file-write-unlink` move
//!   guards, and `kern.grade_cputype` from `openai/codex` (`codex-rs/sandboxing/src/seatbelt.rs`);
//!   all 5 Keychain Mach IPC daemon denies (`SecurityServer`, `securityd`, `security.keychaind`,
//!   `secd`, `security.agent`) and signal/process-info/IPC semantics from `always-further/nono`
//!   (`crates/nono/src/sandbox/macos.rs`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use tokio::process::Command;

use crate::contract::{Result, SandboxLevel, SandboxMode, SandboxReport, WorkspaceError};
use crate::platform::{
    LaunchSpec, MacosRwEntry, build_macos_sandbox_plan, collect_protected_deny_ancestors,
    compile_macos_seatbelt_profile,
};

/// Hardcoded system path to Apple's Seatbelt launcher (never resolved via `$PATH`).
pub const MACOS_SANDBOX_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

const SEATBELT_PROBE_POLICY: &str =
    "(version 1)(deny default)(allow process-exec*)(allow file-read*)";

static SEATBELT_PROBE_RESULT: OnceLock<std::result::Result<(), String>> = OnceLock::new();

/// Detects per-user macOS Darwin temp and cache directories (`DARWIN_USER_TEMP_DIR` and
/// `DARWIN_USER_CACHE_DIR`, under `/var/folders/<xx>/<yy>/{T,C}`) once at startup so native
/// Apple/Clang/Swift/CoreFoundation tools never hit write `EPERM` without opening `/private/var/folders`
/// globally or exposing `/var/folders/<xx>/<yy>/0/`.
#[must_use]
pub fn detect_darwin_user_temp_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for key in ["DARWIN_USER_TEMP_DIR", "DARWIN_USER_CACHE_DIR"] {
        if let Some(dir) = query_getconf_darwin_dir(key)
            && !dirs.iter().any(|existing| existing == &dir)
        {
            dirs.push(dir);
        }
    }
    if dirs.is_empty()
        && let Some(fallback) = crate::env::host_darwin_tmpdir()
        && fallback.is_dir()
    {
        dirs.push(fallback);
    }
    dirs
}

fn query_getconf_darwin_dir(key: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("/usr/bin/getconf")
        .arg(key)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = std::str::from_utf8(&output.stdout).ok()?.trim();
    if !(raw.starts_with("/var/folders/") || raw.starts_with("/private/var/folders/")) {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_dir().then_some(path)
}

fn check_seatbelt_usable() -> &'static std::result::Result<(), String> {
    SEATBELT_PROBE_RESULT.get_or_init(|| {
        if !Path::new(MACOS_SANDBOX_EXEC_PATH).is_file() {
            return Err(format!("{MACOS_SANDBOX_EXEC_PATH} not found"));
        }
        let output = std::process::Command::new(MACOS_SANDBOX_EXEC_PATH)
            .args(["-p", SEATBELT_PROBE_POLICY, "/usr/bin/true"])
            .stdin(Stdio::null())
            .output()
            .map_err(|err| format!("failed to execute {MACOS_SANDBOX_EXEC_PATH}: {err}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            Err(format!(
                "{MACOS_SANDBOX_EXEC_PATH} probe exited with status {}",
                output.status
            ))
        } else {
            Err(detail.to_owned())
        }
    })
}

/// Probes live macOS Seatbelt availability via a cached one-shot `/usr/bin/sandbox-exec` probe,
/// failing fast under `SandboxMode::Strict` and degrading honestly under `SandboxMode::Auto`.
pub fn probe_sandbox(mode: SandboxMode) -> Result<SandboxReport> {
    if mode == SandboxMode::None {
        return Ok(SandboxReport {
            os: "macos".to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            requested_mode: mode,
            effective_level: SandboxLevel::ProcessGroupOnly,
            landlock_active: false,
            seatbelt_active: false,
            oom_score_adj_active: false,
            note: "macOS Seatbelt disabled by SandboxMode::None; POSIX ProcessGroup + cap-std path confinement active"
                .to_owned(),
        });
    }

    match check_seatbelt_usable() {
        Ok(()) => Ok(SandboxReport {
            os: "macos".to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            requested_mode: mode,
            effective_level: SandboxLevel::MacosSeatbelt,
            landlock_active: false,
            seatbelt_active: true,
            oom_score_adj_active: false,
            note: "macOS Seatbelt (strict write allowlist + red-line credential/Keychain denies) + POSIX ProcessGroup active via /usr/bin/sandbox-exec"
                .to_owned(),
        }),
        Err(reason) => {
            if mode == SandboxMode::Strict {
                return Err(WorkspaceError::SandboxUnavailable(format!(
                    "strict macOS Seatbelt sandbox probe failed: {reason}"
                )));
            }
            Ok(SandboxReport {
                os: "macos".to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                requested_mode: mode,
                effective_level: SandboxLevel::ProcessGroupOnly,
                landlock_active: false,
                seatbelt_active: false,
                oom_score_adj_active: false,
                note: format!(
                    "macOS Seatbelt unavailable ({reason}); degraded to POSIX ProcessGroup + cap-std path confinement"
                ),
            })
        }
    }
}

/// Builds a `/usr/bin/sandbox-exec -p <policy> -D... -- <shell> -c <cmd>` command when Seatbelt
/// is active for `spec`; returns `Ok(None)` under `SandboxMode::None` or when `SandboxMode::Auto`
/// degraded due to a nested sandbox host.
pub fn build_seatbelt_command(spec: &LaunchSpec) -> Result<Option<Command>> {
    if spec.sandbox_mode == SandboxMode::None {
        return Ok(None);
    }
    if let Err(reason) = check_seatbelt_usable() {
        if spec.sandbox_mode == SandboxMode::Strict {
            return Err(WorkspaceError::SandboxUnavailable(format!(
                "strict macOS Seatbelt sandbox unavailable: {reason}"
            )));
        }
        return Ok(None);
    }

    let plan = build_macos_sandbox_plan(spec);
    let mut rw_entries = Vec::new();
    let mut writable_dirs = Vec::new();
    for rw in &plan.read_write_paths {
        let Ok(meta) = std::fs::metadata(rw) else {
            continue;
        };
        let is_dir = meta.is_dir();
        for variant in collect_existing_path_variants(rw) {
            if is_dir && !writable_dirs.iter().any(|existing| existing == &variant) {
                writable_dirs.push(variant.clone());
            }
            rw_entries.push(MacosRwEntry {
                path: variant,
                is_dir,
            });
        }
    }

    let mut expanded_denies = Vec::new();
    for deny in &plan.deny_paths {
        for variant in collect_deny_path_variants(deny) {
            if !expanded_denies.iter().any(|existing| existing == &variant) {
                expanded_denies.push(variant);
            }
        }
    }

    let protected_ancestors = collect_protected_deny_ancestors(&expanded_denies, &writable_dirs);
    let invocation =
        compile_macos_seatbelt_profile(&rw_entries, &expanded_denies, &protected_ancestors)?;

    let mut cmd = Command::new(MACOS_SANDBOX_EXEC_PATH);
    cmd.arg("-p").arg(&invocation.policy);
    for (key, value) in &invocation.params {
        cmd.arg(format!("-D{key}={value}"));
    }
    cmd.arg("--")
        .arg(super::select_posix_shell())
        .arg("-c")
        .arg(&plan.command);
    Ok(Some(cmd))
}

fn collect_existing_path_variants(path: &Path) -> Vec<PathBuf> {
    let mut variants = vec![path.to_path_buf()];
    if let Ok(canon) = std::fs::canonicalize(path)
        && !variants.iter().any(|existing| existing == &canon)
    {
        variants.push(canon);
    }
    variants
}

fn collect_deny_path_variants(path: &Path) -> Vec<PathBuf> {
    let mut variants = collect_existing_path_variants(path);
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        let joined = canon_parent.join(name);
        if !variants.iter().any(|existing| existing == &joined) {
            variants.push(joined);
        }
    }
    variants
}
