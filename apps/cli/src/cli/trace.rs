// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Diagnostic trace inspection command: `om trace list`.

use clap::{Args, Subcommand};
use serde_json::json;

use crate::cli::ui::{print_json, print_traces_table};
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om trace`.
#[derive(Debug, Subcommand)]
pub enum TraceCommand {
    /// List structured diagnostic trace records (`trace.list`).
    List(TraceListArgs),
}

/// CLI arguments for `om trace list`.
#[derive(Debug, Args)]
pub struct TraceListArgs {
    /// Optional trace kind prefix filter (e.g. `oracle.`, `hook.`, `foreground.`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional inclusive start timestamp in Unix milliseconds.
    #[arg(long)]
    pub start_ms: Option<i64>,
    /// Optional inclusive end timestamp in Unix milliseconds.
    #[arg(long)]
    pub end_ms: Option<i64>,
    /// Maximum number of trace records to return (`1..=1000`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

/// Executes a `trace` subcommand.
pub async fn run_trace(
    target_opts: &TargetOptions,
    cmd: TraceCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        TraceCommand::List(args) => {
            let traces = target
                .client
                .telemetry()
                .trace_list(
                    args.start_ms,
                    args.end_ms,
                    args.kind.as_deref(),
                    Some(args.limit),
                )
                .await?;
            if json_out {
                print_json(&json!({ "traces": traces }))?;
            } else {
                print_traces_table(&traces);
            }
        }
    }
    Ok(())
}
