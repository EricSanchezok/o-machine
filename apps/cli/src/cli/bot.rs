// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Specialist Bot lifecycle and messaging subcommands:
//! `om bot { list | inspect | spawn | patch | talk | watch | stop | close }`.

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};
use host::theme::{muted, render_header, success_badge, warning_badge};
use proto::event::{Part, Priority, StreamFrame};
use proto::identity::FieldPatch;
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::store::{BotQuery, BotStatus};
use proto::wire::SignalServerFrame;
use proto::{BotId, ReasoningEffort, SourceId};
use sdk::{
    BotPatch, BotPolicy, BotPolicyLayer, BotPolicyPatch, BotSpawnRequest, BotTalkRequest,
    MOUNT_POLICY_LAYER, OMachineClient, PolicyRule,
};
use serde_json::json;

use crate::cli::ReasoningEffortArg;
use crate::cli::attach::upload_attachment;
use crate::cli::ui::{print_bot_inspect, print_json, render_bots_table_string};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om bot`.
#[derive(Debug, Subcommand)]
pub enum BotCommand {
    /// List specialist bots (optionally filtered by status or keyword).
    List(BotListArgs),
    /// Inspect full details and optional latest timeline events for one specialist bot.
    Inspect(BotInspectArgs),
    /// Create a persistent specialist bot (optionally with an initial task message).
    Spawn(BotSpawnArgs),
    /// Partially update a specialist bot's profile or isolation policy.
    Patch(BotPatchArgs),
    /// Send a direct multimodal message (`0ms` non-blocking) to a specialist bot.
    Talk(BotTalkArgs),
    /// Watch live reasoning, output, tool calls, and status changes for a specialist bot (`WS /v1/signal`).
    Watch(BotWatchArgs),
    /// Stop an actively running specialist bot (remains addressable for future work).
    Stop(BotIdArgs),
    /// Permanently close and archive a specialist bot.
    Close(BotIdArgs),
}

/// CLI filter enum mapping 1:1 to [`BotStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BotStatusFilter {
    /// Sleeping at zero RAM cost.
    Idle,
    /// Actively executing or queued.
    Running,
    /// Last run failed.
    Failed,
    /// Last run stopped/cancelled.
    Cancelled,
    /// Permanently closed/archived.
    Closed,
}

impl From<BotStatusFilter> for BotStatus {
    fn from(filter: BotStatusFilter) -> Self {
        match filter {
            BotStatusFilter::Idle => Self::Idle,
            BotStatusFilter::Running => Self::Running,
            BotStatusFilter::Failed => Self::Failed,
            BotStatusFilter::Cancelled => Self::Cancelled,
            BotStatusFilter::Closed => Self::Closed,
        }
    }
}

/// CLI scheduling priority enum mapping 1:1 to [`Priority`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum BotPriorityArg {
    /// Background / low-urgency task.
    Low,
    /// Default priority for bot tasks.
    #[default]
    Normal,
    /// High priority queued ahead of normal tasks.
    High,
    /// Preemptive priority interrupting the bot's active step (`PreemptStep`).
    Urgent,
}

impl From<BotPriorityArg> for Priority {
    fn from(value: BotPriorityArg) -> Self {
        match value {
            BotPriorityArg::Low => Self::Low,
            BotPriorityArg::Normal => Self::Normal,
            BotPriorityArg::High => Self::High,
            BotPriorityArg::Urgent => Self::Urgent,
        }
    }
}

/// CLI arguments for `om bot list`.
#[derive(Debug, Args)]
pub struct BotListArgs {
    /// Filter bots by lifecycle status (`idle`, `running`, `failed`, `cancelled`, `closed`).
    #[arg(long, value_enum)]
    pub status: Option<BotStatusFilter>,
    /// Filter bots by owning extension `SourceId` (e.g. `ext:peer`).
    #[arg(long)]
    pub owner: Option<String>,
    /// Filter bots by Foreground roster visibility (`true` or `false`).
    #[arg(long)]
    pub in_roster: Option<bool>,
    /// Case-insensitive keyword matching name, role, or status note.
    #[arg(long)]
    pub keyword: Option<String>,
    /// Filter bots matching exact coordinate label `KEY=VAL` (repeatable, AND semantics).
    #[arg(long = "label")]
    pub labels: Vec<String>,
    /// Maximum number of bots to return (`1..=200`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
}

/// CLI arguments for `om bot inspect`.
#[derive(Debug, Args)]
pub struct BotInspectArgs {
    /// Persistent specialist `BotId`.
    pub bot_id: String,
    /// Also fetch up to `N` latest events from `Timeline::Bot(<bot_id>)` (`0` skips events).
    #[arg(long, default_value_t = 0)]
    pub events: usize,
}

/// CLI arguments for `om bot spawn`.
#[derive(Debug, Args)]
pub struct BotSpawnArgs {
    /// Short human-readable handle for the new specialist bot (e.g. `code-auth`).
    pub name: String,
    /// One-sentence responsibility summary shown in rosters and system context.
    #[arg(long)]
    pub role: String,
    /// Optional detailed domain system prompt.
    #[arg(long)]
    pub instructions: Option<String>,
    /// Optional initial task prompt delivered immediately upon creation.
    #[arg(long)]
    pub prompt: Option<String>,
    /// Local file(s) to upload via `POST /v1/blobs` and attach to the initial task (repeatable).
    #[arg(short = 'a', long = "attach")]
    pub attachments: Vec<PathBuf>,
    /// Optional capability group(s) mounted in the `"mount"` policy layer (repeatable; always keeps kernel built-ins).
    #[arg(long = "group")]
    pub groups: Vec<String>,
    /// Optional skill name(s) mounted in the `"mount"` policy layer (repeatable; omit to inherit all skills).
    #[arg(long = "skill")]
    pub skills: Vec<String>,
    /// Named policy layer specification `<name>=<json>` (repeatable; full `BotPolicyLayer` JSON).
    #[arg(long = "layer")]
    pub layers: Vec<String>,
    /// Exclude this bot from Foreground's 64-slot `Zone 3B` live roster (and automatic failure alerts).
    #[arg(long)]
    pub no_roster: bool,
    /// Optional per-Bot model route alias or `<provider>/<model>` override.
    #[arg(long)]
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum)]
    pub reasoning_effort: Option<ReasoningEffortArg>,
    /// Initial coordinate label `KEY=VAL` (repeatable; `<= 32` entries).
    #[arg(long = "label")]
    pub labels: Vec<String>,
}

/// CLI arguments for `om bot patch`.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct BotPatchArgs {
    /// Target persistent specialist `BotId`.
    pub bot_id: String,
    /// Replacement short handle (`name`).
    #[arg(long)]
    pub name: Option<String>,
    /// Replacement one-sentence responsibility summary (`role`).
    #[arg(long)]
    pub role: Option<String>,
    /// Replacement domain system prompt (`instructions`).
    #[arg(long, conflicts_with = "clear_instructions")]
    pub instructions: Option<String>,
    /// Clear stored `instructions`.
    #[arg(long, conflicts_with = "instructions")]
    pub clear_instructions: bool,
    /// Replace the `"mount"` capability layer with these group(s) (repeatable; keeps kernel built-ins).
    #[arg(long = "group", conflicts_with = "clear_groups")]
    pub groups: Vec<String>,
    /// Remove the `"mount"` capability restriction (preserves mounted skills if any).
    #[arg(long, conflicts_with = "groups")]
    pub clear_groups: bool,
    /// Replace the `"mount"` skill allowlist with these skill(s) (repeatable).
    #[arg(long = "skill", conflicts_with = "clear_skills")]
    pub skills: Vec<String>,
    /// Remove the `"mount"` skill restriction (preserves mounted capability groups if any).
    #[arg(long, conflicts_with = "skills")]
    pub clear_skills: bool,
    /// Upsert a named policy layer `<name>=<json>` (repeatable; replaces that layer atomically).
    #[arg(long = "layer")]
    pub layers: Vec<String>,
    /// Remove a named policy layer `<name>` (repeatable).
    #[arg(long = "clear-layer")]
    pub clear_layers: Vec<String>,
    /// Update `policy.in_roster` (`true` or `false`).
    #[arg(long)]
    pub in_roster: Option<bool>,
    /// Set per-Bot model route alias or `<provider>/<model>` override.
    #[arg(long, conflicts_with = "clear_model")]
    pub model: Option<String>,
    /// Clear per-Bot `model` override so the Bot inherits global `bot_model`.
    #[arg(long, conflicts_with = "model")]
    pub clear_model: bool,
    /// Set per-Bot reasoning effort override (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum, conflicts_with = "clear_reasoning_effort")]
    pub reasoning_effort: Option<ReasoningEffortArg>,
    /// Clear per-Bot `reasoning_effort` override so the Bot inherits global `bot_reasoning_effort`.
    #[arg(long, conflicts_with = "reasoning_effort")]
    pub clear_reasoning_effort: bool,
    /// Upsert coordinate label `KEY=VAL` (repeatable).
    #[arg(long = "label")]
    pub labels: Vec<String>,
    /// Remove coordinate label `KEY` (repeatable).
    #[arg(long = "clear-label")]
    pub clear_labels: Vec<String>,
}

/// CLI arguments for `om bot talk`.
#[derive(Debug, Args)]
pub struct BotTalkArgs {
    /// Target persistent specialist `BotId`.
    pub bot_id: String,
    /// Text message to deliver (optional when passing `--attach`).
    pub prompt: Option<String>,
    /// Local file(s) to upload via `POST /v1/blobs` and attach as `Part::Blob` (repeatable).
    #[arg(short = 'a', long = "attach")]
    pub attachments: Vec<PathBuf>,
    /// Scheduling priority (`low`, `normal`, `high`, `urgent`).
    #[arg(long, value_enum, default_value_t = BotPriorityArg::Normal)]
    pub priority: BotPriorityArg,
    /// Optional idempotency key deduplicated per `(bot_id, idempotency_key)`.
    #[arg(long)]
    pub idempotency_key: Option<String>,
}

/// CLI arguments for `om bot watch`.
#[derive(Debug, Args)]
pub struct BotWatchArgs {
    /// Target persistent specialist `BotId`.
    pub bot_id: String,
    /// Exit automatically once the watched bot transitions to a resting state (`idle`, `failed`, `cancelled`, or `closed`).
    #[arg(long)]
    pub until_idle: bool,
}

/// Shared `BotId` argument for `bot stop` and `bot close`.
#[derive(Debug, Args)]
pub struct BotIdArgs {
    /// Persistent specialist `BotId`.
    pub bot_id: String,
}

/// Executes a `bot` subcommand.
pub async fn run_bot(target_opts: &TargetOptions, cmd: BotCommand, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        BotCommand::List(args) => handle_bot_list(&target.client, args, json_out).await,
        BotCommand::Inspect(args) => handle_bot_inspect(&target.client, args, json_out).await,
        BotCommand::Spawn(args) => handle_bot_spawn(&target.client, args, json_out).await,
        BotCommand::Patch(args) => handle_bot_patch(&target.client, args, json_out).await,
        BotCommand::Talk(args) => handle_bot_talk(&target.client, args, json_out).await,
        BotCommand::Watch(args) => handle_bot_watch(&target.client, args, json_out).await,
        BotCommand::Stop(args) => handle_bot_stop(&target.client, args, json_out).await,
        BotCommand::Close(args) => handle_bot_close(&target.client, args, json_out).await,
    }
}

async fn handle_bot_list(client: &OMachineClient, args: BotListArgs, json_out: bool) -> Result<()> {
    let owner = args.owner.map(SourceId::new).transpose()?;
    let labels = parse_label_kv_list(&args.labels)?;
    let page = client
        .bots()
        .query(&BotQuery {
            status: args.status.map(BotStatus::from),
            owner,
            in_roster: args.in_roster,
            keyword: args.keyword,
            labels,
            cursor: None,
            limit: args.limit.clamp(1, 200),
        })
        .await?;
    if json_out {
        print_json(&page)?;
    } else {
        let mode = detect_color_mode();
        println!("{}", render_header("Specialist Bots", mode));
        println!("{}", render_bots_table_string(&page.items, mode));
    }
    Ok(())
}

async fn handle_bot_inspect(
    client: &OMachineClient,
    args: BotInspectArgs,
    json_out: bool,
) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let Some(bot) = client.bots().get(&bot_id).await? else {
        return Err(CliError::Gateway(sdk::GatewayError::NotFound(format!(
            "bot '{bot_id}' not found"
        ))));
    };
    let events = if args.events > 0 {
        let timeline = format!("bot:{bot_id}");
        client
            .timeline()
            .events_before(&timeline, None, Some(args.events))
            .await?
            .events
    } else {
        Vec::new()
    };
    if json_out {
        print_json(&json!({ "bot": bot, "events": events }))?;
    } else {
        print_bot_inspect(&bot, &events);
    }
    Ok(())
}

async fn handle_bot_spawn(
    client: &OMachineClient,
    args: BotSpawnArgs,
    json_out: bool,
) -> Result<()> {
    let parts = collect_message_parts(client, args.prompt.as_deref(), &args.attachments).await?;
    let mut layers = parse_policy_layers(&args.layers)?;
    if !args.groups.is_empty() || !args.skills.is_empty() {
        if layers.contains_key(MOUNT_POLICY_LAYER) {
            return Err(CliError::InvalidArgument(
                "cannot combine --group/--skill with --layer mount=...".to_owned(),
            ));
        }
        let mut mount = BotPolicyLayer::default();
        if !args.groups.is_empty() {
            mount.capabilities = Some(PolicyRule::allow_groups_with_kernel(args.groups));
        }
        if !args.skills.is_empty() {
            mount.skills = Some(PolicyRule::allow_skills(args.skills));
        }
        layers.insert(MOUNT_POLICY_LAYER.to_owned(), mount);
    }
    let has_custom_policy = !layers.is_empty() || args.no_roster;
    let policy = has_custom_policy.then_some(BotPolicy {
        layers,
        in_roster: !args.no_roster,
    });
    let labels = parse_label_kv_list(&args.labels)?;
    let req = BotSpawnRequest {
        name: args.name,
        role: args.role,
        instructions: args.instructions,
        parts: (!parts.is_empty()).then_some(parts),
        policy,
        model: args.model,
        reasoning_effort: args.reasoning_effort.map(ReasoningEffort::from),
        labels,
    };
    let bot = client.bots().spawn(&req).await?;
    if json_out {
        print_json(&json!({ "bot": bot }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Spawned bot '{}' ({}).", bot.name, bot.id), mode)
        );
    }
    Ok(())
}

async fn handle_bot_patch(
    client: &OMachineClient,
    args: BotPatchArgs,
    json_out: bool,
) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let instructions = optional_field_patch(args.clear_instructions, args.instructions);
    let model = optional_field_patch(args.clear_model, args.model);
    let reasoning_effort = optional_field_patch(
        args.clear_reasoning_effort,
        args.reasoning_effort.map(ReasoningEffort::from),
    );
    let layers = build_patched_policy_layers(
        client,
        &bot_id,
        &args.layers,
        &args.clear_layers,
        &args.groups,
        args.clear_groups,
        &args.skills,
        args.clear_skills,
    )
    .await?;
    let labels = parse_label_patch_list(&args.labels, &args.clear_labels)?;
    let policy_patch = BotPolicyPatch {
        layers,
        in_roster: args.in_roster,
    };
    let patch = BotPatch {
        name: args.name,
        role: args.role,
        instructions,
        policy: (!policy_patch.is_empty()).then_some(policy_patch),
        model,
        reasoning_effort,
        labels,
    };
    if patch.is_empty() {
        return Err(CliError::InvalidArgument(
            "bot patch requires at least one field flag (--name, --role, --instructions, --model, --reasoning-effort, --label, --group, --layer, etc.)"
                .to_owned(),
        ));
    }
    let bot = client.bots().patch(&bot_id, &patch).await?;
    if json_out {
        print_json(&json!({ "bot": bot }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Patched bot '{}' ({}).", bot.name, bot.id), mode)
        );
    }
    Ok(())
}

fn optional_field_patch<T>(clear: bool, value: Option<T>) -> FieldPatch<T> {
    if clear {
        FieldPatch::Clear
    } else if let Some(val) = value {
        FieldPatch::Set(val)
    } else {
        FieldPatch::Unchanged
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_patched_policy_layers(
    client: &OMachineClient,
    bot_id: &BotId,
    raw_layers: &[String],
    clear_layers: &[String],
    groups: &[String],
    clear_groups: bool,
    skills: &[String],
    clear_skills: bool,
) -> Result<BTreeMap<String, Option<BotPolicyLayer>>> {
    let mut layers: BTreeMap<String, Option<BotPolicyLayer>> = parse_policy_layers(raw_layers)?
        .into_iter()
        .map(|(k, v)| (k, Some(v)))
        .collect();
    for raw_name in clear_layers {
        let name = raw_name.trim();
        if name.is_empty() {
            return Err(CliError::InvalidArgument(
                "--clear-layer name must not be empty".to_owned(),
            ));
        }
        if layers.contains_key(name) {
            return Err(CliError::InvalidArgument(format!(
                "cannot specify both --layer {name}=... and --clear-layer {name}"
            )));
        }
        layers.insert(name.to_owned(), None);
    }
    let touches_mount = clear_groups || !groups.is_empty() || clear_skills || !skills.is_empty();
    if touches_mount {
        if layers.contains_key(MOUNT_POLICY_LAYER) {
            return Err(CliError::InvalidArgument(
                "cannot combine --group/--clear-groups/--skill/--clear-skills with --layer/--clear-layer mount"
                    .to_owned(),
            ));
        }
        let existing = client.bots().get(bot_id).await?.ok_or_else(|| {
            CliError::Gateway(sdk::GatewayError::NotFound(format!(
                "bot '{bot_id}' not found"
            )))
        })?;
        let mut mount = existing
            .policy
            .layers
            .get(MOUNT_POLICY_LAYER)
            .cloned()
            .unwrap_or_default();
        if clear_groups {
            mount.capabilities = None;
        } else if !groups.is_empty() {
            mount.capabilities = Some(PolicyRule::allow_groups_with_kernel(groups.to_vec()));
        }
        if clear_skills {
            mount.skills = None;
        } else if !skills.is_empty() {
            mount.skills = Some(PolicyRule::allow_skills(skills.to_vec()));
        }
        layers.insert(
            MOUNT_POLICY_LAYER.to_owned(),
            (!mount.is_empty()).then_some(mount),
        );
    }
    Ok(layers)
}

fn parse_policy_layers(raw_specs: &[String]) -> Result<BTreeMap<String, BotPolicyLayer>> {
    let mut out = BTreeMap::new();
    for raw in raw_specs {
        let Some((raw_name, raw_json)) = raw.split_once('=') else {
            return Err(CliError::InvalidArgument(format!(
                "invalid --layer '{raw}': expected <name>=<json>"
            )));
        };
        let name = raw_name.trim();
        if name.is_empty() {
            return Err(CliError::InvalidArgument(format!(
                "invalid --layer '{raw}': layer name must not be empty"
            )));
        }
        let layer: BotPolicyLayer = serde_json::from_str(raw_json.trim()).map_err(|err| {
            CliError::InvalidArgument(format!("invalid JSON for --layer '{name}': {err}"))
        })?;
        if out.insert(name.to_owned(), layer).is_some() {
            return Err(CliError::InvalidArgument(format!(
                "duplicate --layer '{name}'"
            )));
        }
    }
    Ok(out)
}

fn parse_label_kv_list(raw_specs: &[String]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for raw in raw_specs {
        let Some((raw_key, raw_val)) = raw.split_once('=') else {
            return Err(CliError::InvalidArgument(format!(
                "invalid --label '{raw}': expected <key>=<value>"
            )));
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key.is_empty() || val.is_empty() {
            return Err(CliError::InvalidArgument(format!(
                "invalid --label '{raw}': key and value must not be empty"
            )));
        }
        if out.insert(key.to_owned(), val.to_owned()).is_some() {
            return Err(CliError::InvalidArgument(format!(
                "duplicate --label '{key}'"
            )));
        }
    }
    Ok(out)
}

fn parse_label_patch_list(
    set_specs: &[String],
    clear_keys: &[String],
) -> Result<BTreeMap<String, Option<String>>> {
    let mut out: BTreeMap<String, Option<String>> = parse_label_kv_list(set_specs)?
        .into_iter()
        .map(|(k, v)| (k, Some(v)))
        .collect();
    for raw_key in clear_keys {
        let key = raw_key.trim();
        if key.is_empty() {
            return Err(CliError::InvalidArgument(
                "--clear-label key must not be empty".to_owned(),
            ));
        }
        if out.contains_key(key) {
            return Err(CliError::InvalidArgument(format!(
                "cannot specify both --label {key}=... and --clear-label {key}"
            )));
        }
        out.insert(key.to_owned(), None);
    }
    Ok(out)
}

async fn handle_bot_talk(client: &OMachineClient, args: BotTalkArgs, json_out: bool) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let parts = collect_message_parts(client, args.prompt.as_deref(), &args.attachments).await?;
    if parts.is_empty() {
        return Err(CliError::InvalidArgument(
            "bot talk requires a non-empty prompt or at least one --attach file".to_owned(),
        ));
    }
    let priority = Priority::from(args.priority);
    let receipt = client
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot_id.clone(),
            parts,
            priority,
            idempotency_key: args.idempotency_key,
        })
        .await?;
    if json_out {
        print_json(&json!({
            "bot_id": receipt.bot_id,
            "delivered": receipt.delivered,
            "created": receipt.created,
            "priority": priority,
        }))?;
    } else {
        let mode = detect_color_mode();
        let msg = if receipt.created {
            format!("Delivered message to bot '{bot_id}'.")
        } else {
            format!("Deduplicated message to bot '{bot_id}' (already accepted).")
        };
        println!("{}", success_badge(&msg, mode));
    }
    Ok(())
}

async fn handle_bot_watch(
    client: &OMachineClient,
    args: BotWatchArgs,
    json_out: bool,
) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let mode = detect_color_mode();
    // Subscribe BEFORE checking current Bot status to eliminate the TOCTOU window where a Bot
    // finishes between `bots().get()` and `WS /v1/signal` handshake, causing `--until-idle` to hang.
    let filter = SignalFilter::topics([SignalTopic::Stream, SignalTopic::Bots, SignalTopic::Turns])
        .with_bot_ids([bot_id.clone()]);
    let mut sig_stream = client.connect_signals(filter).await?;

    let bot = match client.bots().get(&bot_id).await {
        Ok(Some(bot)) => bot,
        Ok(None) => {
            sig_stream.close().await;
            return Err(CliError::InvalidArgument(format!(
                "specialist bot '{bot_id}' not found"
            )));
        }
        Err(err) => {
            sig_stream.close().await;
            return Err(err.into());
        }
    };

    if args.until_idle && is_resting_status(bot.status) {
        if !json_out {
            println!(
                "{}",
                render_header(&format!("Watching Bot: {} ({})", bot.name, bot.id), mode)
            );
            println!(
                "{}",
                muted(
                    &format!(
                        "Bot is already {}; exiting.",
                        crate::cli::ui::format_bot_status(bot.status)
                    ),
                    mode
                )
            );
        }
        sig_stream.close().await;
        return Ok(());
    }

    if !json_out {
        println!(
            "{}",
            render_header(&format!("Watching Bot: {} ({})", bot.name, bot.id), mode)
        );
        println!(
            "{}",
            muted("Connected to WS /v1/signal (Ctrl-C to stop).", mode)
        );
    }

    let mut need_newline = false;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if need_newline && !json_out {
                    println!();
                }
                sig_stream.close().await;
                break;
            }
            maybe_frame = sig_stream.recv() => {
                let Some(frame_res) = maybe_frame else {
                    if need_newline && !json_out {
                        println!();
                    }
                    break;
                };
                if render_bot_watch_frame(
                    frame_res?,
                    args.until_idle,
                    json_out,
                    &mut need_newline,
                    mode,
                )? {
                    if need_newline && !json_out {
                        println!();
                    }
                    sig_stream.close().await;
                    break;
                }
            }
        }
    }
    Ok(())
}

fn render_bot_watch_frame(
    frame: SignalServerFrame,
    until_idle: bool,
    json_out: bool,
    need_newline: &mut bool,
    mode: host::theme::ColorMode,
) -> Result<bool> {
    match frame {
        SignalServerFrame::Signal { signal } => {
            let should_exit = until_idle && is_resting_bot_status(&signal);
            if json_out {
                let line = serde_json::to_string(&signal).map_err(|err| {
                    CliError::InvalidArgument(format!("serialize signal failed: {err}"))
                })?;
                println!("{line}");
            } else {
                render_bot_signal(&signal, need_newline, mode);
            }
            Ok(should_exit)
        }
        SignalServerFrame::Lagged { channel, skipped } => {
            if json_out {
                let line = serde_json::to_string(&json!({
                    "type": "lagged",
                    "channel": channel,
                    "skipped": skipped,
                }))
                .map_err(|err| {
                    CliError::InvalidArgument(format!("serialize lagged signal failed: {err}"))
                })?;
                println!("{line}");
            } else {
                if *need_newline {
                    println!();
                    *need_newline = false;
                }
                println!(
                    "{}",
                    warning_badge(
                        &format!("Signal stream lagged ({channel:?}): skipped {skipped} signals."),
                        mode
                    )
                );
            }
            Ok(false)
        }
        SignalServerFrame::Subscribed { .. } => Ok(false),
        SignalServerFrame::Error { code, message } => Err(CliError::InvalidArgument(format!(
            "signal stream error ({code}): {message}"
        ))),
    }
}

const fn is_resting_status(status: BotStatus) -> bool {
    matches!(
        status,
        BotStatus::Idle | BotStatus::Failed | BotStatus::Cancelled | BotStatus::Closed
    )
}

const fn is_resting_bot_status(signal: &Signal) -> bool {
    matches!(
        signal,
        Signal::BotStatusChanged { status, .. } if is_resting_status(*status)
    )
}

fn render_bot_signal(signal: &Signal, need_newline: &mut bool, mode: host::theme::ColorMode) {
    match signal {
        Signal::Stream { frame, .. } => match frame {
            StreamFrame::TrajectoryBound { .. }
            | StreamFrame::TrajectoryCoalesced { .. }
            | StreamFrame::TrajectoryRebased { .. } => {}
            StreamFrame::Text { text } => {
                print!("{text}");
                let _ = io::stdout().flush();
                *need_newline = !text.ends_with('\n');
            }
            StreamFrame::Reasoning { text } => {
                print!("{}", muted(text, mode));
                let _ = io::stdout().flush();
                *need_newline = !text.ends_with('\n');
            }
            StreamFrame::CapabilityCall { name, .. } => {
                if *need_newline {
                    println!();
                    *need_newline = false;
                }
                println!("{}", muted(&format!("▸ calling tool {name}..."), mode));
            }
            StreamFrame::CapabilityResult { name, is_error, .. } => {
                if *need_newline {
                    println!();
                    *need_newline = false;
                }
                let tag = if *is_error { "error" } else { "ok" };
                println!("{}", muted(&format!("✓ tool {name} ({tag})"), mode));
            }
            StreamFrame::Error { code, message, .. } => {
                if *need_newline {
                    println!();
                    *need_newline = false;
                }
                println!(
                    "{}",
                    warning_badge(&format!("Stream error ({code}): {message}"), mode)
                );
            }
            StreamFrame::End { .. } => {
                if *need_newline {
                    println!();
                    *need_newline = false;
                }
            }
        },
        Signal::BotStatusChanged {
            status,
            status_note,
            ..
        } => {
            if *need_newline {
                println!();
                *need_newline = false;
            }
            let detail = status_note
                .as_deref()
                .map_or_else(String::new, |n| format!(" · {n}"));
            println!(
                "{}",
                muted(
                    &format!(
                        "[status: {}{detail}]",
                        crate::cli::ui::format_bot_status(*status)
                    ),
                    mode
                )
            );
        }
        Signal::TurnFinished {
            turn_id,
            aborted,
            final_event_id,
            ..
        } => {
            if *need_newline {
                println!();
                *need_newline = false;
            }
            let outcome = if *aborted { "aborted" } else { "completed" };
            let ev = final_event_id.map_or_else(String::new, |id| format!(" · event #{id}"));
            println!(
                "{}",
                muted(&format!("[turn #{turn_id} {outcome}{ev}]"), mode)
            );
        }
        _ => {}
    }
}

async fn handle_bot_stop(client: &OMachineClient, args: BotIdArgs, json_out: bool) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let stopped = client.bots().stop(&bot_id).await?;
    if json_out {
        print_json(&json!({ "bot_id": bot_id, "stopped": stopped }))?;
    } else {
        let mode = detect_color_mode();
        if stopped {
            println!(
                "{}",
                success_badge(&format!("Stopped running bot '{bot_id}'."), mode)
            );
        } else {
            println!(
                "{}",
                warning_badge(&format!("Bot '{bot_id}' was not actively running."), mode)
            );
        }
    }
    Ok(())
}

async fn handle_bot_close(client: &OMachineClient, args: BotIdArgs, json_out: bool) -> Result<()> {
    let bot_id = BotId::new(&args.bot_id)?;
    let bot = client.bots().close(&bot_id).await?;
    if json_out {
        print_json(&json!({ "bot": bot }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Closed bot '{}' ({}).", bot.name, bot.id), mode)
        );
    }
    Ok(())
}

async fn collect_message_parts(
    client: &OMachineClient,
    prompt: Option<&str>,
    attachments: &[PathBuf],
) -> Result<Vec<Part>> {
    let mut parts = Vec::new();
    if let Some(text) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(Part::text(text));
    }
    for path in attachments {
        let (part, _receipt) = upload_attachment(client, path).await?;
        parts.push(part);
    }
    Ok(parts)
}
