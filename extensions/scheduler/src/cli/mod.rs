// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-scheduler`) automatically dispatched by `om scheduler ...`.

pub mod ui;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, print_json, success_badge, terminal_width};
use proto::event::Priority;
use proto::{BotId, ExtensionConfigPatchRequest, ExtensionId, Map, Value};
use sdk::cli::ExtensionCliTarget;
use sdk::{GatewayError, OMachineClient};
use serde_json::json;

use crate::client::SchedulerControlClient as _;
use crate::contract::{
    CONFIG_KEY_HEARTBEAT_ENABLED, CalendarRequest, ExportFormat, HEARTBEAT_JOB_KEY,
    JobCancelBatchRequest, JobCancelRequest, JobCreateRequest, JobGetRequest, JobListRequest,
    JobPreviewRequest, JobStatusFilter, JobTriggerRequest, JobUpdateRequest, MisfirePolicy,
    OnBotClose, OverlapPolicy, QuietPolicy, Result, RunGetRequest, RunListRequest, RunOutcome,
    SCHEDULER_EXTENSION_ID, SchedulerError, SchedulerExportRequest, SchedulerStatsRequest,
    TargetSpec, TriggerInput, parse_duration_secs,
};
use crate::env::{detect_color_mode, is_json_env_set};

/// Top-level `om-scheduler` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-scheduler",
    version,
    about = "Inspect, schedule, preview, trigger, and govern O-Machine persistent schedules and proactive Heartbeat"
)]
pub struct SchedulerCli {
    /// Server connection & output flags injected by `om scheduler ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Scheduler operation to execute.
    #[command(subcommand)]
    pub command: SchedulerCommand,
}

/// Supported subcommands under `om scheduler`.
#[derive(Debug, Subcommand)]
pub enum SchedulerCommand {
    /// Show live timezone, local clock, quiet-hours status, managed Heartbeat, job counts, and SQLite health.
    Status,
    /// Show windowed aggregate run outcomes (`24h`, `7d`, `30d`) and active job breakdowns.
    Stats(StatsArgs),
    /// Expand upcoming scheduled occurrences over a date range (`--days 7` default, max 90).
    Calendar(CalendarArgs),
    /// List scheduled jobs with status, target, trigger, bot, owner, tag, and search filters.
    List(ListArgs),
    /// Inspect one scheduled job together with upcoming predicted fires and recent execution runs.
    Inspect(TargetJobArgs),
    /// Create or idempotently upsert (via `--key`) a scheduled job.
    Add(AddArgs),
    /// Validate a trigger dry-run and preview upcoming local fire instants with DST & quiet annotations.
    Preview(PreviewArgs),
    /// Partially update a non-managed scheduled job's title, trigger, prompt/data, or policies.
    Update(UpdateArgs),
    /// Pause an active non-managed scheduled job.
    Pause(TargetJobArgs),
    /// Resume a paused non-managed job (clears circuit-breaker failure counter).
    Resume(TargetJobArgs),
    /// Permanently cancel one non-managed scheduled job.
    Cancel(TargetJobArgs),
    /// Atomically cancel all live non-managed jobs matching bot, tag, key prefix, or owner scope.
    CancelBatch(CancelBatchArgs),
    /// Fire a scheduled job immediately (including `system:heartbeat`), or `--dry-run` render its payload.
    Trigger(TriggerArgs),
    /// List immutable execution run audit logs newest-first.
    Runs(RunsArgs),
    /// Inspect one execution run audit record in full.
    Run(RunGetArgs),
    /// Inspect, manually trigger, enable, or disable the config-managed proactive Heartbeat.
    Heartbeat {
        /// Heartbeat operation to execute.
        #[command(subcommand)]
        action: HeartbeatCommand,
    },
    /// Export scheduled jobs as structured JSON or Markdown.
    Export(ExportArgs),
}

/// Subcommands under `om scheduler heartbeat`.
#[derive(Debug, Subcommand)]
pub enum HeartbeatCommand {
    /// Show managed Heartbeat status, schedule, idle-skip cutoff, and last outcome.
    Status,
    /// Immediately trigger (or `--dry-run` preview) the managed proactive Heartbeat.
    Trigger {
        /// Render the exact Heartbeat prompt with live counters without dispatching.
        #[arg(long)]
        dry_run: bool,
        /// Respect active quiet hours instead of bypassing them.
        #[arg(long)]
        respect_quiet: bool,
    },
    /// Enable managed Heartbeat by patching `[config] heartbeat_enabled = true`.
    Enable,
    /// Disable managed Heartbeat by patching `[config] heartbeat_enabled = false`.
    Disable,
}

/// Output format for `om scheduler export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliExportFormat {
    /// Structured JSON snapshot.
    Json,
    /// Human-readable Markdown table.
    Markdown,
}

/// Arguments for `om scheduler stats`.
#[derive(Debug, Args)]
pub struct StatsArgs {
    /// Aggregation window: `24h`, `7d`, or `30d`.
    #[arg(long, default_value = "24h")]
    pub window: String,
}

/// Arguments for `om scheduler calendar`.
#[derive(Debug, Args)]
pub struct CalendarArgs {
    /// Number of days ahead to project (`1..=90`, default `7`).
    #[arg(long, default_value_t = 7)]
    pub days: u32,
    /// Optional explicit window start UTC ms.
    #[arg(long)]
    pub from_ms: Option<i64>,
    /// Optional explicit window end UTC ms.
    #[arg(long)]
    pub to_ms: Option<i64>,
    /// Optional IANA timezone override for output formatting.
    #[arg(long)]
    pub tz: Option<String>,
    /// Optional target kind filter (`foreground`, `bot`, `ephemeral_bot`, `signal`).
    #[arg(long)]
    pub target: Option<String>,
    /// Optional tag filter.
    #[arg(long)]
    pub tag: Option<String>,
    /// Exclude config-managed jobs such as `system:heartbeat`.
    #[arg(long)]
    pub exclude_managed: bool,
    /// Maximum occurrences to return (`1..=500`, default `200`).
    #[arg(long, default_value_t = 200)]
    pub limit: usize,
}

/// Arguments for `om scheduler list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Status filter (`active`, `paused`, `active_or_paused`, `completed`, `cancelled`, `all`).
    #[arg(long, default_value = "active_or_paused")]
    pub status: String,
    /// Optional target kind filter (`foreground`, `bot`, `ephemeral_bot`, `signal`).
    #[arg(long)]
    pub target: Option<String>,
    /// Optional trigger kind filter (`at`, `cron`, `every`, `idle`, `signal`).
    #[arg(long)]
    pub trigger: Option<String>,
    /// Optional target `BotId` filter.
    #[arg(long)]
    pub bot: Option<String>,
    /// Optional `owner_scope` filter (`user`, `bot:<id>`, `ext:<id>`, `system`).
    #[arg(long)]
    pub owner_scope: Option<String>,
    /// Optional tag filter.
    #[arg(long)]
    pub tag: Option<String>,
    /// Case-insensitive substring search across title and key.
    #[arg(long)]
    pub search: Option<String>,
    /// Exclude config-managed jobs such as `system:heartbeat`.
    #[arg(long)]
    pub exclude_managed: bool,
    /// Pagination cursor returned by a previous call.
    #[arg(long)]
    pub cursor: Option<String>,
    /// Page size (`1..=100`, default `20`).
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

/// Shared job selector targeting either a `job_id` or a `key`.
#[derive(Debug, Args)]
pub struct TargetJobArgs {
    /// Job ID (`job_...`) or key (pass `--key` explicitly if a key starts with `job_`).
    pub id_or_key: Option<String>,
    /// Explicit job key override.
    #[arg(long)]
    pub key: Option<String>,
    /// Optional `owner_scope` override when resolving by key (defaults to `"user"`).
    #[arg(long)]
    pub owner_scope: Option<String>,
}

/// Shared trigger specification flags for `add`, `preview`, and `update`.
#[derive(Debug, Default, Args)]
pub struct TriggerFlags {
    /// One-shot RFC 3339 timestamp (e.g. `2026-12-16T09:00:00+08:00`).
    #[arg(long)]
    pub at: Option<String>,
    /// One-shot relative delay (e.g. `30s`, `15m`, `2h`, `1d`, or integer seconds).
    #[arg(long)]
    pub after: Option<String>,
    /// Standard 5-field cron expression (e.g. `0 9 * * 1-5`) or `@hourly`/`@daily`/`@weekly`/`@monthly`.
    #[arg(long)]
    pub cron: Option<String>,
    /// Optional IANA timezone for `--cron` (defaults to server's effective timezone).
    #[arg(long)]
    pub tz: Option<String>,
    /// Fixed recurring interval (e.g. `5m`, `1h`, or integer seconds).
    #[arg(long)]
    pub every: Option<String>,
    /// Optional random jitter upper bound for `--every` (e.g. `30s`).
    #[arg(long)]
    pub jitter: Option<String>,
    /// Idle duration after real external Foreground activity (e.g. `30m`).
    #[arg(long)]
    pub idle: Option<String>,
    /// Minimum cooldown duration for `--idle` or recurring `--signal` watches (e.g. `1h`).
    #[arg(long)]
    pub cooldown: Option<String>,
    /// Custom signal pattern (`<ns>.*` or `<ns>.<event>`; forbids `scheduler.*`).
    #[arg(long)]
    pub signal: Option<String>,
    /// Optional JSON object payload match filter for `--signal`.
    #[arg(long)]
    pub payload_match: Option<String>,
    /// Keep listening across multiple signal matches (instead of one-shot completion).
    #[arg(long)]
    pub recurring_signal: bool,
    /// Optional fallback timeout for one-shot `--signal` watches (e.g. `1h`).
    #[arg(long)]
    pub timeout: Option<String>,
}

/// Arguments for `om scheduler add`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// Concise 1-line human-readable job title (`1..=120` chars).
    #[arg(long)]
    pub title: String,
    /// Optional caller-scoped idempotent upsert key (`1..=128` chars `[a-zA-Z0-9:._-]`).
    #[arg(long)]
    pub key: Option<String>,
    /// Trigger flags (`--at`, `--after`, `--cron`, `--every`, `--idle`, or `--signal`).
    #[command(flatten)]
    pub trigger: TriggerFlags,
    /// Target kind (`foreground` default, `bot`, `ephemeral_bot`, `signal`).
    #[arg(long, default_value = "foreground")]
    pub target: String,
    /// Full self-contained instructions delivered on trigger (for agent targets; defaults to `--title`).
    #[arg(long)]
    pub prompt: Option<String>,
    /// Target persistent `BotId` (required when `--target bot`).
    #[arg(long)]
    pub bot: Option<String>,
    /// Cleanup behavior when target Bot closes (`cancel` default | `pause`).
    #[arg(long, default_value = "cancel")]
    pub on_bot_close: String,
    /// Ephemeral Bot handle prefix (required when `--target ephemeral_bot`).
    #[arg(long)]
    pub bot_name: Option<String>,
    /// Ephemeral Bot responsibility summary (required when `--target ephemeral_bot`).
    #[arg(long)]
    pub bot_role: Option<String>,
    /// Optional Ephemeral Bot system instructions.
    #[arg(long)]
    pub bot_instructions: Option<String>,
    /// Optional Ephemeral Bot mounted capability groups (repeatable).
    #[arg(long = "group")]
    pub groups: Vec<String>,
    /// Optional Ephemeral Bot mounted skill names (repeatable).
    #[arg(long = "skill")]
    pub skills: Vec<String>,
    /// Single-segment tick suffix emitting `scheduler.tick.<slug>` (required when `--target signal`).
    #[arg(long)]
    pub slug: Option<String>,
    /// JSON payload embedded in `scheduler.tick.<slug>` (for `--target signal`, default `{}`).
    #[arg(long)]
    pub data: Option<String>,
    /// Scheduling priority (`low`, `normal`, `high`, `urgent`).
    #[arg(long)]
    pub priority: Option<String>,
    /// Quiet-hours policy for Foreground jobs (`defer`, `run_silent`, `bypass`).
    #[arg(long)]
    pub quiet_policy: Option<String>,
    /// Overlap policy (`skip`, `coalesce`, `queue`).
    #[arg(long)]
    pub overlap_policy: Option<String>,
    /// Misfire policy (`skip_stale`, `run_once`, `skip_all`).
    #[arg(long)]
    pub misfire_policy: Option<String>,
    /// Tag attached to this job (repeatable, max 8).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Optional JSON object metadata (`<= 4 KiB`).
    #[arg(long)]
    pub metadata: Option<String>,
    /// Optional maximum successful dispatch count.
    #[arg(long)]
    pub max_runs: Option<u32>,
    /// Optional RFC 3339 absolute expiry timestamp.
    #[arg(long)]
    pub expires_at: Option<String>,
}

/// Arguments for `om scheduler preview`.
#[derive(Debug, Args)]
pub struct PreviewArgs {
    /// Candidate trigger flags.
    #[command(flatten)]
    pub trigger: TriggerFlags,
    /// Target kind (`foreground` default, `bot`, `ephemeral_bot`, `signal`).
    #[arg(long, default_value = "foreground")]
    pub target: String,
    /// Quiet-hours policy (`defer`, `run_silent`, `bypass`; Foreground only).
    #[arg(long)]
    pub quiet_policy: Option<String>,
    /// Number of future occurrences to preview (`1..=20`, default `5`).
    #[arg(long, default_value_t = 5)]
    pub count: usize,
}

/// Arguments for `om scheduler update`.
#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Target job ID or key.
    #[command(flatten)]
    pub target_job: TargetJobArgs,
    /// Updated 1-line title.
    #[arg(long)]
    pub title: Option<String>,
    /// Optional updated trigger flags.
    #[command(flatten)]
    pub trigger: TriggerFlags,
    /// Updated prompt text (for agent targets).
    #[arg(long)]
    pub prompt: Option<String>,
    /// Updated JSON data (for signal targets).
    #[arg(long)]
    pub data: Option<String>,
    /// Updated priority (`low`, `normal`, `high`, `urgent`).
    #[arg(long)]
    pub priority: Option<String>,
    /// Updated quiet policy (`defer`, `run_silent`, `bypass`; Foreground only).
    #[arg(long)]
    pub quiet_policy: Option<String>,
    /// Updated overlap policy (`skip`, `coalesce`, `queue`).
    #[arg(long)]
    pub overlap_policy: Option<String>,
    /// Updated misfire policy (`skip_stale`, `run_once`, `skip_all`).
    #[arg(long)]
    pub misfire_policy: Option<String>,
    /// Replacement tags (repeatable).
    #[arg(long = "tag")]
    pub tags: Option<Vec<String>>,
    /// Replacement JSON metadata object.
    #[arg(long)]
    pub metadata: Option<String>,
    /// Updated `max_runs`.
    #[arg(long)]
    pub max_runs: Option<u32>,
    /// Updated RFC 3339 `expires_at`.
    #[arg(long)]
    pub expires_at: Option<String>,
}

/// Arguments for `om scheduler cancel-batch`.
#[derive(Debug, Args)]
pub struct CancelBatchArgs {
    /// Cancel live jobs targeting this `BotId`.
    #[arg(long)]
    pub bot: Option<String>,
    /// Cancel live jobs carrying this exact tag.
    #[arg(long)]
    pub tag: Option<String>,
    /// Cancel live jobs whose key starts with this prefix.
    #[arg(long)]
    pub key_prefix: Option<String>,
    /// Cancel live jobs belonging to this `owner_scope`.
    #[arg(long)]
    pub owner_scope: Option<String>,
}

/// Arguments for `om scheduler trigger`.
#[derive(Debug, Args)]
pub struct TriggerArgs {
    /// Target job ID or key (e.g. `job_...` or `system:heartbeat`).
    #[command(flatten)]
    pub target_job: TargetJobArgs,
    /// Render the exact dispatch payload without executing or mutating state.
    #[arg(long)]
    pub dry_run: bool,
    /// Respect active quiet hours instead of bypassing them.
    #[arg(long)]
    pub respect_quiet: bool,
}

/// Arguments for `om scheduler runs`.
#[derive(Debug, Args)]
pub struct RunsArgs {
    /// Optional filter to one `job_id`.
    #[arg(long)]
    pub job: Option<String>,
    /// Optional outcome filter (`dispatched`, `skipped_overlap`, `deferred_quiet`, `skipped_misfire`, `skipped_idle_inactive`, `failed`).
    #[arg(long)]
    pub outcome: Option<String>,
    /// Pagination cursor returned by a previous call.
    #[arg(long)]
    pub cursor: Option<String>,
    /// Page size (`1..=100`, default `20`).
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

/// Arguments for `om scheduler run`.
#[derive(Debug, Args)]
pub struct RunGetArgs {
    /// Target run ID (`run_...`).
    pub run_id: String,
}

/// Arguments for `om scheduler export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Output format (`json` or `markdown`).
    #[arg(long, value_enum, default_value_t = CliExportFormat::Json)]
    pub format: CliExportFormat,
    /// Exclude config-managed jobs such as `system:heartbeat`.
    #[arg(long)]
    pub exclude_managed: bool,
    /// Include terminal (`completed` and `cancelled`) jobs.
    #[arg(long)]
    pub include_terminal: bool,
    /// Optional output file path (writes to stdout when omitted).
    #[arg(short = 'o', long)]
    pub output: Option<PathBuf>,
}

/// Executes a parsed [`SchedulerCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: SchedulerCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_color_mode();
    let client = cli
        .target
        .build_client()
        .map_err(SchedulerError::Transport)?;

    match cli.command {
        SchedulerCommand::Status => run_status(&client, json_mode, color).await,
        SchedulerCommand::Stats(args) => run_stats(&client, &args, json_mode, color).await,
        SchedulerCommand::Calendar(args) => run_calendar(&client, &args, json_mode, color).await,
        SchedulerCommand::List(args) => run_list(&client, &args, json_mode, color).await,
        SchedulerCommand::Inspect(args) => run_inspect(&client, &args, json_mode, color).await,
        SchedulerCommand::Add(args) => run_add(&client, &args, json_mode, color).await,
        SchedulerCommand::Preview(args) => run_preview(&client, &args, json_mode, color).await,
        SchedulerCommand::Update(args) => run_update(&client, &args, json_mode, color).await,
        SchedulerCommand::Pause(args) => {
            run_pause_resume(&client, &args, true, json_mode, color).await
        }
        SchedulerCommand::Resume(args) => {
            run_pause_resume(&client, &args, false, json_mode, color).await
        }
        SchedulerCommand::Cancel(args) => run_cancel(&client, &args, json_mode, color).await,
        SchedulerCommand::CancelBatch(args) => {
            run_cancel_batch(&client, &args, json_mode, color).await
        }
        SchedulerCommand::Trigger(args) => run_trigger(&client, &args, json_mode, color).await,
        SchedulerCommand::Runs(args) => run_runs(&client, &args, json_mode, color).await,
        SchedulerCommand::Run(args) => run_run_get(&client, &args, json_mode, color).await,
        SchedulerCommand::Heartbeat { action } => {
            run_heartbeat(&client, action, json_mode, color).await
        }
        SchedulerCommand::Export(args) => run_export(&client, &args, json_mode).await,
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client.scheduler_status().await.map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&report);
    }
    println!("{}", ui::render_status(&report, color, terminal_width()));
    Ok(())
}

async fn run_stats(
    client: &OMachineClient,
    args: &StatsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = client
        .scheduler_stats(&SchedulerStatsRequest {
            window: Some(args.window.clone()),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&report);
    }
    println!("{}", ui::render_stats(&report, color, terminal_width()));
    Ok(())
}

async fn run_calendar(
    client: &OMachineClient,
    args: &CalendarArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let now = unix_now_ms();
    let from_ms = args.from_ms.unwrap_or(now);
    let to_ms = args
        .to_ms
        .unwrap_or_else(|| from_ms.saturating_add(i64::from(args.days) * 86_400_000));
    let resp = client
        .scheduler_calendar(&CalendarRequest {
            from_ms: Some(from_ms),
            to_ms: Some(to_ms),
            tz: args.tz.clone(),
            target_kind: args.target.clone(),
            tag: args.tag.clone(),
            include_managed: !args.exclude_managed,
            limit: Some(args.limit),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_calendar(&resp, color, terminal_width()));
    Ok(())
}

async fn run_list(
    client: &OMachineClient,
    args: &ListArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let status = JobStatusFilter::parse(&args.status)?;
    let bot_id = args
        .bot
        .as_deref()
        .map(|s| parse_bot_id(s.to_owned()))
        .transpose()?;
    let resp = client
        .scheduler_job_list(&JobListRequest {
            status,
            target_kind: args.target.clone(),
            trigger_kind: args.trigger.clone(),
            bot_id,
            owner_scope: args.owner_scope.clone(),
            tag: args.tag.clone(),
            search: args.search.clone(),
            include_managed: !args.exclude_managed,
            cursor: args.cursor.clone(),
            limit: Some(args.limit),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_job_list(&resp, color, terminal_width()));
    Ok(())
}

async fn run_inspect(
    client: &OMachineClient,
    args: &TargetJobArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let (job_id, key) = resolve_id_or_key(args)?;
    let resp = client
        .scheduler_job_get(&JobGetRequest {
            job_id,
            key,
            owner_scope: args.owner_scope.clone(),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_job_inspect(&resp, color, terminal_width()));
    Ok(())
}

async fn run_add(
    client: &OMachineClient,
    args: &AddArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let trigger = parse_trigger_flags(&args.trigger)?.ok_or_else(|| {
        SchedulerError::InvalidArgument(
            "add requires one trigger flag: --at, --after, --cron, --every, --idle, or --signal"
                .to_owned(),
        )
    })?;
    let target = build_target_spec(args)?;
    let priority = args.priority.as_deref().map(parse_priority).transpose()?;
    let quiet_policy = args
        .quiet_policy
        .as_deref()
        .map(QuietPolicy::parse)
        .transpose()?;
    let overlap_policy = args
        .overlap_policy
        .as_deref()
        .map(OverlapPolicy::parse)
        .transpose()?;
    let misfire_policy = args
        .misfire_policy
        .as_deref()
        .map(MisfirePolicy::parse)
        .transpose()?;
    let metadata = match args.metadata.as_deref() {
        Some(raw) => parse_json_map("metadata", raw)?,
        None => Map::new(),
    };

    let resp = client
        .scheduler_job_create(&JobCreateRequest {
            title: args.title.clone(),
            trigger,
            target,
            key: args.key.clone(),
            priority,
            quiet_policy,
            overlap_policy,
            misfire_policy,
            tags: args.tags.clone(),
            metadata,
            max_runs: args.max_runs,
            expires_at: args.expires_at.clone(),
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_job_create(&resp, color));
    Ok(())
}

async fn run_preview(
    client: &OMachineClient,
    args: &PreviewArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let trigger = parse_trigger_flags(&args.trigger)?.ok_or_else(|| {
        SchedulerError::InvalidArgument(
            "preview requires one trigger flag: --at, --after, --cron, --every, --idle, or --signal"
                .to_owned(),
        )
    })?;
    let quiet_policy = args
        .quiet_policy
        .as_deref()
        .map(QuietPolicy::parse)
        .transpose()?;
    let resp = client
        .scheduler_job_preview(&JobPreviewRequest {
            trigger,
            target_kind: Some(args.target.clone()),
            quiet_policy,
            count: Some(args.count),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_preview(&resp, color, terminal_width()));
    Ok(())
}

async fn run_update(
    client: &OMachineClient,
    args: &UpdateArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let (job_id, key) = resolve_id_or_key(&args.target_job)?;
    let trigger = parse_trigger_flags(&args.trigger)?;
    let data = args
        .data
        .as_deref()
        .map(|raw| {
            serde_json::from_str::<Value>(raw).map_err(|err| {
                SchedulerError::InvalidArgument(format!("invalid --data JSON: {err}"))
            })
        })
        .transpose()?;
    let priority = args.priority.as_deref().map(parse_priority).transpose()?;
    let quiet_policy = args
        .quiet_policy
        .as_deref()
        .map(QuietPolicy::parse)
        .transpose()?;
    let overlap_policy = args
        .overlap_policy
        .as_deref()
        .map(OverlapPolicy::parse)
        .transpose()?;
    let misfire_policy = args
        .misfire_policy
        .as_deref()
        .map(MisfirePolicy::parse)
        .transpose()?;
    let metadata = args
        .metadata
        .as_deref()
        .map(|raw| parse_json_map("metadata", raw))
        .transpose()?;

    let resp = client
        .scheduler_job_update(&JobUpdateRequest {
            job_id,
            key,
            owner_scope: args.target_job.owner_scope.clone(),
            title: args.title.clone(),
            trigger,
            prompt: args.prompt.clone(),
            data,
            priority,
            quiet_policy,
            overlap_policy,
            misfire_policy,
            tags: args.tags.clone(),
            metadata,
            paused: None,
            max_runs: args.max_runs.map(Some),
            expires_at: args.expires_at.clone().map(Some),
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_job_update("updated", &resp, color));
    Ok(())
}

async fn run_pause_resume(
    client: &OMachineClient,
    args: &TargetJobArgs,
    pause: bool,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let (job_id, key) = resolve_id_or_key(args)?;
    let resp = client
        .scheduler_job_update(&JobUpdateRequest {
            job_id,
            key,
            owner_scope: args.owner_scope.clone(),
            paused: Some(pause),
            ..JobUpdateRequest::default()
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    let label = if pause { "paused" } else { "resumed" };
    println!("{}", ui::render_job_update(label, &resp, color));
    Ok(())
}

async fn run_cancel(
    client: &OMachineClient,
    args: &TargetJobArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let (job_id, key) = resolve_id_or_key(args)?;
    let resp = client
        .scheduler_job_cancel(&JobCancelRequest {
            job_id,
            key,
            owner_scope: args.owner_scope.clone(),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_job_cancel(&resp, color));
    Ok(())
}

async fn run_cancel_batch(
    client: &OMachineClient,
    args: &CancelBatchArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = args
        .bot
        .as_deref()
        .map(|s| parse_bot_id(s.to_owned()))
        .transpose()?;
    let resp = client
        .scheduler_job_cancel_batch(&JobCancelBatchRequest {
            bot_id,
            tag: args.tag.clone(),
            key_prefix: args.key_prefix.clone(),
            owner_scope: args.owner_scope.clone(),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_job_cancel_batch(&resp, color));
    Ok(())
}

async fn run_trigger(
    client: &OMachineClient,
    args: &TriggerArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let (job_id, key) = resolve_id_or_key(&args.target_job)?;
    let resp = client
        .scheduler_job_trigger(&JobTriggerRequest {
            job_id,
            key,
            owner_scope: args.target_job.owner_scope.clone(),
            bypass_quiet: !args.respect_quiet,
            dry_run: args.dry_run,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_trigger(&resp, color));
    Ok(())
}

async fn run_runs(
    client: &OMachineClient,
    args: &RunsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let outcome = args.outcome.as_deref().map(RunOutcome::parse).transpose()?;
    let resp = client
        .scheduler_run_list(&RunListRequest {
            job_id: args.job.clone(),
            outcome,
            since_ms: None,
            until_ms: None,
            cursor: args.cursor.clone(),
            limit: Some(args.limit),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_run_list(&resp, color, terminal_width()));
    Ok(())
}

async fn run_run_get(
    client: &OMachineClient,
    args: &RunGetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = client
        .scheduler_run_get(&RunGetRequest {
            run_id: args.run_id.clone(),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_run_detail(&resp, color, terminal_width()));
    Ok(())
}

async fn run_heartbeat(
    client: &OMachineClient,
    action: HeartbeatCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        HeartbeatCommand::Status => {
            let status = client.scheduler_status().await.map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&status.heartbeat);
            }
            println!(
                "{}",
                ui::render_heartbeat_status(
                    &status.heartbeat,
                    &status.timezone,
                    color,
                    terminal_width()
                )
            );
            Ok(())
        }
        HeartbeatCommand::Trigger {
            dry_run,
            respect_quiet,
        } => {
            let resp = client
                .scheduler_job_trigger(&JobTriggerRequest {
                    job_id: None,
                    key: Some(HEARTBEAT_JOB_KEY.to_owned()),
                    owner_scope: Some("system".to_owned()),
                    bypass_quiet: !respect_quiet,
                    dry_run,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!("{}", ui::render_trigger(&resp, color));
            Ok(())
        }
        HeartbeatCommand::Enable | HeartbeatCommand::Disable => {
            let enabled = matches!(action, HeartbeatCommand::Enable);
            let ext_id = ExtensionId::new(SCHEDULER_EXTENSION_ID)
                .map_err(|err| SchedulerError::InvalidArgument(err.to_string()))?;
            let mut set = BTreeMap::new();
            set.insert(CONFIG_KEY_HEARTBEAT_ENABLED.to_owned(), json!(enabled));
            let patch_res = client
                .extensions()
                .config_patch(&ExtensionConfigPatchRequest {
                    id: ext_id,
                    set,
                    unset: BTreeSet::new(),
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&patch_res);
            }
            let verb = if enabled { "enabled" } else { "disabled" };
            println!(
                "{} managed Heartbeat (config rev {})",
                success_badge(verb, color),
                patch_res.config.revision
            );
            Ok(())
        }
    }
}

async fn run_export(client: &OMachineClient, args: &ExportArgs, json_mode: bool) -> Result<()> {
    let format = match args.format {
        CliExportFormat::Json => ExportFormat::Json,
        CliExportFormat::Markdown => ExportFormat::Markdown,
    };
    let resp = client
        .scheduler_export(&SchedulerExportRequest {
            format,
            include_managed: !args.exclude_managed,
            include_terminal: args.include_terminal,
        })
        .await
        .map_err(map_gateway_err)?;

    let text = if json_mode || format == ExportFormat::Json {
        serde_json::to_string_pretty(&resp)
            .map_err(|err| SchedulerError::Storage(format!("serialize export JSON: {err}")))?
    } else {
        resp.markdown.unwrap_or_default()
    };

    if let Some(ref path) = args.output {
        tokio::fs::write(path, text).await?;
    } else {
        println!("{text}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Parsing Helpers (Zero `jiff` Dependency on Client Build)
// ---------------------------------------------------------------------------

fn resolve_id_or_key(args: &TargetJobArgs) -> Result<(Option<String>, Option<String>)> {
    if let Some(ref explicit_key) = args.key {
        return Ok((None, Some(explicit_key.clone())));
    }
    let Some(ref raw) = args.id_or_key else {
        return Err(SchedulerError::InvalidArgument(
            "specify a job_id or key (or pass --key <key>)".to_owned(),
        ));
    };
    let trimmed = raw.trim();
    if trimmed.starts_with("job_") {
        Ok((Some(trimmed.to_owned()), None))
    } else {
        Ok((None, Some(trimmed.to_owned())))
    }
}

fn validate_trigger_flag_combinations(flags: &TriggerFlags) -> Result<()> {
    if flags.tz.is_some() && flags.cron.is_none() {
        return Err(SchedulerError::InvalidArgument(
            "--tz is only valid together with --cron".to_owned(),
        ));
    }
    if flags.timeout.is_some() && flags.after.is_some() {
        return Err(SchedulerError::InvalidArgument(
            "specify at most one of --timeout or --after, not both".to_owned(),
        ));
    }
    if flags.timeout.is_some() && flags.signal.is_none() {
        return Err(SchedulerError::InvalidArgument(
            "--timeout is only valid together with --signal".to_owned(),
        ));
    }
    if flags.signal.is_some()
        && flags.at.is_some()
        && (flags.timeout.is_some() || flags.after.is_some())
    {
        return Err(SchedulerError::InvalidArgument(
            "specify at most one fallback timeout: --at, --timeout, or --after".to_owned(),
        ));
    }
    Ok(())
}

/// Parses and validates CLI [`TriggerFlags`] into a normalized [`TriggerInput`].
pub fn parse_trigger_flags(flags: &TriggerFlags) -> Result<Option<TriggerInput>> {
    validate_trigger_flag_combinations(flags)?;

    let has_at = flags.at.is_some() || flags.after.is_some();
    let has_cron = flags.cron.is_some();
    let has_every = flags.every.is_some();
    let has_idle = flags.idle.is_some();
    let has_signal = flags.signal.is_some();

    let kinds = usize::from(has_at && !has_signal)
        + usize::from(has_cron)
        + usize::from(has_every)
        + usize::from(has_idle)
        + usize::from(has_signal);

    if kinds == 0 {
        return Ok(None);
    }
    if kinds > 1 {
        return Err(SchedulerError::InvalidArgument(
            "specify only one trigger kind (--at/--after, --cron, --every, --idle, or --signal)"
                .to_owned(),
        ));
    }

    if let Some(ref pattern) = flags.signal {
        let payload_match = flags
            .payload_match
            .as_deref()
            .map(|raw| parse_json_map("payload-match", raw))
            .transpose()?;
        let one_shot = !flags.recurring_signal;
        let timeout_secs = match (&flags.timeout, &flags.after) {
            (Some(raw), None) | (None, Some(raw)) => Some(parse_duration_secs(raw)?),
            (None, None) => None,
            (Some(_), Some(_)) => {
                return Err(SchedulerError::InvalidArgument(
                    "specify at most one of --timeout or --after, not both".to_owned(),
                ));
            }
        };
        let cooldown_secs = flags
            .cooldown
            .as_deref()
            .map(parse_duration_secs)
            .transpose()?;
        return Ok(Some(TriggerInput::Signal {
            pattern: pattern.clone(),
            payload_match,
            one_shot,
            timeout_secs,
            timeout_at: flags.at.clone(),
            cooldown_secs,
        }));
    }

    if has_at {
        if flags.at.is_some() && flags.after.is_some() {
            return Err(SchedulerError::InvalidArgument(
                "specify either --at or --after, not both".to_owned(),
            ));
        }
        let after_secs = flags
            .after
            .as_deref()
            .map(parse_duration_secs)
            .transpose()?;
        return Ok(Some(TriggerInput::At {
            at: flags.at.clone(),
            after_secs,
        }));
    }

    if let Some(ref expr) = flags.cron {
        return Ok(Some(TriggerInput::Cron {
            expr: expr.clone(),
            tz: flags.tz.clone(),
        }));
    }

    if let Some(ref raw_every) = flags.every {
        let interval_secs = parse_duration_secs(raw_every)?;
        let jitter_secs = flags
            .jitter
            .as_deref()
            .map(parse_duration_secs)
            .transpose()?;
        return Ok(Some(TriggerInput::Every {
            interval_secs,
            jitter_secs,
        }));
    }

    if let Some(ref raw_idle) = flags.idle {
        let idle_secs = parse_duration_secs(raw_idle)?;
        let cooldown_secs = flags
            .cooldown
            .as_deref()
            .map(parse_duration_secs)
            .transpose()?;
        return Ok(Some(TriggerInput::Idle {
            idle_secs,
            cooldown_secs,
        }));
    }

    Ok(None)
}

fn build_target_spec(args: &AddArgs) -> Result<TargetSpec> {
    match args.target.trim().to_ascii_lowercase().as_str() {
        "foreground" => Ok(TargetSpec::Foreground {
            prompt: args.prompt.clone().unwrap_or_else(|| args.title.clone()),
        }),
        "bot" => {
            let raw_bot = args.bot.as_deref().ok_or_else(|| {
                SchedulerError::InvalidArgument("--target bot requires --bot <bot_id>".to_owned())
            })?;
            let on_bot_close = match args.on_bot_close.trim().to_ascii_lowercase().as_str() {
                "cancel" => OnBotClose::Cancel,
                "pause" => OnBotClose::Pause,
                other => {
                    return Err(SchedulerError::InvalidArgument(format!(
                        "invalid --on-bot-close '{other}' (expected cancel or pause)"
                    )));
                }
            };
            Ok(TargetSpec::Bot {
                bot_id: parse_bot_id(raw_bot.to_owned())?,
                prompt: args.prompt.clone().unwrap_or_else(|| args.title.clone()),
                on_bot_close,
            })
        }
        "ephemeral_bot" => {
            let name = args.bot_name.clone().ok_or_else(|| {
                SchedulerError::InvalidArgument(
                    "--target ephemeral_bot requires --bot-name <name>".to_owned(),
                )
            })?;
            let role = args.bot_role.clone().ok_or_else(|| {
                SchedulerError::InvalidArgument(
                    "--target ephemeral_bot requires --bot-role <role>".to_owned(),
                )
            })?;
            Ok(TargetSpec::EphemeralBot {
                name,
                role,
                instructions: args.bot_instructions.clone(),
                prompt: args.prompt.clone().unwrap_or_else(|| args.title.clone()),
                groups: (!args.groups.is_empty()).then(|| args.groups.clone()),
                skills: (!args.skills.is_empty()).then(|| args.skills.clone()),
            })
        }
        "signal" => {
            let slug = args.slug.clone().ok_or_else(|| {
                SchedulerError::InvalidArgument(
                    "--target signal requires --slug <single_segment>".to_owned(),
                )
            })?;
            let data = match args.data.as_deref() {
                Some(raw) => serde_json::from_str::<Value>(raw).map_err(|err| {
                    SchedulerError::InvalidArgument(format!("invalid --data JSON: {err}"))
                })?,
                None => json!({}),
            };
            Ok(TargetSpec::Signal { slug, data })
        }
        other => Err(SchedulerError::InvalidArgument(format!(
            "invalid --target '{other}' (expected foreground, bot, ephemeral_bot, or signal)"
        ))),
    }
}

fn parse_priority(raw: &str) -> Result<Priority> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Ok(Priority::Low),
        "normal" => Ok(Priority::Normal),
        "high" => Ok(Priority::High),
        "urgent" => Ok(Priority::Urgent),
        other => Err(SchedulerError::InvalidArgument(format!(
            "invalid priority '{other}' (expected low, normal, high, or urgent)"
        ))),
    }
}

fn parse_json_map(field: &str, raw: &str) -> Result<Map<String, Value>> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|err| SchedulerError::InvalidArgument(format!("invalid --{field} JSON: {err}")))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| SchedulerError::InvalidArgument(format!("--{field} must be a JSON object")))
}

fn unix_now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

fn emit_json<T: serde::Serialize>(val: &T) -> Result<()> {
    print_json(val).map_err(|err| SchedulerError::Transport(err.to_string()))
}

fn parse_bot_id(raw: String) -> Result<BotId> {
    BotId::new(raw).map_err(|err| SchedulerError::InvalidArgument(err.to_string()))
}

fn map_gateway_err(err: GatewayError) -> SchedulerError {
    match err {
        GatewayError::Unauthorized(msg) | GatewayError::Forbidden(msg) => {
            SchedulerError::Unauthorized(msg)
        }
        GatewayError::InvalidArgument(msg) => SchedulerError::InvalidArgument(msg),
        GatewayError::NotFound(msg) => SchedulerError::NotFound(msg),
        GatewayError::Control { code, message, .. } => match code.as_str() {
            "not_found" => SchedulerError::NotFound(message),
            "invalid_argument" => SchedulerError::InvalidArgument(message),
            "unauthorized" | "forbidden" => SchedulerError::Unauthorized(message),
            "quota_exceeded" => SchedulerError::QuotaExceeded(message),
            "storage_failed" => SchedulerError::Storage(message),
            _ => SchedulerError::Transport(format!("{code}: {message}")),
        },
        other => SchedulerError::Transport(other.to_string()),
    }
}
