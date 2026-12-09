// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reserved Windows process-launcher seam using `process-wrap 11` (`JobObject` + `KillOnDrop`).
//!
//! Deliberately avoids `unsafe` Win32 Restricted Token / NTFS ACL mutation (per ADR 0009); for
//! strong kernel sandboxing on Windows hosts, run the Linux `oms-ext-workspace` inside Docker / WSL2.

use std::process::Stdio;
use std::time::Duration;

use process_wrap::tokio::{ChildWrapper, CommandWrap, JobObject, KillOnDrop};
use tokio::process::Command;

use crate::contract::{Result, SandboxLevel, SandboxMode, SandboxReport, WorkspaceError};
use crate::platform::{LaunchSpec, NON_INTERACTIVE_ENV_DEFAULTS, SpawnedChild};

/// Reports active Windows execution posture (`JobObject` + `cap-std` blob confinement).
pub fn probe_sandbox(mode: SandboxMode) -> Result<SandboxReport> {
    if mode == SandboxMode::Strict {
        return Err(WorkspaceError::SandboxUnavailable(
            "strict OS filesystem sandbox is not implemented on Windows (use Linux Docker/WSL2 sidecar)"
                .to_owned(),
        ));
    }

    Ok(SandboxReport {
        os: "windows".to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        requested_mode: mode,
        effective_level: SandboxLevel::JobObjectOnly,
        landlock_active: false,
        seatbelt_active: false,
        oom_score_adj_active: false,
        note: "Windows JobObject seam active (zero unsafe Win32 ACL); use Linux Docker/WSL2 sidecar for strict isolation".to_owned(),
    })
}

/// Spawns a Windows command under a `JobObject` (`KillOnDrop`) enforcing UTF-8 console output.
pub fn spawn_child(spec: &LaunchSpec) -> Result<SpawnedChild> {
    std::fs::create_dir_all(&spec.home_dir).map_err(|err| {
        WorkspaceError::Process(format!(
            "failed to create child home dir '{}': {err}",
            spec.home_dir.display()
        ))
    })?;
    std::fs::create_dir_all(&spec.temp_dir).map_err(|err| {
        WorkspaceError::Process(format!(
            "failed to create child temp dir '{}': {err}",
            spec.temp_dir.display()
        ))
    })?;

    let utf8_prelude = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; {}",
        spec.command
    );
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
        .arg(utf8_prelude)
        .current_dir(&spec.cwd)
        .env_clear();

    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    for (k, v) in NON_INTERACTIVE_ENV_DEFAULTS {
        cmd.env(k, v);
    }
    cmd.env("USERPROFILE", &spec.home_dir);
    cmd.env("HOME", &spec.home_dir);
    cmd.env("TEMP", &spec.temp_dir);
    cmd.env("TMP", &spec.temp_dir);
    if let Some(skills_dir) = &spec.skills_dir {
        cmd.env(crate::env::OMACHINE_SKILLS_DIR, skills_dir);
    }

    cmd.stdin(if spec.pipe_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut wrapped = CommandWrap::from(cmd);
    wrapped.wrap(JobObject);
    wrapped.wrap(KillOnDrop);

    let mut child = wrapped
        .spawn()
        .map_err(|err| WorkspaceError::Process(format!("failed to spawn command: {err}")))?;

    let stdin = child.stdin().take();
    let stdout = child.stdout().take();
    let stderr = child.stderr().take();

    Ok(SpawnedChild {
        child,
        stdin,
        stdout,
        stderr,
        pre_oom_kill_count: None,
    })
}

/// Terminates the Windows `JobObject` tree and awaits final exit.
pub async fn terminate_tree(
    child: &mut Box<dyn ChildWrapper>,
    _kill_grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let _ = Box::into_pin(child.kill()).await;
    child.wait().await
}

/// Best-effort cleanup of any residual processes in the Job Object.
pub async fn cleanup_residual_tree(child: &mut Box<dyn ChildWrapper>) {
    let _ = Box::into_pin(child.kill()).await;
}
