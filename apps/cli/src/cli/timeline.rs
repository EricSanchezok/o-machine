// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Timeline context, manual compaction, static surface, channel ledger, and cancel commands:
//! `om timeline { context | compact | surface | channels | cancel }`.

use clap::{Args, Subcommand};
use host::theme::success_badge;
use proto::SourceId;
use sdk::TimelineCompactRequest;
use serde_json::json;

use crate::cli::ui::{
    print_channels_table, print_json, print_timeline_compact_card, print_timeline_context_card,
    print_timeline_surface_card,
};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om timeline`.
#[derive(Debug, Subcommand)]
pub enum TimelineCommand {
    /// Inspect read-only context token occupancy and compaction cursor (`timeline.context`).
    Context(TimelineContextArgs),
    /// Run Turn-boundary manual compaction on Foreground or an idle Bot (`timeline.compact`).
    Compact(TimelineCompactArgs),
    /// Inspect an actor's assembled static `TurnSurface` (`timeline.surface`).
    Surface(TimelineSurfaceArgs),
    /// List merged persisted and online external Channel ledgers (`timeline.channels`).
    Channels(TimelineChannelsArgs),
    /// Cancel active Foreground trajectory/turn(s), optionally scoped by source or `turn_id` (`timeline.cancel`).
    Cancel(TimelineCancelArgs),
}

/// CLI arguments for `om timeline context`.
#[derive(Debug, Args)]
pub struct TimelineContextArgs {
    /// Target timeline (`foreground` or `bot:<id>`).
    #[arg(long, default_value = "foreground")]
    pub timeline: String,
    /// Include the rolling compaction summary text in output.
    #[arg(long)]
    pub summary: bool,
}

/// CLI arguments for `om timeline compact`.
#[derive(Debug, Args)]
pub struct TimelineCompactArgs {
    /// Target timeline (`foreground` or `bot:<id>`).
    #[arg(long, default_value = "foreground")]
    pub timeline: String,
    /// Optional minimum trailing recent turn/step groups to retain uncompressed (`>= 1`).
    #[arg(long)]
    pub keep_recent: Option<usize>,
    /// Optional focus instructions passed to the compactor model.
    #[arg(long)]
    pub instructions: Option<String>,
}

/// CLI arguments for `om timeline surface`.
#[derive(Debug, Args)]
pub struct TimelineSurfaceArgs {
    /// Target timeline (`foreground` or `bot:<id>`).
    #[arg(long, default_value = "foreground")]
    pub timeline: String,
    /// Include the full composed static system prompt text.
    #[arg(long)]
    pub prompt: bool,
}

/// CLI arguments for `om timeline channels`.
#[derive(Debug, Args)]
pub struct TimelineChannelsArgs {
    /// Maximum number of channel ledgers to return (`1..=500`).
    #[arg(long, default_value_t = 100)]
    pub limit: usize,
}

/// CLI arguments for `om timeline cancel`.
#[derive(Debug, Args)]
pub struct TimelineCancelArgs {
    /// Optional triggering channel/extension `SourceId` to scope cancellation.
    #[arg(long)]
    pub source_id: Option<String>,
    /// Optional specific active Foreground `turn_id` (`>= 1`) to cancel.
    #[arg(long)]
    pub turn_id: Option<u64>,
}

/// Executes a `timeline` subcommand.
pub async fn run_timeline(
    target_opts: &TargetOptions,
    cmd: TimelineCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        TimelineCommand::Context(args) => {
            let snap = target
                .client
                .timeline()
                .context(args.timeline.trim(), args.summary)
                .await?;
            if json_out {
                print_json(&snap)?;
            } else {
                print_timeline_context_card(&snap);
            }
        }
        TimelineCommand::Compact(args) => {
            let req = TimelineCompactRequest {
                timeline: args.timeline.trim().to_owned(),
                keep_recent: args.keep_recent,
                instructions: args.instructions,
            };
            let receipt = target.client.timeline().compact(&req).await?;
            if json_out {
                print_json(&receipt)?;
            } else {
                print_timeline_compact_card(&receipt);
            }
        }
        TimelineCommand::Surface(args) => {
            let snap = target
                .client
                .timeline()
                .surface(args.timeline.trim(), args.prompt)
                .await?;
            if json_out {
                print_json(&snap)?;
            } else {
                print_timeline_surface_card(&snap);
            }
        }
        TimelineCommand::Channels(args) => {
            let channels = target.client.timeline().channels(Some(args.limit)).await?;
            if json_out {
                print_json(&json!({ "channels": channels }))?;
            } else {
                print_channels_table(&channels);
            }
        }
        TimelineCommand::Cancel(args) => {
            if args.turn_id == Some(0) {
                return Err(CliError::InvalidArgument(
                    "--turn-id must be >= 1".to_owned(),
                ));
            }
            let source_id = args
                .source_id
                .as_deref()
                .map(|raw| {
                    SourceId::new(raw.trim()).map_err(|err| {
                        CliError::InvalidArgument(format!("invalid --source-id '{raw}': {err}"))
                    })
                })
                .transpose()?;
            let cancelled_source = target
                .client
                .timeline()
                .cancel(source_id.as_ref(), args.turn_id)
                .await?;
            if json_out {
                print_json(&json!({
                    "cancelled": true,
                    "source_id": cancelled_source,
                    "turn_id": args.turn_id,
                }))?;
            } else {
                let mode = detect_color_mode();
                let detail = match args.turn_id {
                    Some(tid) => format!(
                        "Requested cancellation of Foreground turn #{tid} (source: {cancelled_source})."
                    ),
                    None => format!(
                        "Requested cancellation of active Foreground turn(s) (source: {cancelled_source})."
                    ),
                };
                println!("{}", success_badge(&detail, mode));
            }
        }
    }
    Ok(())
}
