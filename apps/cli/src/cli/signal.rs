// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Signal Bus subcommands: `om signal { list | emit | watch }`.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};
use host::theme::{ColorMode, muted, render_header, render_kv_table, success_badge, warning_badge};
use proto::BotId;
use proto::event::StreamFrame;
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use sdk::{OMachineClient, SignalEmitRequest};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::cli::ui::{print_json, print_signal_specs_table, truncate_single_line};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om signal`.
#[derive(Debug, Subcommand)]
pub enum SignalCommand {
    /// List online custom signal specifications declared by connected extensions (`signal.list`).
    List {
        /// Optional signal contract filter (`signal:<family>[@<major>[.<minor>]]`).
        #[arg(long)]
        contract: Option<String>,
    },
    /// Emit a custom broadcast signal onto the unified `SignalBus` (`signal.emit`).
    Emit(SignalEmitArgs),
    /// Watch live kernel and custom signals over `WS /v1/signal`.
    Watch(SignalWatchArgs),
}

/// CLI arguments for `om signal emit`.
#[derive(Debug, Args)]
pub struct SignalEmitArgs {
    /// Hierarchical custom signal name (`<namespace>.<event>`, e.g. `demo.ping`).
    pub name: String,
    /// Optional inline JSON payload (conflicts with `--file`; defaults to `{}`).
    #[arg(conflicts_with = "file")]
    pub payload: Option<String>,
    /// Read JSON payload from a local file or `-` for `stdin` (conflicts with positional payload).
    #[arg(long, conflicts_with = "payload")]
    pub file: Option<PathBuf>,
    /// Optional parent custom signal ID (`sig_<boot>_<n>`) for causal chain propagation.
    #[arg(long)]
    pub parent: Option<String>,
}

/// CLI topic selector mirroring [`SignalTopic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SignalTopicArg {
    /// Persisted timeline events (`events`).
    Events,
    /// Foreground/Bot turn completions (`turns`).
    Turns,
    /// Specialist bot lifecycle changes (`bots`).
    Bots,
    /// LLM token/cost usage records (`usage`).
    Usage,
    /// Cloud skill catalog mutations (`skills`).
    Skills,
    /// Live runtime configuration / topology invalidations (`runtime`).
    Runtime,
    /// Security-critical bearer token revocation / expiry facts (`auth`).
    Auth,
    /// Extension and operator custom broadcast signals (`custom`).
    Custom,
    /// Live ephemeral streaming deltas (`stream`).
    Stream,
}

impl From<SignalTopicArg> for SignalTopic {
    fn from(arg: SignalTopicArg) -> Self {
        match arg {
            SignalTopicArg::Events => Self::Events,
            SignalTopicArg::Turns => Self::Turns,
            SignalTopicArg::Bots => Self::Bots,
            SignalTopicArg::Usage => Self::Usage,
            SignalTopicArg::Skills => Self::Skills,
            SignalTopicArg::Runtime => Self::Runtime,
            SignalTopicArg::Auth => Self::Auth,
            SignalTopicArg::Custom => Self::Custom,
            SignalTopicArg::Stream => Self::Stream,
        }
    }
}

/// CLI arguments for `om signal watch`.
#[derive(Debug, Args)]
pub struct SignalWatchArgs {
    /// Filter to specific signal topics (repeatable; defaults to all topics or `custom` if `--pattern` is set).
    #[arg(long = "topic", value_enum)]
    pub topics: Vec<SignalTopicArg>,
    /// Custom signal name or prefix wildcard pattern (e.g. `memory.*`, repeatable).
    #[arg(long = "pattern")]
    pub patterns: Vec<String>,
    /// Restrict bot-scoped signals to specific specialist Bot IDs (repeatable).
    #[arg(long = "bot")]
    pub bots: Vec<String>,
    /// Restrict `events` signals to channel IDs matching this prefix.
    #[arg(long)]
    pub channel_prefix: Option<String>,
    /// Suppress custom signals emitted by the authenticated actor itself.
    #[arg(long)]
    pub exclude_self: bool,
    /// Exit cleanly after receiving at most `N` signals (useful for scripting).
    #[arg(long)]
    pub limit: Option<usize>,
}

/// Executes an `om signal` subcommand.
pub async fn run_signal(
    target_opts: &TargetOptions,
    cmd: SignalCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        SignalCommand::List { contract } => {
            handle_signal_list(&target.client, contract.as_deref(), json_out).await
        }
        SignalCommand::Emit(args) => handle_signal_emit(&target.client, args, json_out).await,
        SignalCommand::Watch(args) => handle_signal_watch(&target.client, args, json_out).await,
    }
}

async fn handle_signal_list(
    client: &OMachineClient,
    contract: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let signals = client.signals().list_filtered(contract).await?;
    if json_out {
        print_json(&json!({ "signals": signals }))?;
    } else {
        print_signal_specs_table(&signals);
    }
    Ok(())
}

async fn handle_signal_emit(
    client: &OMachineClient,
    args: SignalEmitArgs,
    json_out: bool,
) -> Result<()> {
    let raw_payload = if let Some(path) = &args.file {
        if path.as_os_str() == "-" {
            let mut buf = String::new();
            tokio::io::stdin()
                .read_to_string(&mut buf)
                .await
                .map_err(|err| {
                    CliError::InvalidArgument(format!("cannot read payload from stdin: {err}"))
                })?;
            Some(buf)
        } else {
            let text = tokio::fs::read_to_string(path).await.map_err(|err| {
                CliError::InvalidArgument(format!(
                    "cannot read payload file '{}': {err}",
                    path.display()
                ))
            })?;
            Some(text)
        }
    } else {
        args.payload
    };
    let payload: Value = match raw_payload {
        Some(raw) => serde_json::from_str(&raw)
            .map_err(|err| CliError::InvalidArgument(format!("invalid JSON payload: {err}")))?,
        None => json!({}),
    };
    let receipt = client
        .signals()
        .emit(&SignalEmitRequest {
            name: args.name,
            payload,
            parent_signal_id: args.parent,
        })
        .await?;
    if json_out {
        print_json(&receipt)?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Emitted signal '{}'.", receipt.name), mode)
        );
        let rows = vec![
            ("Signal ID", receipt.id),
            ("Name", receipt.name),
            ("Correlation", receipt.correlation_id),
            ("Hop", receipt.hop.to_string()),
            ("Subscribers", receipt.delivered_subscribers.to_string()),
            ("Timestamp (ms)", receipt.ts_ms.to_string()),
        ];
        println!("{}", render_kv_table(&rows, mode));
    }
    Ok(())
}

async fn handle_signal_watch(
    client: &OMachineClient,
    args: SignalWatchArgs,
    json_out: bool,
) -> Result<()> {
    let filter = build_watch_filter(&args)?;
    let mode = detect_color_mode();
    let mut stream = client.connect_signals(filter).await?;

    if !json_out {
        println!("{}", render_header("Watching Signals", mode));
        println!(
            "{}",
            muted("Connected to WS /v1/signal (Ctrl-C to stop).", mode)
        );
    }

    let mut received = 0_usize;
    if args.limit == Some(0) {
        stream.close().await;
        return Ok(());
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                stream.close().await;
                break;
            }
            maybe_frame = stream.recv() => {
                let Some(frame_res) = maybe_frame else {
                    break;
                };
                match frame_res? {
                    SignalServerFrame::Signal { signal } => {
                        if json_out {
                            let line = serde_json::to_string(&signal).map_err(|err| {
                                CliError::InvalidArgument(format!("serialize signal failed: {err}"))
                            })?;
                            println!("{line}");
                        } else {
                            println!("{}", format_signal_line(&signal, mode));
                        }
                        received += 1;
                        if let Some(max) = args.limit
                            && received >= max
                        {
                            stream.close().await;
                            break;
                        }
                    }
                    SignalServerFrame::Lagged { channel, skipped } => {
                        if json_out {
                            let line = serde_json::to_string(&json!({
                                "type": "lagged",
                                "channel": channel,
                                "skipped": skipped,
                            }))
                            .map_err(|err| {
                                CliError::InvalidArgument(format!("serialize lagged frame failed: {err}"))
                            })?;
                            println!("{line}");
                        } else {
                            println!(
                                "{}",
                                warning_badge(
                                    &format!("Signal stream lagged ({channel:?}): skipped {skipped} signals."),
                                    mode
                                )
                            );
                        }
                    }
                    SignalServerFrame::Subscribed { .. } => {}
                    SignalServerFrame::Error { code, message } => {
                        return Err(CliError::InvalidArgument(format!(
                            "signal stream error ({code}): {message}"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

fn build_watch_filter(args: &SignalWatchArgs) -> Result<SignalFilter> {
    let mut filter = if !args.topics.is_empty() {
        let topics: Vec<SignalTopic> = args.topics.iter().copied().map(Into::into).collect();
        let f = SignalFilter::topics(topics);
        if args.patterns.is_empty() {
            f
        } else {
            f.with_custom_patterns(args.patterns.clone())
        }
    } else if !args.patterns.is_empty() {
        SignalFilter::custom(args.patterns.clone())
    } else {
        SignalFilter::all()
    };

    if let Some(prefix) = &args.channel_prefix {
        filter = filter.with_channel_prefix(prefix.clone());
    }
    if !args.bots.is_empty() {
        let bot_ids: Vec<BotId> = args
            .bots
            .iter()
            .map(BotId::new)
            .collect::<std::result::Result<_, _>>()?;
        filter = filter.with_bot_ids(bot_ids);
    }
    if args.exclude_self {
        filter = filter.with_exclude_self(true);
    }
    filter.validate().map_err(CliError::InvalidArgument)?;
    Ok(filter)
}

fn format_signal_line(signal: &Signal, mode: ColorMode) -> String {
    match signal {
        Signal::Custom(sig) => {
            let preview = truncate_single_line(&sig.payload.to_string(), 96);
            let hop_tag = if sig.hop > 0 {
                format!(" hop={}", sig.hop)
            } else {
                String::new()
            };
            format!(
                "[custom] {} ({} · {}{hop_tag}) {preview}",
                sig.name,
                sig.id,
                sig.source.label()
            )
        }
        Signal::EventAppended { event, standalone } => {
            let kind = match &event.kind {
                proto::event::EventKind::User { .. } => "user",
                proto::event::EventKind::Assistant(_) => "assistant",
                proto::event::EventKind::CapabilityResult { .. } => "capability_result",
            };
            let stream = match &event.stream {
                proto::event::EventStream::Foreground => "foreground".to_owned(),
                proto::event::EventStream::Channel(src) => format!("channel:{src}"),
                proto::event::EventStream::Bot(bot_id) => format!("bot:{bot_id}"),
            };
            let suffix = if *standalone { " [standalone]" } else { "" };
            format!("[events] {stream} #{} ({kind}){suffix}", event.id)
        }
        Signal::TurnFinished {
            actor,
            turn_id,
            aborted,
            final_event_id,
        } => {
            let state = if *aborted { "aborted" } else { "completed" };
            let ev = final_event_id.map_or_else(String::new, |id| format!(" · event #{id}"));
            format!("[turns] {} turn #{turn_id} {state}{ev}", actor.label())
        }
        Signal::BotStatusChanged {
            bot_id,
            name,
            status,
            status_note,
        } => {
            let note = status_note
                .as_deref()
                .map_or_else(String::new, |n| format!(" · {n}"));
            format!(
                "[bots] {bot_id} ({name}) -> {}{note}",
                crate::cli::ui::format_bot_status(*status)
            )
        }
        Signal::BotUpdated { bot } => format_bot_updated_line(bot),
        Signal::UsageRecorded {
            actor,
            model,
            input_tokens,
            output_tokens,
            cost_usd,
            ..
        } => {
            let cost = cost_usd.map_or_else(String::new, |c| format!(" · ${c:.4}"));
            format!("[usage] {actor} ({model}) {input_tokens}in/{output_tokens}out{cost}")
        }
        Signal::SkillsChanged { root_sha256 } => {
            let short = root_sha256.get(..19).unwrap_or(root_sha256);
            format!("[skills] catalog updated ({short})")
        }
        Signal::RuntimeChanged { kind } => format!("[runtime] {kind:?} changed"),
        Signal::TokenRevoked {
            token_id,
            source_id,
            reason,
            has_other_active_tokens,
        } => {
            let remaining = if *has_other_active_tokens {
                "other active tokens remain"
            } else {
                "no active tokens remain"
            };
            format!("[auth] token {token_id} ({source_id}) {reason} · {remaining}")
        }
        Signal::Stream {
            actor,
            turn_id,
            frame,
        } => muted(
            &format!(
                "[stream] {} #{turn_id}: {}",
                actor.label(),
                format_stream_frame_desc(frame)
            ),
            mode,
        ),
    }
}

fn format_bot_updated_line(bot: &proto::store::BotSummary) -> String {
    let labels = if bot.labels.is_empty() {
        String::new()
    } else {
        let pairs = bot
            .labels
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(" · labels=[{pairs}]")
    };
    format!("[bots] {} ({}) updated{labels}", bot.id, bot.name)
}

fn format_stream_frame_desc(frame: &StreamFrame) -> String {
    match frame {
        StreamFrame::TrajectoryBound {
            triggers,
            base_version,
        } => format!(
            "trajectory bound (v{base_version}, {} trigger(s))",
            triggers.len()
        ),
        StreamFrame::TrajectoryCoalesced { into_turn_id } => {
            format!("trajectory coalesced -> turn #{into_turn_id}")
        }
        StreamFrame::TrajectoryRebased {
            base_version,
            retry,
        } => format!("trajectory rebased -> v{base_version} (retry {retry})"),
        StreamFrame::Text { text } => truncate_single_line(text, 72),
        StreamFrame::Reasoning { text } => {
            format!("reasoning: {}", truncate_single_line(text, 64))
        }
        StreamFrame::CapabilityCall { name, .. } => format!("call {name}"),
        StreamFrame::CapabilityResult {
            name,
            is_error,
            staged,
            ..
        } => {
            let tag = if *is_error {
                "error"
            } else if *staged {
                "staged"
            } else {
                "ok"
            };
            format!("result {name} ({tag})")
        }
        StreamFrame::Error { code, message, .. } => format!("error {code}: {message}"),
        StreamFrame::End { .. } => "end".to_owned(),
    }
}
