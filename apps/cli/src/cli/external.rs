// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `git` / `kubectl`-style external subcommand dispatcher (`om <name> ...` -> `om-<name>`).
//!
//! Resolves companion extension CLIs in deterministic priority order:
//! 1. `<cli-dir>/extensions/om-<name>` (installed by `om ext install`)
//! 2. Sibling directory of the running `om` executable (dev builds & release archives)
//! 3. System `$PATH`
//!
//! Injects active resolved connection credentials (`OMACHINE_ENDPOINT`, `OMACHINE_TOKEN`,
//! `OMACHINE_MACHINE_ID`, `OMACHINE_MACHINE`, `OMACHINE_CLI_DIR`, `OMACHINE_JSON`) while
//! allowing `--help` / `-h` / `--version` / `-V` / `help` to pass through without requiring a
//! paired machine.

use std::ffi::OsString;
use std::path::PathBuf;

use proto::ExtensionId;
use tokio::process::Command;

use crate::env::{
    OMACHINE_CLI_DIR, OMACHINE_ENDPOINT, OMACHINE_JSON, OMACHINE_MACHINE, OMACHINE_MACHINE_ID,
    OMACHINE_TOKEN, current_exe_dir, find_executable_in_path, is_executable_file,
};
use crate::error::{CliError, Result};
use crate::layout::{ClientLayout, companion_cli_filename};
use crate::target::{ConnectionTarget, TargetOptions};

/// Resolves and executes an external companion CLI (`om-<name>`) for `args`.
pub async fn run_external_subcommand(
    target_opts: &TargetOptions,
    json_out: bool,
    args: &[OsString],
) -> Result<()> {
    let raw_name = args
        .first()
        .and_then(|s| s.to_str())
        .ok_or_else(|| CliError::InvalidArgument("missing subcommand name".to_owned()))?;
    let ext_id = ExtensionId::new(raw_name).map_err(|_| {
        CliError::InvalidArgument(format!(
            "unknown subcommand '{raw_name}' (extension subcommands must be a valid kebab-case ExtensionId [a-z0-9-])"
        ))
    })?;

    let binary_path = resolve_companion_binary(&target_opts.cli_dir, ext_id.as_str())?;
    let tail = &args[1..];
    let mut cmd = Command::new(&binary_path);
    cmd.args(tail);
    cmd.env(OMACHINE_CLI_DIR, &target_opts.cli_dir);
    if json_out {
        cmd.env(OMACHINE_JSON, "1");
    }

    if !is_meta_help_or_version(tail) {
        let creds = ConnectionTarget::resolve_credentials(target_opts)?;
        cmd.env(OMACHINE_ENDPOINT, &creds.endpoint);
        cmd.env(OMACHINE_TOKEN, creds.token.as_str());
        if let Some(machine_id) = &creds.machine_id {
            cmd.env(OMACHINE_MACHINE_ID, machine_id.as_str());
        } else {
            cmd.env_remove(OMACHINE_MACHINE_ID);
        }
        if let Some(machine_name) = &creds.machine_name {
            cmd.env(OMACHINE_MACHINE, machine_name);
        } else {
            cmd.env_remove(OMACHINE_MACHINE);
        }
    }

    let status = cmd.status().await.map_err(|err| {
        CliError::Config(format!(
            "failed to execute companion CLI '{}': {err}",
            binary_path.display()
        ))
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(CliError::ExternalExit(status.code().unwrap_or(1)))
    }
}

/// Resolves `om-<name>` across `<cli-dir>/extensions/`, sibling dir of `om`, and `$PATH`.
pub fn resolve_companion_binary(cli_dir: &std::path::Path, name: &str) -> Result<PathBuf> {
    let layout = ClientLayout::new(cli_dir);
    let installed_candidate = layout.extension_cli_path(name)?;
    if is_executable_file(&installed_candidate) {
        return Ok(installed_candidate);
    }

    let bin_name = companion_cli_filename(name);
    if let Some(exe_dir) = current_exe_dir() {
        let sibling_candidate = exe_dir.join(&bin_name);
        if is_executable_file(&sibling_candidate) {
            return Ok(sibling_candidate);
        }
    }

    if let Some(path_candidate) = find_executable_in_path(&bin_name) {
        return Ok(path_candidate);
    }

    Err(CliError::InvalidArgument(format!(
        "unknown command '{name}' (companion binary '{bin_name}' not found in '{}', alongside 'om', or on PATH). Run 'om ext list' to inspect installed extensions or 'om ext call <namespace>.<action>' for raw RPC.",
        layout.extensions_dir().display()
    )))
}

fn is_meta_help_or_version(tail: &[OsString]) -> bool {
    tail.iter()
        .any(|arg| matches!(arg.to_str(), Some("-h" | "--help" | "-V" | "--version")))
        || matches!(tail.first().and_then(|arg| arg.to_str()), Some("help"))
}
