// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cloud Linux Sidecar hardening: zero-`unsafe` self-reexec (`_exec-child`) applying
//! `/proc/self/oom_score_adj = +1000`, `landlock 0.4` filesystem confinement (compatible with
//! default unprivileged Docker containers), and cgroup v2 `memory.events` OOM diagnostics.

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::ExitCode;

use landlock::{
    ABI, Access, AccessFs, BitFlags, CompatLevel, Compatible as _, PathBeneath, PathFd, Ruleset,
    RulesetAttr as _, RulesetCreatedAttr as _, RulesetStatus,
};
use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use tokio::process::Command;

use crate::contract::{Result, SandboxLevel, SandboxMode, SandboxReport, WorkspaceError};
use crate::platform::{
    LandlockRuleKind, LaunchSpec, LinuxSandboxPlan, build_linux_sandbox_plan,
    classify_landlock_rule, parse_cgroup_oom_kill_count,
};

/// Internal hidden subcommand name used by zero-`unsafe` Linux self-reexec confinement.
pub const EXEC_CHILD_SUBCOMMAND: &str = "_exec-child";

const OOM_SCORE_ADJ_PATH: &str = "/proc/self/oom_score_adj";
const CGROUP_MEMORY_EVENTS_PATH: &str = "/sys/fs/cgroup/memory.events";
const TARGET_LANDLOCK_ABI: ABI = ABI::V5;

/// Marks the `oms-ext-workspace` daemon non-dumpable (`PR_SET_DUMPABLE = 0`) so same-UID
/// non-root child processes cannot read `/proc/<daemon_pid>/environ` or attach via `ptrace`,
/// while keeping `/proc/self/*` functional for child toolchains (`cargo`, `python3`, `node`).
#[must_use]
pub fn harden_daemon_process() -> bool {
    set_dumpable_behavior(DumpableBehavior::NotDumpable).is_ok()
}

/// Probes Linux Landlock ABI availability and `/proc/self/oom_score_adj` writability at startup.
pub fn probe_sandbox(mode: SandboxMode, self_exe_available: bool) -> Result<SandboxReport> {
    let oom_adj_readable = Path::new(OOM_SCORE_ADJ_PATH).exists();
    let landlock_supported = probe_landlock_support();

    if mode == SandboxMode::Strict {
        if !self_exe_available {
            return Err(WorkspaceError::SandboxUnavailable(
                "strict Linux sandbox requires self executable path for _exec-child confinement"
                    .to_owned(),
            ));
        }
        if !landlock_supported {
            return Err(WorkspaceError::SandboxUnavailable(
                "strict Linux sandbox requested but Landlock LSM is unavailable on this kernel"
                    .to_owned(),
            ));
        }
    }

    let landlock_active = mode != SandboxMode::None && self_exe_available && landlock_supported;
    let oom_score_adj_active = self_exe_available && oom_adj_readable;
    let effective_level = if landlock_active {
        SandboxLevel::LinuxLandlock
    } else {
        SandboxLevel::LinuxProcessGroup
    };

    let note = if landlock_active {
        "Linux Landlock LSM + oom_score_adj=+1000 + POSIX ProcessGroup active via self-reexec"
            .to_owned()
    } else if mode == SandboxMode::None {
        "Landlock disabled by SandboxMode::None; oom_score_adj=+1000 + POSIX ProcessGroup active"
            .to_owned()
    } else if !self_exe_available {
        "self executable unavailable; falling back to POSIX ProcessGroup isolation".to_owned()
    } else {
        "Landlock LSM not supported by host kernel; degraded to oom_score_adj=+1000 + POSIX ProcessGroup".to_owned()
    };

    Ok(SandboxReport {
        os: "linux".to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        requested_mode: mode,
        effective_level,
        landlock_active,
        oom_score_adj_active,
        note,
    })
}

/// Builds a self-reexec `oms-ext-workspace _exec-child --plan-json ...` command when `self_exe`
/// is configured so confinement runs inside the new child process with zero `unsafe` code.
pub fn build_self_reexec_command(spec: &LaunchSpec) -> Result<Option<Command>> {
    let Some(self_exe) = &spec.self_exe else {
        return Ok(None);
    };
    let plan = build_linux_sandbox_plan(
        spec.command.clone(),
        spec.cwd.clone(),
        &spec.workspace_root,
        &spec.temp_dir,
        spec.skills_dir.as_deref(),
        spec.sandbox_mode,
    );
    let encoded = serde_json::to_string(&plan).map_err(|err| {
        WorkspaceError::Process(format!("failed to serialize Linux sandbox plan: {err}"))
    })?;

    let mut cmd = Command::new(self_exe);
    cmd.arg(EXEC_CHILD_SUBCOMMAND)
        .arg("--plan-json")
        .arg(encoded);
    Ok(Some(cmd))
}

/// Executes inside the spawned `_exec-child` process before replacing itself with the user shell:
/// 1. Raises `/proc/self/oom_score_adj` to `+1000` (safe unprivileged kernel hint protecting `oms`).
/// 2. Applies `landlock 0.4` filesystem rulesets when enabled.
/// 3. Replaces itself via safe `CommandExt::exec` into `/bin/bash -c` or `/bin/sh -c`.
pub fn run_exec_child(plan_json: &str) -> ExitCode {
    let plan: LinuxSandboxPlan = match serde_json::from_str(plan_json) {
        Ok(plan) => plan,
        Err(err) => {
            eprintln!("oms-ext-workspace _exec-child: invalid sandbox plan: {err}");
            return ExitCode::from(126);
        }
    };

    if plan.raise_oom_score_adj {
        let _ = std::fs::write(OOM_SCORE_ADJ_PATH, "1000");
    }

    if plan.enable_landlock
        && let Err(err) = apply_landlock_plan(&plan)
    {
        if plan.strict_landlock {
            eprintln!("oms-ext-workspace _exec-child: strict Landlock enforcement failed: {err}");
            return ExitCode::from(126);
        }
        eprintln!(
            "oms-ext-workspace _exec-child: warning: Landlock degraded (continuing under ProcessGroup): {err}"
        );
    }

    let shell = super::select_posix_shell();
    let err = std::process::Command::new(shell)
        .arg("-c")
        .arg(&plan.command)
        .current_dir(&plan.cwd)
        .exec();
    eprintln!("oms-ext-workspace _exec-child: exec('{shell}') failed: {err}");
    ExitCode::from(127)
}

/// Reads the current cgroup v2 `oom_kill` count when running inside a Linux cgroup v2 container.
#[must_use]
pub fn read_cgroup_oom_kill_count() -> Option<u64> {
    let raw = std::fs::read_to_string(CGROUP_MEMORY_EVENTS_PATH).ok()?;
    parse_cgroup_oom_kill_count(&raw)
}

fn probe_landlock_support() -> bool {
    // Require `HardRequirement` against minimum `ABI::V1` (Linux 5.13+) so non-Landlock kernels
    // return an error instead of silently succeeding with a no-op `BestEffort` ruleset.
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_read(ABI::V1))
        .and_then(Ruleset::create)
        .is_ok()
}

fn access_for_rule_kind(kind: LandlockRuleKind) -> BitFlags<AccessFs> {
    match kind {
        LandlockRuleKind::ReadOnlyDir => AccessFs::from_read(TARGET_LANDLOCK_ABI),
        LandlockRuleKind::ReadOnlyFile => {
            AccessFs::from_read(TARGET_LANDLOCK_ABI) & AccessFs::from_file(TARGET_LANDLOCK_ABI)
        }
        LandlockRuleKind::ReadWriteDir => AccessFs::from_all(TARGET_LANDLOCK_ABI),
        LandlockRuleKind::ReadWriteFile => {
            AccessFs::from_all(TARGET_LANDLOCK_ABI) & AccessFs::from_file(TARGET_LANDLOCK_ABI)
        }
    }
}

fn apply_landlock_plan(plan: &LinuxSandboxPlan) -> std::result::Result<(), String> {
    let full_access = AccessFs::from_all(TARGET_LANDLOCK_ABI);

    let mut ruleset = Ruleset::default()
        .handle_access(full_access)
        .map_err(|err| format!("handle_access failed: {err}"))?
        .create()
        .map_err(|err| format!("ruleset create failed: {err}"))?;

    for ro in &plan.read_only_paths {
        let Ok(meta) = std::fs::metadata(ro) else {
            continue;
        };
        if let Ok(fd) = PathFd::new(ro) {
            let access = access_for_rule_kind(classify_landlock_rule(meta.is_dir(), false));
            ruleset = ruleset
                .add_rule(PathBeneath::new(fd, access))
                .map_err(|err| format!("add RO rule '{}' failed: {err}", ro.display()))?;
        }
    }

    for rw in &plan.read_write_paths {
        let Ok(meta) = std::fs::metadata(rw) else {
            continue;
        };
        if let Ok(fd) = PathFd::new(rw) {
            let access = access_for_rule_kind(classify_landlock_rule(meta.is_dir(), true));
            ruleset = ruleset
                .add_rule(PathBeneath::new(fd, access))
                .map_err(|err| format!("add RW rule '{}' failed: {err}", rw.display()))?;
        }
    }

    let status = ruleset
        .restrict_self()
        .map_err(|err| format!("restrict_self failed: {err}"))?;

    if matches!(status.ruleset, RulesetStatus::NotEnforced) {
        return Err("kernel reported RulesetStatus::NotEnforced".to_owned());
    }
    Ok(())
}
