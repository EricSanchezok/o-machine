// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-embodied`) automatically dispatched by `om embodied ...`.

pub mod ui;

use std::collections::BTreeMap;
use std::fmt;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, print_json};
use proto::ReasoningEffort;
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;

use crate::client::EmbodiedControlClient as _;
use crate::contract::{
    ActionMode, BodyBindCerebellumRequest, BodySafetyLockRequest, BodyTransportSpec,
    BodyUpsertRequest, CerebellumProtocol, CerebellumUpsertRequest, EmbodiedError, Result,
    SessionEmergencyStopRequest, SessionTraceRequest,
};
use crate::env::{detect_cli_color_mode, is_json_env_set, read_env_secret};

/// Top-level `om-embodied` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-embodied",
    version,
    about = "Manage O-Machine remote Cerebellum endpoints, external Body Adapters, safety locks, and live sessions"
)]
pub struct EmbodiedCli {
    /// Server connection & output flags injected by `om embodied ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Embodied operation to execute.
    #[command(subcommand)]
    pub command: EmbodiedCommand,
}

/// Supported top-level commands under `om embodied`.
#[derive(Debug, Subcommand)]
pub enum EmbodiedCommand {
    /// Show live embodied runtime status, Reverse-WS bind address, and registry counts.
    Status,
    /// Manage remote API-driven System-1 Cerebellum endpoints.
    Cerebellum {
        /// Cerebellum operation.
        #[command(subcommand)]
        action: CerebellumCommand,
    },
    /// Register, authenticate, bind, unlock, or lock external Body Adapters.
    Body {
        /// Body operation.
        #[command(subcommand)]
        action: BodyCommand,
    },
    /// Inspect live Body sessions, export black-box traces, or trigger operator emergency stop.
    Session {
        /// Session operation.
        #[command(subcommand)]
        action: SessionCommand,
    },
}

/// Subcommands under `om embodied cerebellum`.
#[derive(Debug, Subcommand)]
pub enum CerebellumCommand {
    /// List registered remote Cerebellum endpoints.
    List,
    /// Inspect one registered remote Cerebellum.
    Get {
        /// Cerebellum ID.
        id: String,
    },
    /// Register or update a remote Cerebellum API endpoint.
    Add(Box<CerebellumAddArgs>),
    /// Remove a registered remote Cerebellum.
    Remove {
        /// Cerebellum ID.
        id: String,
    },
    /// Probe connectivity and inference latency of a registered remote Cerebellum.
    Test {
        /// Cerebellum ID.
        id: String,
    },
}

/// Subcommands under `om embodied body`.
#[derive(Debug, Subcommand)]
pub enum BodyCommand {
    /// List registered Bodies with live status and session state.
    List,
    /// Inspect one Body by ID.
    Get {
        /// Body ID.
        body_id: String,
    },
    /// Register or update an external Body Adapter.
    Add(Box<BodyAddArgs>),
    /// Remove a Body, revoke its token, and unmount its dynamic tools.
    Remove {
        /// Body ID.
        body_id: String,
    },
    /// Bind a Body to a remote Cerebellum (or pass `--cerebellum none` for Brain-only mode).
    Bind {
        /// Body ID.
        body_id: String,
        /// Remote Cerebellum ID, or `none` to explicitly use Brain-only mode.
        #[arg(long)]
        cerebellum: String,
    },
    /// Mint a fresh one-time Reverse-WS Bearer token for a Body.
    TokenCreate {
        /// Body ID.
        body_id: String,
    },
    /// Revoke a Body's active Reverse-WS Bearer token and drop live connections.
    TokenRevoke {
        /// Body ID.
        body_id: String,
    },
    /// Explicitly unlock a Body's safety lock (`SafetyLocked -> ReadyIdle`).
    Unlock {
        /// Body ID.
        body_id: String,
        /// Optional audit reason.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Explicitly engage a Body's safety lock (`-> SafetyLocked` + `SoftPause`).
    Lock {
        /// Body ID.
        body_id: String,
        /// Optional audit reason.
        #[arg(long)]
        reason: Option<String>,
    },
}

/// Subcommands under `om embodied session`.
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// List all Body sessions.
    List,
    /// Inspect one Body session in detail.
    Inspect {
        /// Body ID.
        body_id: String,
    },
    /// Export recent black-box ticks from `SessionRecorder`.
    Trace {
        /// Body ID.
        body_id: String,
        /// Maximum recent entries to return (default `50`).
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Forcefully detach a Body session from its bound Bot.
    Detach {
        /// Body ID.
        body_id: String,
    },
    /// Operator emergency kill-switch (`PausedByHuman` + `EmergencyHold`) on one Body or `--all`.
    Stop {
        /// Target Body ID (omit with `--all` to emergency-stop every Body).
        body_id: Option<String>,
        /// Stop all registered Bodies.
        #[arg(long)]
        all: bool,
        /// Optional emergency stop reason.
        #[arg(long)]
        reason: Option<String>,
    },
}

/// Wire protocol choice for `om embodied cerebellum add`.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliProtocol {
    /// `NanoJev` / `DJev-serve` `POST /api/evaluate`.
    DjevEvaluate,
    /// OpenAI-compatible `/chat/completions` structured JSON.
    OpenaiStructured,
    /// Remote VLA continuous action-chunk endpoint.
    ActionChunk,
    /// Canonical `CerebellumStepRequest` / `CerebellumStepResponse` pass-through.
    HttpCustom,
}

impl From<CliProtocol> for CerebellumProtocol {
    fn from(value: CliProtocol) -> Self {
        match value {
            CliProtocol::DjevEvaluate => Self::DjevEvaluate,
            CliProtocol::OpenaiStructured => Self::OpenAiStructured,
            CliProtocol::ActionChunk => Self::ActionChunk,
            CliProtocol::HttpCustom => Self::HttpCustom,
        }
    }
}

/// Action mode choice for CLI flags.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliActionMode {
    /// Discrete option selection.
    DiscreteChoice,
    /// Structured JSON command.
    StructuredCommand,
    /// Continuous trajectory action chunk.
    ActionChunk,
}

impl From<CliActionMode> for ActionMode {
    fn from(value: CliActionMode) -> Self {
        match value {
            CliActionMode::DiscreteChoice => Self::DiscreteChoice,
            CliActionMode::StructuredCommand => Self::StructuredCommand,
            CliActionMode::ActionChunk => Self::ActionChunk,
        }
    }
}

/// Normalized reasoning effort choice for `om embodied cerebellum add --reasoning-effort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliReasoningEffort {
    /// Disable extended reasoning / thinking.
    Off,
    /// Light reasoning effort.
    Low,
    /// Balanced reasoning effort.
    Medium,
    /// Deep reasoning effort.
    High,
    /// Maximum reasoning budget supported by the target model.
    Max,
}

impl From<CliReasoningEffort> for ReasoningEffort {
    fn from(value: CliReasoningEffort) -> Self {
        match value {
            CliReasoningEffort::Off => Self::Off,
            CliReasoningEffort::Low => Self::Low,
            CliReasoningEffort::Medium => Self::Medium,
            CliReasoningEffort::High => Self::High,
            CliReasoningEffort::Max => Self::Max,
        }
    }
}

/// Arguments for `om embodied cerebellum add` (manual redacted `Debug`).
#[derive(Args)]
pub struct CerebellumAddArgs {
    /// Unique Cerebellum identifier.
    pub id: String,
    /// Remote wire protocol driver.
    #[arg(long, value_enum)]
    pub protocol: CliProtocol,
    /// Remote HTTP(S) endpoint URL.
    #[arg(long)]
    pub url: String,
    /// Optional human display name.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional model identifier (required for `openai-structured`).
    #[arg(long)]
    pub model: Option<String>,
    /// Supported action modes (repeatable; defaults from protocol when omitted).
    #[arg(long = "mode", value_enum)]
    pub modes: Vec<CliActionMode>,
    /// Endpoint supports image/media frames.
    #[arg(long)]
    pub vision: bool,
    /// Optional continuous action space ID.
    #[arg(long)]
    pub action_space_id: Option<String>,
    /// Optional continuous observation space ID.
    #[arg(long)]
    pub observation_space_id: Option<String>,
    /// Endpoint tracks stateful `session_id` + `/reset`.
    #[arg(long)]
    pub stateful: bool,
    /// Optional per-request HTTP timeout (ms).
    #[arg(long)]
    pub timeout_ms: Option<u64>,
    /// Optional `max_tokens` for `openai-structured`.
    #[arg(long)]
    pub max_tokens: Option<u32>,
    /// Optional normalized `reasoning_effort` hint (`off`, `low`, `medium`, `high`, `max`).
    #[arg(long, value_enum)]
    pub reasoning_effort: Option<CliReasoningEffort>,
    /// Optional fallback Cerebellum ID.
    #[arg(long)]
    pub fallback: Option<String>,
    /// Optional remote API key (stored exclusively in `EmbodiedVault`).
    #[arg(long, hide_env_values = true, conflicts_with = "api_key_env")]
    pub api_key: Option<String>,
    /// Optional environment variable name supplying the remote API key (avoids passing secrets on `argv`).
    #[arg(long, conflicts_with = "api_key")]
    pub api_key_env: Option<String>,
    /// Optional custom auth header name (default `Authorization: Bearer`).
    #[arg(long)]
    pub auth_header: Option<String>,
    /// Also set this Cerebellum as global default for the specified `ActionMode`.
    #[arg(long, value_enum)]
    pub default_for_mode: Option<CliActionMode>,
}

impl fmt::Debug for CerebellumAddArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumAddArgs")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("url", &self.url)
            .field("model", &self.model)
            .field(
                "has_api_key",
                &(self.api_key.is_some() || self.api_key_env.is_some()),
            )
            .finish_non_exhaustive()
    }
}

/// Transport type choice for `om embodied body add`.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliBodyTransport {
    /// Body connects inbound to `oms-ext-embodied` Reverse-WS listener with a Bearer token (default).
    ReverseWs,
    /// Managed local NDJSON `stdio` subprocess.
    Stdio,
    /// Outbound WebSocket connection to a fixed LAN Body URL.
    ForwardWs,
}

/// Arguments for `om embodied body add`.
#[derive(Debug, Args)]
pub struct BodyAddArgs {
    /// Unique Body identifier.
    pub body_id: String,
    /// Optional human display name.
    #[arg(long)]
    pub name: Option<String>,
    /// Transport driver (`reverse-ws`, `stdio`, `forward-ws`).
    #[arg(long, value_enum, default_value_t = CliBodyTransport::ReverseWs)]
    pub transport: CliBodyTransport,
    /// For `--transport stdio`: executable command path/name.
    #[arg(long)]
    pub command: Option<String>,
    /// For `--transport stdio`: repeatable command arguments.
    #[arg(long = "arg")]
    pub args: Vec<String>,
    /// For `--transport stdio`: optional working directory.
    #[arg(long)]
    pub cwd: Option<String>,
    /// For `--transport forward-ws`: target `ws://` or `wss://` URL.
    #[arg(long)]
    pub url: Option<String>,
    /// Optional default remote Cerebellum ID.
    #[arg(long)]
    pub cerebellum: Option<String>,
    /// Explicitly run in Brain-only mode (`cerebellum = none`).
    #[arg(long)]
    pub brain_only: bool,
    /// Operator override forcing `SafetyLocked` on attach regardless of Body handshake.
    #[arg(long)]
    pub force_safety_unlock: bool,
    /// Optional max cadence cap (Hz).
    #[arg(long)]
    pub max_rate_hz: Option<u32>,
}

/// Executes a parsed [`EmbodiedCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: EmbodiedCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_cli_color_mode();
    let client = cli
        .target
        .build_client()
        .map_err(EmbodiedError::Transport)?;

    match cli.command {
        EmbodiedCommand::Status => {
            let report = client.embodied_status().await.map_err(map_gw)?;
            print_or_render(&report, json_mode, || ui::render_status(&report, color))
        }
        EmbodiedCommand::Cerebellum { action } => {
            dispatch_cerebellum(&client, action, json_mode, color).await
        }
        EmbodiedCommand::Body { action } => dispatch_body(&client, action, json_mode, color).await,
        EmbodiedCommand::Session { action } => {
            dispatch_session(&client, action, json_mode, color).await
        }
    }
}

async fn dispatch_cerebellum(
    client: &OMachineClient,
    action: CerebellumCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        CerebellumCommand::List => {
            let list = client.embodied_cerebellum_list().await.map_err(map_gw)?;
            print_or_render(&list, json_mode, || {
                ui::render_cerebellum_list(&list, color)
            })
        }
        CerebellumCommand::Get { id } => {
            let item = client.embodied_cerebellum_get(&id).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || {
                ui::render_cerebellum_detail(&item, color)
            })
        }
        CerebellumCommand::Add(args) => {
            let resolved_api_key = if let Some(var_name) = args.api_key_env.as_deref() {
                Some(read_env_secret(var_name)?)
            } else {
                args.api_key
            };
            let req = CerebellumUpsertRequest {
                id: args.id,
                display_name: args.name,
                protocol: args.protocol.into(),
                endpoint: args.url,
                model: args.model,
                supported_action_modes: args.modes.into_iter().map(Into::into).collect(),
                supports_vision: args.vision,
                action_space_id: args.action_space_id,
                observation_space_id: args.observation_space_id,
                stateful_session: args.stateful,
                timeout_ms: args.timeout_ms,
                max_tokens: args.max_tokens,
                reasoning_effort: args.reasoning_effort.map(Into::into),
                fallback_id: args.fallback,
                api_key: resolved_api_key,
                clear_api_key: false,
                auth_header_name: args.auth_header,
                extra: serde_json::Map::new(),
                set_default_for_mode: args.default_for_mode.map(Into::into),
            };
            let item = client
                .embodied_cerebellum_upsert(&req)
                .await
                .map_err(map_gw)?;
            print_or_render(&item, json_mode, || {
                ui::render_cerebellum_detail(&item, color)
            })
        }
        CerebellumCommand::Remove { id } => {
            let resp = client
                .embodied_cerebellum_remove(&id)
                .await
                .map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                if resp.removed {
                    format!("Removed cerebellum '{}'.", resp.id)
                } else {
                    format!("Cerebellum '{}' was not registered.", resp.id)
                }
            })
        }
        CerebellumCommand::Test { id } => {
            let report = client.embodied_cerebellum_test(&id).await.map_err(map_gw)?;
            print_or_render(&report, json_mode, || {
                ui::render_cerebellum_test(&report, color)
            })
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn dispatch_body(
    client: &OMachineClient,
    action: BodyCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        BodyCommand::List => {
            let list = client.embodied_body_list().await.map_err(map_gw)?;
            print_or_render(&list, json_mode, || ui::render_body_list(&list, color))
        }
        BodyCommand::Get { body_id } => {
            let item = client.embodied_body_get(&body_id).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::Add(args) => {
            let transport = match args.transport {
                CliBodyTransport::ReverseWs => BodyTransportSpec::ReverseWs,
                CliBodyTransport::Stdio => {
                    let command = args.command.ok_or_else(|| {
                        EmbodiedError::InvalidArgument(
                            "--command is required when --transport stdio".to_owned(),
                        )
                    })?;
                    BodyTransportSpec::Stdio {
                        command,
                        args: args.args,
                        cwd: args.cwd,
                        env: BTreeMap::new(),
                    }
                }
                CliBodyTransport::ForwardWs => {
                    let url = args.url.ok_or_else(|| {
                        EmbodiedError::InvalidArgument(
                            "--url is required when --transport forward-ws".to_owned(),
                        )
                    })?;
                    BodyTransportSpec::ForwardWs { url }
                }
            };
            let req = BodyUpsertRequest {
                body_id: args.body_id,
                display_name: args.name,
                transport,
                default_cerebellum_id: args.cerebellum,
                cerebellum_disabled: args.brain_only,
                force_require_safety_unlock: args.force_safety_unlock,
                hysteresis_override: None,
                max_rate_hz_override: args.max_rate_hz,
            };
            let item = client.embodied_body_upsert(&req).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::Remove { body_id } => {
            let resp = client
                .embodied_body_remove(&body_id)
                .await
                .map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                if resp.removed {
                    format!("Removed body '{}'.", resp.id)
                } else {
                    format!("Body '{}' was not registered.", resp.id)
                }
            })
        }
        BodyCommand::Bind {
            body_id,
            cerebellum,
        } => {
            let cereb = (!cerebellum.eq_ignore_ascii_case("none")).then_some(cerebellum);
            let item = client
                .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
                    body_id,
                    cerebellum_id: cereb,
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::TokenCreate { body_id } => {
            let resp = client
                .embodied_body_token_create(&body_id)
                .await
                .map_err(map_gw)?;
            print_or_render(&resp, json_mode, || ui::render_body_token(&resp, color))
        }
        BodyCommand::TokenRevoke { body_id } => {
            let resp = client
                .embodied_body_token_revoke(&body_id)
                .await
                .map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                if resp.removed {
                    format!("Revoked Bearer token for body '{}'.", resp.id)
                } else {
                    format!("No active token found for body '{}'.", resp.id)
                }
            })
        }
        BodyCommand::Unlock { body_id, reason } => {
            let snap = client
                .embodied_body_unlock(&BodySafetyLockRequest { body_id, reason })
                .await
                .map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
        BodyCommand::Lock { body_id, reason } => {
            let snap = client
                .embodied_body_lock(&BodySafetyLockRequest { body_id, reason })
                .await
                .map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
    }
}

async fn dispatch_session(
    client: &OMachineClient,
    action: SessionCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        SessionCommand::List => {
            let list = client.embodied_session_list().await.map_err(map_gw)?;
            print_or_render(&list, json_mode, || ui::render_session_list(&list, color))
        }
        SessionCommand::Inspect { body_id } => {
            let snap = client
                .embodied_session_inspect(&body_id)
                .await
                .map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
        SessionCommand::Trace { body_id, limit } => {
            let trace = client
                .embodied_session_trace(&SessionTraceRequest {
                    body_id,
                    limit: Some(limit),
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&trace, json_mode, || {
                ui::render_session_trace(&trace, color)
            })
        }
        SessionCommand::Detach { body_id } => {
            let snap = client
                .embodied_session_detach(&body_id)
                .await
                .map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
        SessionCommand::Stop {
            body_id,
            all,
            reason,
        } => {
            let target = if all {
                None
            } else {
                Some(body_id.ok_or_else(|| {
                    EmbodiedError::InvalidArgument(
                        "specify <body_id> or pass --all for emergency stop".to_owned(),
                    )
                })?)
            };
            let resp = client
                .embodied_session_emergency_stop(&SessionEmergencyStopRequest {
                    body_id: target,
                    reason,
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                format!(
                    "Emergency stop issued for {} body(s): {}",
                    resp.stopped_bodies.len(),
                    resp.stopped_bodies.join(", ")
                )
            })
        }
    }
}

fn print_or_render<T: serde::Serialize>(
    value: &T,
    json_mode: bool,
    render: impl FnOnce() -> String,
) -> Result<()> {
    if json_mode {
        print_json(value).map_err(|err| EmbodiedError::Internal(err.to_string()))?;
    } else {
        println!("{}", render());
    }
    Ok(())
}

#[allow(clippy::needless_pass_by_value)]
fn map_gw(err: sdk::GatewayError) -> EmbodiedError {
    EmbodiedError::Transport(err.to_string())
}
