// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Model catalog inspection subcommands: `o-machine model { list }`.

use clap::Subcommand;
use serde_json::json;

use crate::cli::ui::{print_json, print_models_table};
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `o-machine model`.
#[derive(Debug, Subcommand)]
pub enum ModelCommand {
    /// List configured and discovered models exposed by the connected server's `Oracle`.
    List,
}

/// Executes a `model` subcommand.
pub async fn run_model(
    target_opts: &TargetOptions,
    cmd: ModelCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        ModelCommand::List => {
            let models = target.client.list_models().await?;
            if json_out {
                print_json(&json!({ "models": models }))?;
            } else {
                print_models_table(&models);
            }
        }
    }
    Ok(())
}
