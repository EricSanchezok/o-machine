// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Specialist Bot lifecycle and inspection subcommands: `om bot { list | inspect | stop | close }`.

use clap::{Args, Subcommand, ValueEnum};
use host::theme::{render_header, success_badge, warning_badge};
use proto::BotId;
use proto::store::{BotQuery, BotStatus};
use serde_json::json;

use crate::cli::ui::{print_bot_inspect, print_json, render_bots_table_string};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om bot`.
#[derive(Debug, Subcommand)]
pub enum BotCommand {
    /// List specialist bots (optionally filtered by status or keyword).
    List(BotListArgs),
    /// Inspect full details and optional recent timeline events for one specialist bot.
    Inspect(BotInspectArgs),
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
    /// Also fetch up to `N` recent events from `Timeline::Bot(<bot_id>)` (`0` skips events).
    #[arg(long, default_value_t = 0)]
    pub events: usize,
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
        BotCommand::List(args) => {
            let page = target
                .client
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
        }
        BotCommand::Inspect(args) => {
            let bot_id = BotId::new(&args.bot_id)?;
            let Some(bot) = target.client.bots().get(&bot_id).await? else {
                return Err(CliError::Gateway(gateway::GatewayError::NotFound(format!(
                    "bot '{bot_id}' not found"
                ))));
            };
            let events = if args.events > 0 {
                let timeline = format!("bot:{bot_id}");
                target
                    .client
                    .timeline()
                    .events(&timeline, 0, Some(args.events))
                    .await?
            } else {
                Vec::new()
            };
            if json_out {
                print_json(&json!({ "bot": bot, "events": events }))?;
            } else {
                print_bot_inspect(&bot, &events);
            }
        }
        BotCommand::Stop(args) => {
            let bot_id = BotId::new(&args.bot_id)?;
            let stopped = target.client.bots().stop(&bot_id).await?;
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
        }
        BotCommand::Close(args) => {
            let bot_id = BotId::new(&args.bot_id)?;
            let bot = target.client.bots().close(&bot_id).await?;
            if json_out {
                print_json(&json!({ "bot": bot }))?;
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(&format!("Closed bot '{}' ({}).", bot.name, bot.id), mode)
                );
            }
        }
    }
    Ok(())
}
