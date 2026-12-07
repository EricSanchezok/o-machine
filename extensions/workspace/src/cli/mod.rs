// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin companion CLI (`om-workspace`) automatically dispatched by `om workspace ...`.

use clap::{Args, Parser, Subcommand};
use host::theme::{
    ColorMode, print_json, render_header, render_kv_borderless, render_table, success_badge,
    terminal_width, warning_badge,
};
use proto::BotId;
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;

use crate::client::WorkspaceControlClient as _;
use crate::contract::{
    ProcessState, Result, WorkspaceError, WorkspaceKillRequest, WorkspaceProcsRequest,
};
use crate::env::{detect_color_mode, is_json_env_set};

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

    match cli.command {
        WorkspaceCommand::Status => run_status(&client, json_mode, color).await,
        WorkspaceCommand::Procs(args) => run_procs(&client, &args, json_mode, color).await,
        WorkspaceCommand::Kill(args) => run_kill(&client, &args, json_mode, color).await,
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client
        .workspace_status()
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }

    println!("{}", render_header("Workspace Status", color));
    let level = format!("{:?}", report.sandbox.effective_level);
    let mut rows = vec![
        (
            "Host",
            format!("{}/{}", report.sandbox.os, report.sandbox.arch),
        ),
        ("Sandbox Level", level),
        ("Landlock", report.sandbox.landlock_active.to_string()),
        (
            "OOM Score Adj",
            report.sandbox.oom_score_adj_active.to_string(),
        ),
        ("Note", report.sandbox.note),
        ("Mirror Profile", report.mirror_profile.to_string()),
        ("Spool Dir", report.spool_dir),
    ];
    if let Some(skills_dir) = report.skills_dir {
        rows.push(("Skills Dir", skills_dir));
        let root_short = report
            .synced_root_sha256
            .as_deref()
            .map_or("unsynced", |d| d.get(..19).unwrap_or(d));
        rows.push((
            "Synced Skills",
            format!("{} ({root_short})", report.synced_skills),
        ));
    }
    rows.push(("Skill Write", report.allow_skill_write.to_string()));
    if let Some(err) = report.last_skill_sync_error {
        rows.push(("Skill Sync Error", err));
    }
    rows.push((
        "Processes",
        format!(
            "{} running, {} exited retained",
            report.running_procs, report.exited_procs
        ),
    ));
    println!("{}", render_kv_borderless(&rows, color, terminal_width()));
    if !report.mounts.is_empty() {
        let mount_rows: Vec<Vec<String>> = report
            .mounts
            .iter()
            .map(|m| {
                vec![
                    m.group.clone(),
                    m.root.clone(),
                    m.running_procs.to_string(),
                    m.exited_procs.to_string(),
                ]
            })
            .collect();
        println!(
            "\n{}",
            render_table(
                &["Group", "Root", "Running", "Exited"],
                &mount_rows,
                &[0, 2, 3],
                color,
            )
        );
    }
    Ok(())
}

async fn run_procs(
    client: &OMachineClient,
    args: &ProcsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_optional_bot_id(args.bot.as_deref())?;
    let req = WorkspaceProcsRequest {
        group: args.group.clone(),
        bot_id,
    };
    let report = client
        .workspace_procs(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    if report.procs.is_empty() {
        println!("No active or retained workspace processes.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = report
        .procs
        .iter()
        .map(|p| {
            let st = match p.state {
                ProcessState::Running => "running",
                ProcessState::Exited => "exited",
                ProcessState::Killed => "killed",
            };
            let exit = p
                .exit_code
                .map_or_else(|| "-".to_owned(), |c| c.to_string());
            vec![
                p.group.clone(),
                p.proc_id.clone(),
                p.owner.label(),
                st.to_owned(),
                exit,
                format!("{}ms", p.elapsed_ms),
                p.command.clone(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &[
                "Group", "Proc", "Owner", "State", "Exit", "Elapsed", "Command"
            ],
            &rows,
            &[0, 1, 2, 3, 4, 5],
            color,
        )
    );
    Ok(())
}

async fn run_kill(
    client: &OMachineClient,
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
    let report = client
        .workspace_kill(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    if report.killed.is_empty() {
        println!(
            "{} No matching running processes found.",
            warning_badge("WARN", color)
        );
    } else {
        println!(
            "{} Terminated {} process(es): {}",
            success_badge("OK", color),
            report.killed.len(),
            report.killed.join(", ")
        );
    }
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
