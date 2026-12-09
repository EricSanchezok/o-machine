// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-timeline immutable event tape commands: `om events { list | get | search }`.

use clap::{Args, Subcommand};
use host::theme::{muted, render_header};
use proto::SourceId;
use sdk::{EventGetRequest, EventSearchRequest};
use serde_json::json;

use crate::cli::ui::{print_events_list, print_json};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om events`.
#[derive(Debug, Subcommand)]
pub enum EventsCommand {
    /// Paginate events on a timeline (`event.list`).
    List(EventsListArgs),
    /// Fetch one exact event by ID with an optional symmetric context window (`event.get`).
    Get(EventsGetArgs),
    /// Search a timeline by keyword, event kind, timestamp window, and cursor (`event.search`).
    Search(EventsSearchArgs),
}

/// CLI arguments for `om events list`.
#[derive(Debug, Args)]
pub struct EventsListArgs {
    /// Timeline to inspect (`foreground`, `channel`, `channel:<source_id>`, or `bot:<bot_id>`).
    #[arg(long, default_value = "channel")]
    pub timeline: String,
    /// Return events strictly after this monotonic `Event::id` (forward pagination; `0` = oldest).
    #[arg(long, conflicts_with = "before")]
    pub since: Option<u64>,
    /// Return the latest events strictly before this monotonic `Event::id` (backward pagination).
    #[arg(long, conflicts_with = "since")]
    pub before: Option<u64>,
    /// Maximum number of events to return.
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

/// CLI arguments for `om events get`.
#[derive(Debug, Args)]
pub struct EventsGetArgs {
    /// Exact monotonic `Event::id` to fetch (`>= 1`).
    pub event_id: u64,
    /// Target timeline (`foreground`, `channel`, `channel:<source_id>`, or `bot:<bot_id>`).
    #[arg(long, default_value = "channel")]
    pub timeline: String,
    /// Optional symmetric neighborhood count (`0..=50`) returning surrounding events.
    #[arg(long, default_value_t = 0)]
    pub around: usize,
}

/// CLI arguments for `om events search`.
#[derive(Debug, Args)]
pub struct EventsSearchArgs {
    /// Optional case-insensitive keyword matching event text, tool names, or sources.
    pub query: Option<String>,
    /// Target timeline (`foreground`, `channel`, `channel:<source_id>`, or `bot:<bot_id>`).
    #[arg(long, default_value = "channel")]
    pub timeline: String,
    /// Optional repeatable event kind filter (`user`, `assistant`, `capability_result`).
    #[arg(long = "kind")]
    pub kinds: Vec<String>,
    /// Optional inclusive lower Unix-ms timestamp bound.
    #[arg(long)]
    pub since_ms: Option<i64>,
    /// Optional inclusive upper Unix-ms timestamp bound.
    #[arg(long)]
    pub until_ms: Option<i64>,
    /// Optional backward pagination cursor (`id < before`).
    #[arg(long)]
    pub before: Option<u64>,
    /// Maximum number of matching events to return (`1..=200`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

fn resolve_timeline_arg(raw: &str, source_id: &SourceId) -> String {
    let trimmed = raw.trim();
    if trimmed == "channel" {
        format!("channel:{source_id}")
    } else {
        trimmed.to_owned()
    }
}

/// Executes an `events` subcommand.
pub async fn run_events(
    target_opts: &TargetOptions,
    cmd: EventsCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        EventsCommand::List(args) => run_events_list(&target, &args, json_out).await,
        EventsCommand::Get(args) => run_events_get(&target, &args, json_out).await,
        EventsCommand::Search(args) => run_events_search(&target, &args, json_out).await,
    }
}

async fn run_events_list(
    target: &ConnectionTarget,
    args: &EventsListArgs,
    json_out: bool,
) -> Result<()> {
    let timeline = resolve_timeline_arg(&args.timeline, &target.source_id);
    let page = if let Some(since_id) = args.since {
        target
            .client
            .timeline()
            .events_since(&timeline, since_id, Some(args.limit))
            .await?
    } else {
        target
            .client
            .timeline()
            .events_before(&timeline, args.before, Some(args.limit))
            .await?
    };

    if json_out {
        print_json(&json!({
            "timeline": timeline,
            "events": page.events,
            "has_more": page.has_more,
        }))?;
    } else {
        let mode = detect_color_mode();
        println!("{}", render_header(&format!("Events · {timeline}"), mode));
        print_events_list(&page.events);
        if page.has_more {
            if args.since.is_some()
                && let Some(last) = page.events.last()
            {
                println!(
                    "{}",
                    muted(
                        &format!("More events available: pass --since {}", last.id),
                        mode
                    )
                );
            } else if let Some(first) = page.events.first() {
                println!(
                    "{}",
                    muted(
                        &format!("Older events available: pass --before {}", first.id),
                        mode
                    )
                );
            }
        }
    }
    Ok(())
}

async fn run_events_get(
    target: &ConnectionTarget,
    args: &EventsGetArgs,
    json_out: bool,
) -> Result<()> {
    let timeline = resolve_timeline_arg(&args.timeline, &target.source_id);
    let resp = target
        .client
        .timeline()
        .event_get(&EventGetRequest {
            timeline: timeline.clone(),
            event_id: args.event_id,
            around: args.around,
        })
        .await?;
    if json_out {
        print_json(&resp)?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            render_header(&format!("Event #{} · {timeline}", args.event_id), mode)
        );
        if !resp.context.is_empty() {
            print_events_list(&resp.context);
        } else if let Some(ev) = resp.event {
            print_events_list(&[ev]);
        } else {
            println!(
                "{}",
                muted(
                    &format!("Event #{} not found on '{timeline}'.", args.event_id),
                    mode
                )
            );
        }
    }
    Ok(())
}

async fn run_events_search(
    target: &ConnectionTarget,
    args: &EventsSearchArgs,
    json_out: bool,
) -> Result<()> {
    let timeline = resolve_timeline_arg(&args.timeline, &target.source_id);
    let page = target
        .client
        .timeline()
        .event_search(&EventSearchRequest {
            timeline: timeline.clone(),
            query: args.query.clone(),
            kinds: args.kinds.clone(),
            since_ms: args.since_ms,
            until_ms: args.until_ms,
            before_id: args.before,
            limit: Some(args.limit),
        })
        .await?;
    if json_out {
        print_json(&json!({
            "timeline": timeline,
            "events": page.events,
            "has_more": page.has_more,
        }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            render_header(&format!("Event Search · {timeline}"), mode)
        );
        print_events_list(&page.events);
        if page.has_more
            && let Some(first) = page.events.first()
        {
            println!(
                "{}",
                muted(
                    &format!("Older matches available: pass --before {}", first.id),
                    mode
                )
            );
        }
    }
    Ok(())
}
