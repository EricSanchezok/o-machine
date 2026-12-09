// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin companion CLI (`om-workspace`) automatically dispatched by `om workspace ...`.

pub mod ui;

use clap::{Args, Parser, Subcommand};
use host::theme::{ColorMode, print_json, terminal_width};
use proto::BotId;
use sdk::cli::ExtensionCliTarget;

use crate::cli::ui::{render_workspace_kill, render_workspace_procs, render_workspace_status};
use crate::client::WorkspaceControlClient;
use crate::contract::{
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, Result, WorkspaceError, WorkspaceKillRequest,
    WorkspaceProcsRequest,
};
use crate::env::{OMACHINE_WORKSPACE_CONTROL_NAMESPACE, detect_color_mode, is_json_env_set};

/// Top-level `om-workspace` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-workspace",
    version,
    about = "Inspect and manage O-Machine workspace extension mounts and processes"
)]
pub struct WorkspaceCli {
    /// Server connection & output flags injected by `om workspace ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Target workspace Control Plane namespace (e.g. `workspace`, `workspace-macbook`).
    #[arg(
        long,
        global = true,
        env = OMACHINE_WORKSPACE_CONTROL_NAMESPACE,
        default_value = DEFAULT_WORKSPACE_CONTROL_NAMESPACE
    )]
    pub namespace: String,
    /// Workspace operation to execute.
    #[command(subcommand)]
    pub command: WorkspaceCommand,
}

/// Supported subcommands under `om workspace`.
#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    /// Display active mounts, OS sandbox self-check report, and process totals.
    Status,
    /// List running and recently exited workspace processes.
    Procs(ProcsArgs),
    /// Terminate a specific workspace process, all processes for a bot, or all running processes.
    Kill(KillArgs),
}

/// Arguments for `om workspace procs`.
#[derive(Debug, Args)]
pub struct ProcsArgs {
    /// Optional workspace mount group filter (e.g. `ws`).
    #[arg(long)]
    pub group: Option<String>,
    /// Optional owning `BotId` filter.
    #[arg(long)]
    pub bot: Option<String>,
}

/// Arguments for `om workspace kill`.
#[derive(Debug, Args)]
pub struct KillArgs {
    /// Process identifier to terminate (e.g. `p1`).
    pub proc_id: Option<String>,
    /// Optional workspace mount group filter.
    #[arg(long)]
    pub group: Option<String>,
    /// Terminate all running processes owned by the given `BotId`.
    #[arg(long)]
    pub bot: Option<String>,
    /// Terminate every currently running process across selected mounts.
    #[arg(long)]
    pub all: bool,
}

/// Executes a parsed [`WorkspaceCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: WorkspaceCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_color_mode();
    let client = cli
        .target
        .build_client()
        .map_err(WorkspaceError::Transport)?;
    let workspace = WorkspaceControlClient::new(&client, &cli.namespace)
        .map_err(|err| WorkspaceError::InvalidArgument(err.to_string()))?;

    match cli.command {
        WorkspaceCommand::Status => run_status(&workspace, json_mode, color).await,
        WorkspaceCommand::Procs(args) => run_procs(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Kill(args) => run_kill(&workspace, &args, json_mode, color).await,
    }
}

async fn run_status(
    workspace: &WorkspaceControlClient<'_>,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = workspace
        .status()
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_status(&report, color, terminal_width())
    );
    Ok(())
}

async fn run_procs(
    workspace: &WorkspaceControlClient<'_>,
    args: &ProcsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_optional_bot_id(args.bot.as_deref())?;
    let req = WorkspaceProcsRequest {
        group: args.group.clone(),
        bot_id,
    };
    let report = workspace
        .procs(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_procs(&report.procs, color, terminal_width())
    );
    Ok(())
}

async fn run_kill(
    workspace: &WorkspaceControlClient<'_>,
    args: &KillArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_optional_bot_id(args.bot.as_deref())?;
    if !args.all && args.proc_id.is_none() && bot_id.is_none() {
        return Err(WorkspaceError::InvalidArgument(
            "specify a <proc_id>, pass --bot <bot_id>, or pass --all".to_owned(),
        ));
    }
    let req = WorkspaceKillRequest {
        group: args.group.clone(),
        proc_id: args.proc_id.clone(),
        bot_id,
        all: args.all,
    };
    let report = workspace
        .kill(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_workspace_kill(&report, color));
    Ok(())
}

fn parse_optional_bot_id(raw: Option<&str>) -> Result<Option<BotId>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    BotId::new(trimmed)
        .map(Some)
        .map_err(|err| WorkspaceError::InvalidArgument(format!("invalid --bot '{trimmed}': {err}")))
}
