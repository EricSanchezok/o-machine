// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared POSIX process-group launcher (`process-wrap 11` `ProcessGroup::leader()` + `KillOnDrop`)
//! for Linux and macOS, delegating OS-specific kernel confinement to [`linux`] and [`macos`].

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;

use std::os::unix::process::ExitStatusExt as _;
use std::process::Stdio;
use std::time::Duration;

use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop, ProcessGroup};
use tokio::process::Command;

use crate::contract::{Result, WorkspaceError};
use crate::platform::{ExitDiagnostics, LaunchSpec, NON_INTERACTIVE_ENV_DEFAULTS, SpawnedChild};

const SIGTERM: i32 = 15;

/// Spawns a POSIX child command inside its own process group (`ProcessGroup::leader()` + `KillOnDrop`).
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

    #[cfg(target_os = "linux")]
    let pre_oom_kill_count = linux::read_cgroup_oom_kill_count();
    #[cfg(not(target_os = "linux"))]
    let pre_oom_kill_count = None;

    let mut cmd = build_base_command(spec)?;
    cmd.current_dir(&spec.cwd);
    cmd.env_clear();
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    for (k, v) in NON_INTERACTIVE_ENV_DEFAULTS {
        cmd.env(k, v);
    }
    cmd.env("HOME", &spec.home_dir);
    cmd.env("TMPDIR", &spec.temp_dir);
    #[cfg(target_os = "macos")]
    if !spec.env.contains_key("RUSTUP_HOME")
        && let Some(host_home) = &spec.host_home
    {
        let host_rustup = host_home.join(".rustup");
        if host_rustup.is_dir() {
            cmd.env("RUSTUP_HOME", host_rustup);
        }
    }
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
    wrapped.wrap(ProcessGroup::leader());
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
        pre_oom_kill_count,
    })
}

#[allow(clippy::unnecessary_wraps)] // Linux/macOS command builders are fallible.
fn build_base_command(spec: &LaunchSpec) -> Result<Command> {
    #[cfg(target_os = "linux")]
    {
        if let Some(cmd) = linux::build_self_reexec_command(spec)? {
            return Ok(cmd);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(cmd) = macos::build_seatbelt_command(spec)? {
            return Ok(cmd);
        }
    }
    let shell = select_posix_shell();
    let mut cmd = Command::new(shell);
    cmd.arg("-c").arg(&spec.command);
    Ok(cmd)
}

/// Prefers `/bin/bash` when installed in the container/host, falling back cleanly to `/bin/sh`.
#[must_use]
pub fn select_posix_shell() -> &'static str {
    if std::path::Path::new("/bin/bash").is_file() {
        "/bin/bash"
    } else {
        "/bin/sh"
    }
}

/// Sends `SIGTERM` to the entire process group, waits up to `kill_grace`, and escalates to
/// `SIGKILL` on timeout.
pub async fn terminate_tree(
    child: &mut Box<dyn ChildWrapper>,
    kill_grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let _ = child.signal(SIGTERM);
    if !kill_grace.is_zero()
        && let Ok(res) = tokio::time::timeout(kill_grace, child.wait()).await
    {
        let _ = Box::into_pin(child.kill()).await;
        return res;
    }
    let _ = Box::into_pin(child.kill()).await;
    child.wait().await
}

/// Best-effort cleanup of any lingering grandchildren in the exited child's process group.
pub async fn cleanup_residual_tree(child: &mut Box<dyn ChildWrapper>) {
    let _ = child.signal(SIGTERM);
    let _ = Box::into_pin(child.kill()).await;
}

/// Normalizes Unix exit status and inspects cgroup `oom_kill` counters on Linux.
#[must_use]
pub fn diagnose_exit(
    status: std::process::ExitStatus,
    pre_oom_kill_count: Option<u64>,
    was_explicitly_killed: bool,
) -> ExitDiagnostics {
    let exit_code = status.code();
    let signal = status.signal();

    #[cfg(target_os = "linux")]
    let cgroup_oom_incremented = match (pre_oom_kill_count, linux::read_cgroup_oom_kill_count()) {
        (Some(before), Some(after)) => after > before,
        _ => false,
    };
    #[cfg(not(target_os = "linux"))]
    let cgroup_oom_incremented = {
        let _ = pre_oom_kill_count;
        false
    };

    let oom_killed = !was_explicitly_killed && cgroup_oom_incremented;

    ExitDiagnostics {
        exit_code,
        signal,
        oom_killed,
    }
}
