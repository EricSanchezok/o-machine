// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `StateStore` operator CLI commands: `om state { get | set | delete | scan }`.

use clap::{Args, Subcommand};
use host::theme::{muted, success_badge};
use proto::Value;
use serde_json::json;

use crate::cli::ui::{print_json, print_state_scan_table};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om state`.
#[derive(Debug, Subcommand)]
pub enum StateCommand {
    /// Read one JSON value by key (`state.get`).
    Get {
        /// Exact `StateStore` key.
        key: String,
    },
    /// Write one JSON value by key (`state.set`).
    Set {
        /// Exact `StateStore` key.
        key: String,
        /// JSON-encoded value (e.g. `"hello"`, `42`, `{"enabled":true}`).
        value: String,
    },
    /// Delete one key (`state.delete`).
    Delete {
        /// Exact `StateStore` key.
        key: String,
    },
    /// Keyset-paginated prefix scan over `StateStore` (`state.scan`).
    Scan(StateScanArgs),
}

/// CLI arguments for `om state scan`.
#[derive(Debug, Args)]
pub struct StateScanArgs {
    /// Optional key prefix filter (defaults to empty = scan all).
    #[arg(long, default_value = "")]
    pub prefix: String,
    /// Optional exclusive keyset pagination cursor (`key > after`).
    #[arg(long)]
    pub after: Option<String>,
    /// Maximum number of entries to return (`1..=1000`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

/// Executes a `state` subcommand.
pub async fn run_state(
    target_opts: &TargetOptions,
    cmd: StateCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        StateCommand::Get { key } => {
            let value = target.client.state().get(&key).await?;
            if json_out {
                print_json(&json!({ "key": key, "value": value }))?;
            } else if let Some(val) = value {
                print_json(&val)?;
            } else {
                println!(
                    "{}",
                    muted(&format!("Key '{key}' not found."), detect_color_mode())
                );
            }
        }
        StateCommand::Set { key, value } => {
            let parsed: Value = serde_json::from_str(&value).map_err(|err| {
                CliError::InvalidArgument(format!("invalid JSON value for '{key}': {err}"))
            })?;
            target.client.state().set(&key, parsed).await?;
            if json_out {
                print_json(&json!({ "updated": key }))?;
            } else {
                println!(
                    "{}",
                    success_badge(&format!("Updated state key '{key}'."), detect_color_mode())
                );
            }
        }
        StateCommand::Delete { key } => {
            target.client.state().delete(&key).await?;
            if json_out {
                print_json(&json!({ "deleted": key }))?;
            } else {
                println!(
                    "{}",
                    success_badge(&format!("Deleted state key '{key}'."), detect_color_mode())
                );
            }
        }
        StateCommand::Scan(args) => {
            let page = target
                .client
                .state()
                .scan(&args.prefix, args.after.as_deref(), Some(args.limit))
                .await?;
            if json_out {
                print_json(&page)?;
            } else {
                print_state_scan_table(&page);
            }
        }
    }
    Ok(())
}
