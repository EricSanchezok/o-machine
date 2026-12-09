// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-todo`) automatically dispatched by `om todo ...`.

pub mod ui;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, print_json, terminal_width, warning_badge};
use proto::BotId;
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;

use crate::client::TodoControlClient as _;
use crate::contract::{
    ArchiveReason, ExportFormat, Result, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED,
    TodoClearRequest, TodoError, TodoExportRequest, TodoGetRequest, TodoHistoryGetRequest,
    TodoHistoryListRequest, TodoItemDraft, TodoItemInsertion, TodoItemPatch, TodoItemStatus,
    TodoListArchivedSignal, TodoListChangedSignal, TodoListRequest, TodoListState, TodoSetRequest,
    TodoUpdateRequest,
};
use crate::env::{detect_color_mode, is_json_env_set};

/// Top-level `om-todo` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-todo",
    version,
    about = "Inspect, edit, stream, archive, and export O-Machine single-Bot todo lists and history"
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
    /// Show one Bot's live todo list (or most recent archived snapshot when idle).
    Show(ShowArgs),
    /// Create, replace, or clear one Bot's live todo list.
    Set(SetArgs),
    /// Append or insert one item into an existing live Bot todo list.
    Add(AddArgs),
    /// Update one existing item's status, title, note, or refs in a live Bot todo list.
    Mark(MarkArgs),
    /// Stream real-time `todo.list.changed` and `todo.list.archived` signals until interrupted.
    Watch(WatchArgs),
    /// Query immutable archived todo snapshots.
    History {
        /// History subcommand (`list` or `show`).
        #[command(subcommand)]
        command: HistoryCommand,
    },
    /// Administratively archive and clear one Bot's live todo list.
    Clear(ClearArgs),
    /// Export live and optionally archived todo lists as Markdown or JSON.
    Export(ExportArgs),
}

/// Subcommands under `om todo history`.
#[derive(Debug, Subcommand)]
pub enum HistoryCommand {
    /// List immutable archived todo snapshots newest-first.
    List(HistoryListArgs),
    /// Show one archived todo snapshot in full by `archive_id`.
    Show(ArchiveTargetArgs),
}

/// CLI filter options for `om todo list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter by lifecycle state (`active`, `paused`, `completed`).
    #[arg(long, value_enum)]
    pub state: Option<CliListState>,
    /// Filter by one or more Bot IDs (repeatable for multi-Bot dashboards).
    #[arg(long = "bot")]
    pub bot_ids: Vec<String>,
    /// Show only lists with at least one blocked item.
    #[arg(long, default_value_t = false)]
    pub blocked: bool,
    /// Include full checklist items inline for each matched Bot.
    #[arg(long, default_value_t = false)]
    pub items: bool,
    /// Maximum lists to return (`1..=100`, default `20`).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Opaque pagination cursor from a previous listing.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// CLI options for `om todo show <bot_id>`.
#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Target Bot ID.
    pub bot_id: String,
    /// Do not fall back to the Bot's most recent archived run when no live list exists.
    #[arg(long, default_value_t = false)]
    pub no_last_archive: bool,
}

/// CLI options for `om todo set <bot_id> [ITEMS...]`.
#[derive(Debug, Args)]
pub struct SetArgs {
    /// Target Bot ID.
    pub bot_id: String,
    /// Optional overarching one-line goal.
    #[arg(long)]
    pub goal: Option<String>,
    /// Optional optimistic concurrency revision guard.
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// Explicitly clear and archive any existing live list.
    #[arg(long, default_value_t = false)]
    pub clear: bool,
    /// Ordered step titles (pass `--clear` with no items to clear).
    pub items: Vec<String>,
}

/// CLI options for `om todo add <bot_id> <title>`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// Target Bot ID.
    pub bot_id: String,
    /// Concise single-line step title.
    pub title: String,
    /// Optional existing item ID to insert immediately after.
    #[arg(long = "after")]
    pub after_id: Option<u32>,
    /// Initial item status (default `pending`).
    #[arg(long, value_enum, default_value_t = CliItemStatus::Pending)]
    pub status: CliItemStatus,
    /// Optional concise note.
    #[arg(long)]
    pub note: Option<String>,
    /// Optional artifact/evidence references (repeatable, max 5).
    #[arg(long = "ref")]
    pub refs: Vec<String>,
    /// Optional optimistic concurrency revision guard.
    #[arg(long)]
    pub expected_revision: Option<u64>,
}

/// CLI options for `om todo mark <bot_id> <item_id> <status>`.
#[derive(Debug, Args)]
pub struct MarkArgs {
    /// Target Bot ID.
    pub bot_id: String,
    /// Existing item ID (`1, 2, 3...`).
    pub item_id: u32,
    /// New item status (`pending`, `in-progress`, `blocked`, `done`, `skipped`).
    #[arg(value_enum)]
    pub status: CliItemStatus,
    /// Optional replacement single-line title.
    #[arg(long)]
    pub title: Option<String>,
    /// Optional replacement note (pass `""` to clear).
    #[arg(long)]
    pub note: Option<String>,
    /// Optional replacement artifact references (repeatable, max 5).
    #[arg(long = "ref")]
    pub refs: Vec<String>,
    /// Explicitly clear existing artifact references on this item.
    #[arg(long, default_value_t = false, conflicts_with = "refs")]
    pub clear_refs: bool,
    /// Optional optimistic concurrency revision guard.
    #[arg(long)]
    pub expected_revision: Option<u64>,
}

/// CLI options for `om todo watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Restrict the live signal stream to one Bot ID.
    #[arg(long = "bot")]
    pub bot_id: Option<String>,
}

/// CLI filter options for `om todo history list`.
#[derive(Debug, Args)]
pub struct HistoryListArgs {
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

/// Positional archive ID target for `om todo history show <archive_id>`.
#[derive(Debug, Args)]
pub struct ArchiveTargetArgs {
    /// Target archive identifier (`tda_<hex>`).
    pub archive_id: String,
}

/// CLI options for `om todo clear <bot_id>`.
#[derive(Debug, Args)]
pub struct ClearArgs {
    /// Target Bot ID.
    pub bot_id: String,
    /// Optional optimistic concurrency revision guard.
    #[arg(long)]
    pub expected_revision: Option<u64>,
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

/// Clap enum for [`TodoItemStatus`].
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliItemStatus {
    /// Not started yet.
    Pending,
    /// Currently being worked on.
    #[value(alias = "in_progress")]
    InProgress,
    /// Blocked on an external dependency or failure.
    Blocked,
    /// Finished successfully.
    Done,
    /// Intentionally skipped.
    Skipped,
}

impl From<CliItemStatus> for TodoItemStatus {
    fn from(value: CliItemStatus) -> Self {
        match value {
            CliItemStatus::Pending => Self::Pending,
            CliItemStatus::InProgress => Self::InProgress,
            CliItemStatus::Blocked => Self::Blocked,
            CliItemStatus::Done => Self::Done,
            CliItemStatus::Skipped => Self::Skipped,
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
    #[value(alias = "bot_closed")]
    BotClosed,
    /// Cleared via `todo.clear`.
    #[value(alias = "operator_cleared")]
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
        TodoCommand::Set(args) => run_set(&client, &args, json_mode, color).await,
        TodoCommand::Add(args) => run_add(&client, &args, json_mode, color).await,
        TodoCommand::Mark(args) => run_mark(&client, &args, json_mode, color).await,
        TodoCommand::Watch(args) => run_watch(&client, &args, json_mode, color).await,
        TodoCommand::History { command } => match command {
            HistoryCommand::List(args) => run_history_list(&client, &args, json_mode, color).await,
            HistoryCommand::Show(args) => run_history_show(&client, &args, json_mode, color).await,
        },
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
    let parsed_bots: Vec<BotId> = args
        .bot_ids
        .iter()
        .map(|raw| parse_bot_id(raw))
        .collect::<Result<Vec<_>>>()?;
    let (bot_id, bot_ids) = match parsed_bots.as_slice() {
        [] => (None, Vec::new()),
        [single] => (Some(single.clone()), Vec::new()),
        _ => (None, parsed_bots),
    };
    let req = TodoListRequest {
        state: args.state.map(Into::into),
        bot_id,
        bot_ids,
        has_blocked: args.blocked.then_some(true),
        include_items: args.items,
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
    args: &ShowArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    let resp = client
        .todo_get(&TodoGetRequest {
            bot_id: bot_id.clone(),
            include_last_archive: !args.no_last_archive,
        })
        .await
        .map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_show(
                bot_id.as_str(),
                resp.list.as_ref(),
                resp.last_archive.as_ref(),
                color,
                terminal_width(),
            )
        );
    }
    Ok(())
}

async fn run_set(
    client: &OMachineClient,
    args: &SetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    if args.clear && !args.items.is_empty() {
        return Err(TodoError::InvalidArgument(
            "cannot combine --clear with item titles".to_owned(),
        ));
    }
    if !args.clear && args.items.is_empty() {
        return Err(TodoError::InvalidArgument(
            "provide at least one item title, or pass --clear to clear the live list".to_owned(),
        ));
    }

    let items = if args.clear {
        Vec::new()
    } else {
        args.items
            .iter()
            .map(|title| TodoItemDraft {
                title: title.clone(),
                status: TodoItemStatus::Pending,
                note: None,
                refs: Vec::new(),
            })
            .collect()
    };

    let req = TodoSetRequest {
        bot_id: bot_id.clone(),
        expected_revision: args.expected_revision,
        goal: args.goal.clone(),
        items,
    };
    let resp = client.todo_set(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_set_result(bot_id.as_str(), &resp, color, terminal_width())
        );
    }
    Ok(())
}

async fn run_add(
    client: &OMachineClient,
    args: &AddArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    let req = TodoUpdateRequest {
        bot_id,
        expected_revision: args.expected_revision,
        goal: None,
        updates: Vec::new(),
        add: vec![TodoItemInsertion {
            title: args.title.clone(),
            after_id: args.after_id,
            status: args.status.into(),
            note: args.note.clone(),
            refs: args.refs.clone(),
        }],
    };
    let resp = client.todo_update(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_update_result(&resp, color, terminal_width())
        );
    }
    Ok(())
}

async fn run_mark(
    client: &OMachineClient,
    args: &MarkArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    if args.clear_refs && !args.refs.is_empty() {
        return Err(TodoError::InvalidArgument(
            "cannot combine --clear-refs with --ref".to_owned(),
        ));
    }
    let refs = if args.clear_refs {
        Some(Vec::new())
    } else if args.refs.is_empty() {
        None
    } else {
        Some(args.refs.clone())
    };
    let req = TodoUpdateRequest {
        bot_id,
        expected_revision: args.expected_revision,
        goal: None,
        updates: vec![TodoItemPatch {
            id: args.item_id,
            status: Some(args.status.into()),
            title: args.title.clone(),
            note: args.note.clone(),
            refs,
        }],
        add: Vec::new(),
    };
    let resp = client.todo_update(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_update_result(&resp, color, terminal_width())
        );
    }
    Ok(())
}

async fn run_watch(
    client: &OMachineClient,
    args: &WatchArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let target_bot = args.bot_id.as_deref().map(parse_bot_id).transpose()?;
    let filter = SignalFilter::topics([SignalTopic::Custom]).with_custom_patterns(["todo.*"]);
    let mut conn = client.connect_signals(filter).await.map_err(map_gw_err)?;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                conn.close().await;
                break;
            }
            frame = conn.recv() => {
                match frame {
                    Some(Ok(SignalServerFrame::Signal { signal: Signal::Custom(custom), .. })) => {
                        render_watch_frame(&custom.name, custom.ts_ms, &custom.payload, target_bot.as_ref(), json_mode, color)?;
                    }
                    Some(Ok(SignalServerFrame::Lagged { channel, skipped })) if !json_mode => {
                        eprintln!(
                            "{} lagged on signal channel '{channel}' (skipped {skipped} events)",
                            warning_badge("LAGGED", color)
                        );
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return Err(map_gw_err(err)),
                    None => break,
                }
            }
        }
    }
    Ok(())
}

fn render_watch_frame(
    name: &str,
    ts_ms: i64,
    payload: &proto::Value,
    target_bot: Option<&BotId>,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match name {
        SIGNAL_LIST_CHANGED => {
            let Ok(sig) = serde_json::from_value::<TodoListChangedSignal>(payload.clone()) else {
                return Ok(());
            };
            if target_bot.is_some_and(|want| want != &sig.bot_id) {
                return Ok(());
            }
            if json_mode {
                let line = serde_json::to_string(&serde_json::json!({
                    "signal": name,
                    "ts_ms": ts_ms,
                    "payload": sig,
                }))
                .map_err(|e| TodoError::Internal(e.to_string()))?;
                println!("{line}");
            } else {
                println!("{}", ui::render_watch_changed(&sig, ts_ms, color));
            }
        }
        SIGNAL_LIST_ARCHIVED => {
            let Ok(sig) = serde_json::from_value::<TodoListArchivedSignal>(payload.clone()) else {
                return Ok(());
            };
            if target_bot.is_some_and(|want| want != &sig.bot_id) {
                return Ok(());
            }
            if json_mode {
                let line = serde_json::to_string(&serde_json::json!({
                    "signal": name,
                    "ts_ms": ts_ms,
                    "payload": sig,
                }))
                .map_err(|e| TodoError::Internal(e.to_string()))?;
                println!("{line}");
            } else {
                println!("{}", ui::render_watch_archived(&sig, ts_ms, color));
            }
        }
        _ => {}
    }
    Ok(())
}

async fn run_history_list(
    client: &OMachineClient,
    args: &HistoryListArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = args.bot_id.as_deref().map(parse_bot_id).transpose()?;
    let req = TodoHistoryListRequest {
        bot_id,
        reason: args.reason.map(Into::into),
        limit: args.limit,
        cursor: args.cursor.clone(),
    };
    let resp = client.todo_history_list(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_history_list(&resp, color, terminal_width())
        );
    }
    Ok(())
}

async fn run_history_show(
    client: &OMachineClient,
    args: &ArchiveTargetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = TodoHistoryGetRequest {
        archive_id: args.archive_id.trim().to_owned(),
    };
    let resp = client.todo_history_get(&req).await.map_err(map_gw_err)?;
    if json_mode {
        print_json(&resp).map_err(|e| TodoError::Internal(e.to_string()))?;
    } else {
        println!(
            "{}",
            ui::render_history_show(
                &req.archive_id,
                resp.archive.as_ref(),
                color,
                terminal_width(),
            )
        );
    }
    Ok(())
}

async fn run_clear(
    client: &OMachineClient,
    args: &ClearArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(&args.bot_id)?;
    let resp = client
        .todo_clear(&TodoClearRequest {
            bot_id,
            expected_revision: args.expected_revision,
        })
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
        if resp.truncated {
            eprintln!(
                "warning: export was truncated at the per-section safety cap; pass --bot <id> to export a single Bot completely."
            );
        }
    }
    Ok(())
}

fn parse_bot_id(raw: &str) -> Result<BotId> {
    BotId::new(raw.trim())
        .map_err(|err| TodoError::InvalidArgument(format!("invalid bot_id '{raw}': {err}")))
}

fn map_gw_err(err: sdk::GatewayError) -> TodoError {
    match err {
        sdk::GatewayError::Control { code, message, .. } => match code.as_str() {
            "conflict" => TodoError::Conflict(message),
            "not_found" => TodoError::NotFound(message),
            "invalid_argument" => TodoError::InvalidArgument(message),
            "unauthorized" | "forbidden" => TodoError::Unauthorized(message),
            "storage_error" => TodoError::Storage(message),
            "control_failed" if message.contains("revision conflict") => {
                TodoError::Conflict(message)
            }
            "control_failed" if message.contains("storage error") => TodoError::Storage(message),
            _ => TodoError::Transport(format!("{code}: {message}")),
        },
        sdk::GatewayError::Unauthorized(msg) | sdk::GatewayError::Forbidden(msg) => {
            TodoError::Unauthorized(msg)
        }
        sdk::GatewayError::InvalidArgument(msg) => TodoError::InvalidArgument(msg),
        sdk::GatewayError::NotFound(msg) => TodoError::NotFound(msg),
        other => TodoError::Transport(other.to_string()),
    }
}
