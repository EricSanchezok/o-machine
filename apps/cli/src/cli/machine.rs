// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local multi-machine profile management: `o-machine machine { list | use | remove }`.

use clap::{Args, Subcommand};
use host::theme::{muted, success_badge};
use serde_json::json;

use crate::cli::ui::{print_json, print_machines_table};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `o-machine machine`.
#[derive(Debug, Subcommand)]
pub enum MachineCommand {
    /// List all paired machines stored in `machines.toml`.
    List,
    /// Switch the default active machine used when `--machine` is omitted.
    Use(MachineNameArgs),
    /// Remove a local machine profile and delete its `0600` bearer token file.
    Remove(MachineNameArgs),
}

/// Shared machine alias selector for `machine use` and `machine remove`.
#[derive(Debug, Args)]
pub struct MachineNameArgs {
    /// Local machine profile alias stored in `machines.toml`.
    pub name: String,
}

/// Executes a `machine` subcommand.
pub fn run_machine(target_opts: &TargetOptions, cmd: MachineCommand, json_out: bool) -> Result<()> {
    let store = ConnectionTarget::store_for(target_opts);
    match cmd {
        MachineCommand::List => {
            let cfg = store.load_config()?;
            if json_out {
                print_json(&cfg)?;
            } else {
                print_machines_table(&cfg);
            }
        }
        MachineCommand::Use(args) => {
            let profile = store.set_active(&args.name)?;
            if json_out {
                print_json(&json!({ "active_machine": args.name, "profile": profile }))?;
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(
                        &format!("Active machine switched to '{}'.", args.name),
                        mode
                    )
                );
            }
        }
        MachineCommand::Remove(args) => {
            let removed = store.remove_machine(&args.name)?;
            if json_out {
                print_json(&json!({ "removed": args.name, "profile": removed }))?;
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(
                        &format!("Removed local profile '{}' and its token file.", args.name),
                        mode
                    )
                );
                println!(
                    "{}",
                    muted(
                        &format!(
                            "Tip: to revoke server access as well, run `o-machine token revoke {}` from another paired device.",
                            removed.token_id
                        ),
                        mode
                    )
                );
            }
        }
    }
    Ok(())
}
