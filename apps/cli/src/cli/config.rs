// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live runtime configuration & client environment registry subcommands:
//! `om config { show | patch | env }` (verb-symmetrical with `oms config`).

use clap::{Args, Subcommand};
use host::theme::{render_env_table, render_header, success_badge};
use proto::ReasoningEffort;
use proto::identity::FieldPatch;
use proto::runtime::{ForegroundConcurrencyPatch, RuntimeConfigPatch};
use serde_json::json;

use crate::cli::ReasoningEffortArg;
use crate::cli::ui::{print_json, print_runtime_config_card};
use crate::env::{EnvVarStatus, detect_color_mode, env_status_snapshot};
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om config`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show the connected server's live hot-reloadable runtime configuration.
    Show,
    /// Patch live runtime model routing or guardrails without restarting the server.
    Patch(ConfigPatchArgs),
    /// Print the authoritative local `om` CLI environment variables registry.
    Env,
}

/// CLI arguments for `om config patch`.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct ConfigPatchArgs {
    /// Replace primary Foreground model route/ID (`default_model`).
    #[arg(long)]
    pub default_model: Option<String>,
    /// Set dedicated specialist Bot model route/ID (`bot_model`).
    #[arg(long, conflicts_with = "clear_bot_model")]
    pub bot_model: Option<String>,
    /// Clear `bot_model` override so Bots inherit `default_model`.
    #[arg(long, conflicts_with = "bot_model")]
    pub clear_bot_model: bool,
    /// Set lightweight utility model route/ID (`utility_model`).
    #[arg(long, conflicts_with = "clear_utility_model")]
    pub utility_model: Option<String>,
    /// Clear `utility_model` override so utility tasks inherit `default_model`.
    #[arg(long, conflicts_with = "utility_model")]
    pub clear_utility_model: bool,
    /// Set lightweight Tier-2 semantic arbiter model route/ID (`arbiter_model`).
    #[arg(long, conflicts_with = "clear_arbiter_model")]
    pub arbiter_model: Option<String>,
    /// Clear `arbiter_model` override so arbitration falls back to `utility_model` / `default_model`.
    #[arg(long, conflicts_with = "arbiter_model")]
    pub clear_arbiter_model: bool,
    /// Set default reasoning effort for Foreground turns (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum, conflicts_with = "clear_default_reasoning_effort")]
    pub default_reasoning_effort: Option<ReasoningEffortArg>,
    /// Clear `default_reasoning_effort` override so Foreground uses provider default.
    #[arg(long, conflicts_with = "default_reasoning_effort")]
    pub clear_default_reasoning_effort: bool,
    /// Set default reasoning effort for specialist Bot turns (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum, conflicts_with = "clear_bot_reasoning_effort")]
    pub bot_reasoning_effort: Option<ReasoningEffortArg>,
    /// Clear `bot_reasoning_effort` override so specialist Bots use provider default.
    #[arg(long, conflicts_with = "bot_reasoning_effort")]
    pub clear_bot_reasoning_effort: bool,
    /// Set independent reasoning effort for `utility_model` (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum, conflicts_with = "clear_utility_reasoning_effort")]
    pub utility_reasoning_effort: Option<ReasoningEffortArg>,
    /// Clear `utility_reasoning_effort` override so utility tasks use provider default.
    #[arg(long, conflicts_with = "utility_reasoning_effort")]
    pub clear_utility_reasoning_effort: bool,
    /// Set independent reasoning effort for Tier-2 semantic arbitration (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum, conflicts_with = "clear_arbiter_reasoning_effort")]
    pub arbiter_reasoning_effort: Option<ReasoningEffortArg>,
    /// Clear `arbiter_reasoning_effort` override so arbitration uses provider default.
    #[arg(long, conflicts_with = "arbiter_reasoning_effort")]
    pub clear_arbiter_reasoning_effort: bool,
    /// Override sliding capability idle watchdog timeout in milliseconds.
    #[arg(long)]
    pub capability_idle_timeout_ms: Option<u64>,
    /// Override Foreground compaction context-window watermark percent (`0` disables).
    #[arg(long)]
    pub foreground_compaction_watermark_pct: Option<u8>,
    /// Override Bot compaction context-window watermark percent (`0` disables).
    #[arg(long)]
    pub bot_compaction_watermark_pct: Option<u8>,
    /// Override cross-extension Control Plane RPC max hop limit (`1..=32`, default `4`).
    #[arg(long)]
    pub control_max_hops: Option<u8>,
    /// Override custom signal causal relay max hop limit (`1..=32`, default `4`).
    #[arg(long)]
    pub signal_max_hops: Option<u8>,
    /// Override per-extension custom signal emit rate limit per 60s window (`0` disables, default `600`).
    #[arg(long)]
    pub signal_max_emits_per_minute: Option<u32>,
    /// Override maximum concurrent speculative Foreground trajectories (`1..=32`, default `4`).
    #[arg(long)]
    pub max_concurrent_trajectories: Option<usize>,
    /// Override maximum validation rebase retries before lease acquisition (`1..=16`, default `3`).
    #[arg(long)]
    pub max_rebase_retries: Option<u32>,
    /// Override Tier-2 arrival conflict threshold `(0.0, 1.0]` (default `0.80`).
    #[arg(long)]
    pub arrival_conflict_threshold: Option<f64>,
    /// Override Tier-2 validation conflict threshold `(0.0, 1.0]` (default `0.05`).
    #[arg(long)]
    pub validation_conflict_threshold: Option<f64>,
}

/// Executes a `config` subcommand.
pub async fn run_config(
    target_opts: &TargetOptions,
    cmd: ConfigCommand,
    json_out: bool,
) -> Result<()> {
    match cmd {
        ConfigCommand::Show => {
            let target = ConnectionTarget::resolve(target_opts)?;
            let cfg = target.client.config().get().await?;
            if json_out {
                print_json(&cfg)?;
            } else {
                print_runtime_config_card(&cfg);
            }
        }
        ConfigCommand::Patch(args) => {
            let patch = build_config_patch(&args)?;
            let target = ConnectionTarget::resolve(target_opts)?;
            let updated = target.client.config().patch(&patch).await?;
            if json_out {
                print_json(&updated)?;
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge("Applied live runtime configuration patch.", mode)
                );
                print_runtime_config_card(&updated);
            }
        }
        ConfigCommand::Env => {
            let snap = env_status_snapshot();
            if json_out {
                let entries: Vec<serde_json::Value> = snap
                    .iter()
                    .map(|(spec, status)| {
                        let value = match status {
                            EnvVarStatus::Unset => serde_json::Value::Null,
                            EnvVarStatus::Set(val) => json!(val),
                            EnvVarStatus::SetRedacted => json!("[SET]"),
                        };
                        json!({
                            "name": spec.name,
                            "scope": spec.scope,
                            "default": spec.default_hint,
                            "sensitive": spec.sensitive,
                            "current": value,
                            "description": spec.description,
                        })
                    })
                    .collect();
                print_json(&json!({ "env": entries }))?;
            } else {
                let mode = detect_color_mode();
                println!("{}", render_header("CLI Environment Registry", mode));
                println!("{}", render_env_table(&snap, mode));
            }
        }
    }
    Ok(())
}

fn build_config_patch(args: &ConfigPatchArgs) -> Result<RuntimeConfigPatch> {
    let bot_model = if args.clear_bot_model {
        FieldPatch::Clear
    } else if let Some(model) = &args.bot_model {
        FieldPatch::Set(model.clone())
    } else {
        FieldPatch::Unchanged
    };
    let utility_model = if args.clear_utility_model {
        FieldPatch::Clear
    } else if let Some(model) = &args.utility_model {
        FieldPatch::Set(model.clone())
    } else {
        FieldPatch::Unchanged
    };
    let arbiter_model = if args.clear_arbiter_model {
        FieldPatch::Clear
    } else if let Some(model) = &args.arbiter_model {
        FieldPatch::Set(model.clone())
    } else {
        FieldPatch::Unchanged
    };
    let concurrency_patch = ForegroundConcurrencyPatch {
        max_concurrent_trajectories: args.max_concurrent_trajectories,
        max_rebase_retries: args.max_rebase_retries,
        arrival_conflict_threshold: args.arrival_conflict_threshold,
        validation_conflict_threshold: args.validation_conflict_threshold,
    };
    let foreground_concurrency = (!concurrency_patch.is_empty()).then_some(concurrency_patch);

    let default_reasoning_effort = if args.clear_default_reasoning_effort {
        FieldPatch::Clear
    } else if let Some(effort) = args.default_reasoning_effort {
        FieldPatch::Set(ReasoningEffort::from(effort))
    } else {
        FieldPatch::Unchanged
    };
    let bot_reasoning_effort = if args.clear_bot_reasoning_effort {
        FieldPatch::Clear
    } else if let Some(effort) = args.bot_reasoning_effort {
        FieldPatch::Set(ReasoningEffort::from(effort))
    } else {
        FieldPatch::Unchanged
    };
    let utility_reasoning_effort = if args.clear_utility_reasoning_effort {
        FieldPatch::Clear
    } else if let Some(effort) = args.utility_reasoning_effort {
        FieldPatch::Set(ReasoningEffort::from(effort))
    } else {
        FieldPatch::Unchanged
    };
    let arbiter_reasoning_effort = if args.clear_arbiter_reasoning_effort {
        FieldPatch::Clear
    } else if let Some(effort) = args.arbiter_reasoning_effort {
        FieldPatch::Set(ReasoningEffort::from(effort))
    } else {
        FieldPatch::Unchanged
    };

    let any_set = args.default_model.is_some()
        || !matches!(bot_model, FieldPatch::Unchanged)
        || !matches!(utility_model, FieldPatch::Unchanged)
        || !matches!(arbiter_model, FieldPatch::Unchanged)
        || !matches!(default_reasoning_effort, FieldPatch::Unchanged)
        || !matches!(bot_reasoning_effort, FieldPatch::Unchanged)
        || !matches!(utility_reasoning_effort, FieldPatch::Unchanged)
        || !matches!(arbiter_reasoning_effort, FieldPatch::Unchanged)
        || args.capability_idle_timeout_ms.is_some()
        || args.foreground_compaction_watermark_pct.is_some()
        || args.bot_compaction_watermark_pct.is_some()
        || args.control_max_hops.is_some()
        || args.signal_max_hops.is_some()
        || args.signal_max_emits_per_minute.is_some()
        || foreground_concurrency.is_some();
    if !any_set {
        return Err(CliError::InvalidArgument(
            "config patch requires at least one flag (e.g. --default-model, --bot-model, --arbiter-model, --utility-reasoning-effort, or --max-concurrent-trajectories)"
                .to_owned(),
        ));
    }

    Ok(RuntimeConfigPatch {
        default_model: args.default_model.clone(),
        bot_model,
        utility_model,
        arbiter_model,
        default_reasoning_effort,
        bot_reasoning_effort,
        utility_reasoning_effort,
        arbiter_reasoning_effort,
        capability_idle_timeout_ms: args.capability_idle_timeout_ms,
        foreground_compaction_watermark_pct: args.foreground_compaction_watermark_pct,
        foreground_concurrency,
        bot_compaction_watermark_pct: args.bot_compaction_watermark_pct,
        control_max_hops: args.control_max_hops,
        signal_max_hops: args.signal_max_hops,
        signal_max_emits_per_minute: args.signal_max_emits_per_minute,
        ..RuntimeConfigPatch::default()
    })
}
