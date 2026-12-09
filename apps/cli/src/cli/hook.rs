// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Synchronous boundary hook inspection command: `om hook list`.

use clap::Subcommand;
use serde_json::json;

use crate::cli::ui::{print_hooks_table, print_json};
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om hook`.
#[derive(Debug, Subcommand)]
pub enum HookCommand {
    /// List mounted synchronous boundary hooks in execution order (`hook.list`).
    List,
}

/// Executes a `hook` subcommand.
pub async fn run_hook(target_opts: &TargetOptions, cmd: HookCommand, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        HookCommand::List => {
            let hooks = target.client.runtime().hooks().await?;
            if json_out {
                print_json(&json!({ "hooks": hooks }))?;
            } else {
                print_hooks_table(&hooks);
            }
        }
    }
    Ok(())
}
