// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Static prompt slot management: `o-machine slot { list | set | delete }`.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use host::theme::{success_badge, warning_badge};
use serde_json::json;

use crate::cli::ui::{print_json, print_slots_table};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `o-machine slot`.
#[derive(Debug, Subcommand)]
pub enum SlotCommand {
    /// List active `Zone 0C` static prompt slots.
    List,
    /// Create or update a static prompt slot from inline text or `--file`.
    Set(SlotSetArgs),
    /// Delete a static prompt slot by `slot_id`.
    Delete(SlotDeleteArgs),
}

/// CLI arguments for `o-machine slot set`.
#[derive(Debug, Args)]
pub struct SlotSetArgs {
    /// Unique static slot identifier (e.g. `"persona"`, `"style"`).
    pub slot_id: String,
    /// Inline UTF-8 content for the slot (conflicts with `--file`).
    #[arg(conflicts_with = "file")]
    pub content: Option<String>,
    /// Read UTF-8 slot content from a local file (conflicts with positional content).
    #[arg(long, conflicts_with = "content")]
    pub file: Option<PathBuf>,
}

/// CLI arguments for `o-machine slot delete`.
#[derive(Debug, Args)]
pub struct SlotDeleteArgs {
    /// Identifier of the static slot to remove.
    pub slot_id: String,
}

/// Executes a `slot` subcommand.
pub async fn run_slot(target_opts: &TargetOptions, cmd: SlotCommand, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        SlotCommand::List => {
            let slots = target.client.list_slots().await?;
            if json_out {
                print_json(&json!({ "slots": slots }))?;
            } else {
                print_slots_table(&slots);
            }
        }
        SlotCommand::Set(args) => {
            let content = if let Some(path) = &args.file {
                tokio::fs::read_to_string(path).await.map_err(|err| {
                    CliError::InvalidArgument(format!(
                        "cannot read slot file '{}': {err}",
                        path.display()
                    ))
                })?
            } else if let Some(inline) = args.content {
                inline
            } else {
                return Err(CliError::InvalidArgument(
                    "slot set requires either inline <content> or --file <path>".to_owned(),
                ));
            };
            let count = target.client.put_slot(&args.slot_id, &content).await?;
            if json_out {
                print_json(&json!({ "slot_id": args.slot_id, "slots_count": count }))?;
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(
                        &format!(
                            "Updated static slot '{}' ({count} active slot(s)).",
                            args.slot_id
                        ),
                        mode
                    )
                );
            }
        }
        SlotCommand::Delete(args) => {
            let removed = target.client.delete_slot(&args.slot_id).await?;
            if json_out {
                print_json(&json!({ "slot_id": args.slot_id, "removed": removed }))?;
            } else {
                let mode = detect_color_mode();
                if removed {
                    println!(
                        "{}",
                        success_badge(&format!("Deleted static slot '{}'.", args.slot_id), mode)
                    );
                } else {
                    println!(
                        "{}",
                        warning_badge(
                            &format!("Static slot '{}' did not exist.", args.slot_id),
                            mode
                        )
                    );
                }
            }
        }
    }
    Ok(())
}
