// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Specialist Bot lifecycle and messaging subcommands:
//! `om bot { list | inspect | spawn | talk | stop | close }`.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};
use host::theme::{render_header, success_badge, warning_badge};
use proto::BotId;
use proto::event::{Part, Priority};
use proto::store::{BotQuery, BotStatus};
use sdk::{BotSpawnRequest, BotTalkRequest, OMachineClient};
use serde_json::json;

use crate::cli::attach::upload_attachment;
use crate::cli::ui::{print_bot_inspect, print_json, render_bots_table_string};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om bot`.
#[derive(Debug, Subcommand)]
pub enum BotCommand {
    /// List specialist bots (optionally filtered by status or keyword).
    List(BotListArgs),
    /// Inspect full details and optional latest timeline events for one specialist bot.
    Inspect(BotInspectArgs),
    /// Create a persistent specialist bot (optionally with an initial task message).
    Spawn(BotSpawnArgs),
    /// Send a direct multimodal message (`0ms` non-blocking) to a specialist bot.
    Talk(BotTalkArgs),
    /// Stop an actively running specialist bot (remains addressable for future work).
    Stop(BotIdArgs),
    /// Permanently close and archive a specialist bot.
    Close(BotIdArgs),
}

/// CLI filter enum mapping 1:1 to [`BotStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BotStatusFilter {
    /// Sleeping at zero RAM cost.
    Idle,
    /// Actively executing or queued.
    Running,
    /// Last run failed.
    Failed,
    /// Last run stopped/cancelled.
    Cancelled,
    /// Permanently closed/archived.
    Closed,
}

impl From<BotStatusFilter> for BotStatus {
    fn from(filter: BotStatusFilter) -> Self {
        match filter {
            BotStatusFilter::Idle => Self::Idle,
            BotStatusFilter::Running => Self::Running,
            BotStatusFilter::Failed => Self::Failed,
            BotStatusFilter::Cancelled => Self::Cancelled,
            BotStatusFilter::Closed => Self::Closed,
        }
    }
}

/// CLI scheduling priority enum mapping 1:1 to [`Priority`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum BotPriorityArg {
    /// Background / low-urgency task.
    Low,
    /// Default priority for bot tasks.
    #[default]
    Normal,
    /// High priority queued ahead of normal tasks.
    High,
    /// Preemptive priority interrupting the bot's active step (`PreemptStep`).
    Urgent,
}

impl From<BotPriorityArg> for Priority {
    fn from(value: BotPriorityArg) -> Self {
        match value {
            BotPriorityArg::Low => Self::Low,
            BotPriorityArg::Normal => Self::Normal,
            BotPriorityArg::High => Self::High,
            BotPriorityArg::Urgent => Self::Urgent,
        }
    }
}

/// CLI arguments for `om bot list`.
#[derive(Debug, Args)]
pub struct BotListArgs {
    /// Filter bots by lifecycle status (`idle`, `running`, `failed`, `cancelled`, `closed`).
    #[arg(long, value_enum)]
    pub status: Option<BotStatusFilter>,
    /// Case-insensitive keyword matching name, role, or status note.
    #[arg(long)]
    pub keyword: Option<String>,
    /// Maximum number of bots to return (`1..=200`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

/// CLI arguments for `om bot inspect`.
#[derive(Debug, Args)]
pub struct BotInspectArgs {
    /// Persistent specialist `BotId`.
    pub bot_id: String,
    /// Also fetch up to `N` latest events from `Timeline::Bot(<bot_id>)` (`0` skips events).
    #[arg(long, default_value_t = 0)]
    pub events: usize,
}

/// CLI arguments for `om bot spawn`.
#[derive(Debug, Args)]
pub struct BotSpawnArgs {
    /// Short human-readable handle for the new specialist bot (e.g. `code-auth`).
    pub name: String,
    /// One-sentence responsibility summary shown in rosters and system context.
    #[arg(long)]
    pub role: String,
    /// Optional detailed domain system prompt.
    #[arg(long)]
    pub instructions: Option<String>,
    /// Optional initial task prompt delivered immediately upon creation.
    #[arg(long)]
    pub prompt: Option<String>,
    /// Local file(s) to upload via `POST /v1/blobs` and attach to the initial task (repeatable).
    #[arg(short = 'a', long = "attach")]
    pub attachments: Vec<PathBuf>,
}

/// CLI arguments for `om bot talk`.
#[derive(Debug, Args)]
pub struct BotTalkArgs {
    /// Target persistent specialist `BotId`.
    pub bot_id: String,
    /// Text message to deliver (optional when passing `--attach`).
    pub prompt: Option<String>,
    /// Local file(s) to upload via `POST /v1/blobs` and attach as `Part::Blob` (repeatable).
    #[arg(short = 'a', long = "attach")]
    pub attachments: Vec<PathBuf>,
    /// Scheduling priority (`low`, `normal`, `high`, `urgent`).
    #[arg(long, value_enum, default_value_t = BotPriorityArg::Normal)]
    pub priority: BotPriorityArg,
}

/// Shared `BotId` argument for `bot stop` and `bot close`.
#[derive(Debug, Args)]
pub struct BotIdArgs {
    /// Persistent specialist `BotId`.
    pub bot_id: String,
}

/// Executes a `bot` subcommand.
pub async fn run_bot(target_opts: &TargetOptions, cmd: BotCommand, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        BotCommand::List(args) => handle_bot_list(&target.client, args, json_out).await,
        BotCommand::Inspect(args) => handle_bot_inspect(&target.client, args, json_out).await,
        BotCommand::Spawn(args) => handle_bot_spawn(&target.client, args, json_out).await,
        BotCommand::Talk(args) => handle_bot_talk(&target.client, args, json_out).await,
        BotCommand::Stop(args) => handle_bot_stop(&target.client, args, json_out).await,
        BotCommand::Close(args) => handle_bot_close(&target.client, args, json_out).await,
    }
}

async fn handle_bot_list(client: &OMachineClient, args: BotListArgs, json_out: bool) -> Result<()> {
    let page = client
        .bots()
        .query(&BotQuery {
            status: args.status.map(BotStatus::from),
            keyword: args.keyword,
            cursor: None,
            limit: args.limit.clamp(1, 200),
        })
        .await?;
    if json_out {
        print_json(&page)?;
    } else {
        let mode = detect_color_mode();
        println!("{}", render_header("Specialist Bots", mode));
        println!("{}", render_bots_table_string(&page.items, mode));
    }
    Ok(())
}

async fn handle_bot_inspect(
    client: &OMachineClient,
    args: BotInspectArgs,
    json_out: bool,
) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let Some(bot) = client.bots().get(&bot_id).await? else {
        return Err(CliError::Gateway(sdk::GatewayError::NotFound(format!(
            "bot '{bot_id}' not found"
        ))));
    };
    let events = if args.events > 0 {
        let timeline = format!("bot:{bot_id}");
        client
            .timeline()
            .events_before(&timeline, None, Some(args.events))
            .await?
            .events
    } else {
        Vec::new()
    };
    if json_out {
        print_json(&json!({ "bot": bot, "events": events }))?;
    } else {
        print_bot_inspect(&bot, &events);
    }
    Ok(())
}

async fn handle_bot_spawn(
    client: &OMachineClient,
    args: BotSpawnArgs,
    json_out: bool,
) -> Result<()> {
    let parts = collect_message_parts(client, args.prompt.as_deref(), &args.attachments).await?;
    let req = BotSpawnRequest {
        name: args.name,
        role: args.role,
        instructions: args.instructions,
        parts: (!parts.is_empty()).then_some(parts),
    };
    let bot = client.bots().spawn(&req).await?;
    if json_out {
        print_json(&json!({ "bot": bot }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Spawned bot '{}' ({}).", bot.name, bot.id), mode)
        );
    }
    Ok(())
}

async fn handle_bot_talk(client: &OMachineClient, args: BotTalkArgs, json_out: bool) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let parts = collect_message_parts(client, args.prompt.as_deref(), &args.attachments).await?;
    if parts.is_empty() {
        return Err(CliError::InvalidArgument(
            "bot talk requires a non-empty prompt or at least one --attach file".to_owned(),
        ));
    }
    let priority = Priority::from(args.priority);
    client
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot_id.clone(),
            parts,
            priority,
        })
        .await?;
    if json_out {
        print_json(&json!({
            "bot_id": bot_id,
            "delivered": true,
            "priority": priority,
        }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Delivered message to bot '{bot_id}'."), mode)
        );
    }
    Ok(())
}

async fn handle_bot_stop(client: &OMachineClient, args: BotIdArgs, json_out: bool) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let stopped = client.bots().stop(&bot_id).await?;
    if json_out {
        print_json(&json!({ "bot_id": bot_id, "stopped": stopped }))?;
    } else {
        let mode = detect_color_mode();
        if stopped {
            println!(
                "{}",
                success_badge(&format!("Stopped running bot '{bot_id}'."), mode)
            );
        } else {
            println!(
                "{}",
                warning_badge(&format!("Bot '{bot_id}' was not actively running."), mode)
            );
        }
    }
    Ok(())
}

async fn handle_bot_close(client: &OMachineClient, args: BotIdArgs, json_out: bool) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let bot = client.bots().close(&bot_id).await?;
    if json_out {
        print_json(&json!({ "bot": bot }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Closed bot '{}' ({}).", bot.name, bot.id), mode)
        );
    }
    Ok(())
}

async fn collect_message_parts(
    client: &OMachineClient,
    prompt: Option<&str>,
    attachments: &[PathBuf],
) -> Result<Vec<Part>> {
    let mut parts = Vec::new();
    if let Some(text) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(Part::text(text));
    }
    for path in attachments {
        let (part, _receipt) = upload_attachment(client, path).await?;
        parts.push(part);
    }
    Ok(parts)
}
