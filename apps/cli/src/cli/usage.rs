// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Token consumption and USD billing analytics command (`om usage`).

use clap::Args;
use serde_json::json;

use crate::cli::ui::{print_json, print_usage_records_table, render_usage_summary_string};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI arguments for `om usage`.
#[derive(Debug, Args)]
pub struct UsageArgs {
    /// Filter records/summary by caller prefix (e.g. `"foreground"` or `"bot:"`).
    #[arg(long)]
    pub caller: Option<String>,
    /// Show individual per-call usage records instead of the aggregated summary.
    #[arg(long)]
    pub list: bool,
    /// Maximum number of per-call records to fetch when `--list` is set.
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Inclusive lower bound timestamp in Unix epoch milliseconds.
    #[arg(long)]
    pub start_ms: Option<i64>,
    /// Inclusive upper bound timestamp in Unix epoch milliseconds.
    #[arg(long)]
    pub end_ms: Option<i64>,
}

/// Queries Control Plane `"usage.summary"` or `"usage.list"` and renders the result.
pub async fn run_usage(
    target_opts: &TargetOptions,
    args: &UsageArgs,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    if args.list {
        let records = target
            .client
            .telemetry()
            .usage_list(
                args.start_ms,
                args.end_ms,
                args.caller.as_deref(),
                Some(args.limit),
            )
            .await?;
        if json_out {
            print_json(&json!({ "records": records }))?;
        } else {
            print_usage_records_table(&records);
        }
    } else {
        let summary = target
            .client
            .telemetry()
            .usage_summary(args.start_ms, args.end_ms, args.caller.as_deref())
            .await?;
        if json_out {
            print_json(&summary)?;
        } else {
            let mode = detect_color_mode();
            println!("{}", render_usage_summary_string(&summary, mode));
        }
    }
    Ok(())
}
