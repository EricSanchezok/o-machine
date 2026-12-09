// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-todo`) automatically dispatched by `om todo ...`.

pub mod ui;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, print_json, terminal_width};
use proto::BotId;
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;

use crate::client::TodoControlClient as _;
use crate::contract::{
    ArchiveReason, ExportFormat, Result, TodoClearRequest, TodoError, TodoExportRequest,
    TodoGetRequest, TodoHistoryRequest, TodoListRequest, TodoListState,
};
use crate::env::{detect_color_mode, is_json_env_set};

/// Top-level `om-todo` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-todo",
    version,
    about = "Inspect, archive, and export O-Machine single-Bot todo lists and history"
)]
pub struct TodoCli {
    /// Server connection & output flags injected by `om todo ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Todo operation to execute.
    #[command(subcommand)]
    pub command: TodoCommand,
}

/// Supported subcommands under `om todo`.
#[derive(Debug, Subcommand)]
pub enum TodoCommand {
    /// Show live/paused/completed/archived counts, active config, and `todo.db` diagnostics.
    Status,
    /// List live todo lists across Bots.
    List(ListArgs),
    /// Show one Bot's full live todo list including per-step notes and artifact refs.
    Show(BotTargetArgs),
    /// List immutable archived todo snapshots newest-first.
    History(HistoryArgs),
    /// Administratively archive and clear one Bot's live todo list.
    Clear(BotTargetArgs),
    /// Export live and optionally archived todo lists as Markdown or JSON.
    Export(ExportArgs),
}

/// CLI filter options for `om todo list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter by lifecycle state (`active`, `paused`, `completed`).
    #[arg(long, value_enum)]
    pub state: Option<CliListState>,
    /// Filter by exact Bot ID.
    #[arg(long = "bot")]
    pub bot_id: Option<String>,
    /// Maximum lists to return (`1..=100`, default `20`).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Opaque pagination cursor from a previous listing.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// Positional Bot ID target for `show` and `clear`.
#[derive(Debug, Args)]
pub struct BotTargetArgs {
    /// Target Bot ID.
    pub bot_id: String,
}

/// CLI filter options for `om todo history`.
#[derive(Debug, Args)]
pub struct HistoryArgs {
    /// Filter by exact Bot ID.
    #[arg(long = "bot")]
    pub bot_id: Option<String>,
    /// Filter by archive reason.
    #[arg(long, value_enum)]
    pub reason: Option<CliArchiveReason>,
    /// Maximum archived snapshots to return (`1..=100`, default `20`).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Opaque pagination cursor from a previous listing.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// CLI options for `om todo export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Restrict export to one Bot ID.
    #[arg(long = "bot")]
    pub bot_id: Option<String>,
    /// Include archived history snapshots alongside live lists.
    #[arg(long, default_value_t = false)]
    pub history: bool,
    /// Output format (`markdown` or `json`).
    #[arg(long, value_enum, default_value_t = CliExportFormat::Markdown)]
    pub format: CliExportFormat,
}

/// Clap enum for [`TodoListState`].
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliListState {
    /// Actively running list.
    Active,
    /// Unfinished list paused at turn end.
    Paused,
    /// All items terminal, awaiting turn-end archival.
    Completed,
}

impl From<CliListState> for TodoListState {
    fn from(value: CliListState) -> Self {
        match value {
            CliListState::Active => Self::Active,
            CliListState::Paused => Self::Paused,
            CliListState::Completed => Self::Completed,
        }
    }
}

/// Clap enum for [`ArchiveReason`].
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliArchiveReason {
    /// Completed and archived on turn end.
    Completed,
    /// Replaced via `set`.
    Replaced,
    /// Cleared via `set(items: [])`.
    Cleared,
    /// Reaped on `BotStatus::Closed`.
    BotClosed,
    /// Cleared via `todo.clear`.
    OperatorCleared,
}

impl From<CliArchiveReason> for ArchiveReason {
    fn from(value: CliArchiveReason) -> Self {
        match value {
            CliArchiveReason::Completed => Self::Completed,
            CliArchiveReason::Replaced => Self::Replaced,
            CliArchiveReason::Cleared => Self::Cleared,
            CliArchiveReason::BotClosed => Self::BotClosed,
            CliArchiveReason::OperatorCleared => Self::OperatorCleared,
        }
    }
}

/// Clap enum for [`ExportFormat`].
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliExportFormat {
    /// Structured JSON document.
    Json,
    /// Human-readable Markdown report.
    Markdown,
}

impl From<CliExportFormat> for ExportFormat {
    fn from(value: CliExportFormat) -> Self {
        match value {
            CliExportFormat::Json => Self::Json,
            CliExportFormat::Markdown => Self::Markdown,
        }
    }
}

/// Executes a parsed [`TodoCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: TodoCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_color_mode();
    let client = cli.target.build_client().map_err(TodoError::Transport)?;

    match cli.command {
        TodoCommand::Status => run_status(&client, json_mode, color).await,
        TodoCommand::List(args) => run_list(&client, &args, json_mode, color).await,
        TodoCommand::Show(args) => run_show(&client, &args, json_mode, color).await,
        TodoCommand::History(args) => run_history(&client, &args, json_mode, color).await,
        TodoCommand::Clear(args) => run_clear(&client, &args, json_mode, color).await,
        TodoCommand::Export(args) => run_export(&client, &args, json_mode).await,
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client.todo_status().await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&report).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!("{}", ui::render_status(&report, color, terminal_width()));
    }
    Ok(())
}

async fn run_list(
    client: &OMachineClient,
    args: &ListArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = args.bot_id.as_deref().map(parse_bot_id).transpose()?;
    let req = TodoListRequest {
        state: args.state.map(Into::into),
        bot_id,
        limit: args.limit,
        cursor: args.cursor.clone(),
    };
    let resp = client.todo_list(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!("{}", ui::render_list(&resp, color, terminal_width()));
    }
    Ok(())
}

async fn run_show(
    client: &OMachineClient,
    args: &BotTargetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    let resp = client
        .todo_get(&TodoGetRequest {
            bot_id: bot_id.clone(),
        })
        .await
        .map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_show(bot_id.as_str(), resp.list.as_ref(), color, terminal_width())
        );
    }
    Ok(())
}

async fn run_history(
    client: &OMachineClient,
    args: &HistoryArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = args.bot_id.as_deref().map(parse_bot_id).transpose()?;
    let req = TodoHistoryRequest {
        bot_id,
        reason: args.reason.map(Into::into),
        limit: args.limit,
        cursor: args.cursor.clone(),
    };
    let resp = client.todo_history(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!("{}", ui::render_history(&resp, color, terminal_width()));
    }
    Ok(())
}

async fn run_clear(
    client: &OMachineClient,
    args: &BotTargetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    let resp = client
        .todo_clear(&TodoClearRequest { bot_id })
        .await
        .map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!("{}", ui::render_clear(&resp, color));
    }
    Ok(())
}

async fn run_export(client: &OMachineClient, args: &ExportArgs, json_mode: bool) -> Result<()> {
    let bot_id = args.bot_id.as_deref().map(parse_bot_id).transpose()?;
    let req = TodoExportRequest {
        bot_id,
        include_history: args.history,
        format: args.format.into(),
    };
    let resp = client.todo_export(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        print!("{}", resp.content);
    }
    Ok(())
}

fn parse_bot_id(raw: &str) -> Result<BotId> {
    BotId::new(raw.trim())
        .map_err(|err| TodoError::InvalidArgument(format!("invalid bot_id '{raw}': {err}")))
}

#[allow(clippy::needless_pass_by_value)]
fn map_gw_err(err: sdk::GatewayError) -> TodoError {
    TodoError::Transport(err.to_string())
}
