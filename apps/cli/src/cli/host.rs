// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Remote host daemon diagnostics command: `om host doctor`.

use clap::Subcommand;

use crate::cli::ui::{print_doctor_report_card, print_json};
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om host`.
#[derive(Debug, Subcommand)]
pub enum HostCommand {
    /// Run read-only host diagnostics on the connected `oms` daemon (`host.doctor`).
    Doctor,
}

/// Executes a `host` subcommand.
pub async fn run_host(target_opts: &TargetOptions, cmd: HostCommand, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        HostCommand::Doctor => {
            let report = target.client.host().doctor().await?;
            if json_out {
                print_json(&report)?;
            } else {
                print_doctor_report_card(&report);
            }
        }
    }
    Ok(())
}
