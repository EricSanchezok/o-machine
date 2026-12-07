// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane service introspection: `om control list`.

use clap::Subcommand;
use serde_json::json;

use crate::cli::ui::{print_control_services_table, print_json};
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om control`.
#[derive(Debug, Subcommand)]
pub enum ControlCommand {
    /// List online Control Plane services, owners, descriptions, and declared actions (`control.list`).
    List,
}

/// Executes a `control` subcommand.
pub async fn run_control(
    target_opts: &TargetOptions,
    cmd: ControlCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        ControlCommand::List => {
            let services = target.client.runtime().controls().await?;
            if json_out {
                print_json(&json!({ "services": services }))?;
            } else {
                print_control_services_table(&services);
            }
        }
    }
    Ok(())
}
