// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Online capability group inspection subcommands: `om capability { list }`.

use clap::{Args, Subcommand};

use crate::cli::ui::{print_capability_groups_table, print_json};
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om capability` (alias `om cap`).
#[derive(Debug, Subcommand)]
pub enum CapabilityCommand {
    /// List structured online capability groups, owners, exposure tiers, and tools.
    List(CapabilityListArgs),
}

/// CLI arguments for `om capability list`.
#[derive(Debug, Args)]
pub struct CapabilityListArgs {
    /// Expand every capability group to display individual tool descriptions.
    #[arg(short = 'v', long)]
    pub verbose: bool,
}

/// Executes a `capability` subcommand.
pub async fn run_capability(
    target_opts: &TargetOptions,
    cmd: CapabilityCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        CapabilityCommand::List(args) => {
            let snapshot = target.client.runtime().capabilities().await?;
            if json_out {
                print_json(&snapshot)?;
            } else {
                print_capability_groups_table(&snapshot, args.verbose);
            }
        }
    }
    Ok(())
}
