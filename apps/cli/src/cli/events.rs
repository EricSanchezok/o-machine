// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-timeline immutable event tape inspection command (`om events`).

use clap::Args;
use host::theme::render_header;
use serde_json::json;

use crate::cli::ui::{print_events_list, print_json};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI arguments for `om events`.
#[derive(Debug, Args)]
pub struct EventsArgs {
    /// Timeline to inspect (`foreground`, `channel`, `channel:<source_id>`, or `bot:<bot_id>`).
    #[arg(long, default_value = "channel")]
    pub timeline: String,
    /// Return events strictly after this monotonic `Event::id`.
    #[arg(long, default_value_t = 0)]
    pub since: u64,
    /// Maximum number of events to return.
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

/// Resolves shorthand `"channel"` into `"channel:<source_id>"` and queries Control Plane `"event.list"`.
pub async fn run_events(
    target_opts: &TargetOptions,
    args: &EventsArgs,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let timeline = if args.timeline.trim() == "channel" {
        format!("channel:{}", target.source_id)
    } else {
        args.timeline.trim().to_owned()
    };

    let events = target
        .client
        .timeline()
        .events(&timeline, args.since, Some(args.limit))
        .await?;
    if json_out {
        print_json(&json!({ "timeline": timeline, "events": events }))?;
    } else {
        let mode = detect_color_mode();
        println!("{}", render_header(&format!("Events · {timeline}"), mode));
        print_events_list(&events);
    }
    Ok(())
}
