// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-embodied`) automatically dispatched by `om embodied ...`.

pub mod ui;

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, muted, print_json, warning_badge};
use proto::identity::FieldPatch;
use proto::signal::{Signal, SignalFilter};
use proto::wire::SignalServerFrame;
use proto::{BotId, ReasoningEffort, Value};
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;
use serde::Serialize;

use crate::client::EmbodiedControlHandle;
use crate::contract::{
    ActionMode, BodyBindCerebellumRequest, BodyListRequest, BodyPatchRequest,
    BodySafetyLockRequest, BodySenseRpcRequest, BodyTransportSpec, BodyUpsertRequest,
    CerebellumDiscoverModelsRequest, CerebellumDraftSpec, CerebellumListRequest,
    CerebellumPatchRequest, CerebellumProtocol, CerebellumUpsertRequest,
    EMBODIED_CONTROL_NAMESPACE, EmbodiedError, Result, SessionDetachRequest,
    SessionEmergencyStopRequest, SessionListRequest, SessionListResponse, SessionState,
    SessionTraceRequest,
};
use crate::env::{
    OMACHINE_EMBODIED_CONTROL_NAMESPACE, detect_cli_color_mode, is_json_env_set, read_env_secret,
};

const MAX_WATCH_RECENT_EVENTS: usize = 8;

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
    /// Target embodied Control Plane namespace (defaults to injected `OMACHINE_EXT_ID` or `"embodied"`).
    #[arg(long, global = true, env = OMACHINE_EMBODIED_CONTROL_NAMESPACE)]
    pub namespace: Option<String>,
    /// Embodied operation to execute.
    #[command(subcommand)]
    pub command: EmbodiedCommand,
}

/// Supported top-level commands under `om embodied`.
#[derive(Debug, Subcommand)]
pub enum EmbodiedCommand {
    /// Show live embodied runtime status, Reverse-WS bind address, and registry counts.
    Status,
    /// Run structured embodied runtime configuration and readiness diagnostics.
    Doctor,
    /// Stream real-time `<namespace>.*` signals over `WS /v1/signal`.
    Events(EventsArgs),
    /// Watch live Body sessions reactively via `WS /v1/signal` with fallback refresh.
    Watch(WatchArgs),
    /// Manage remote API-driven System-1 Cerebellum endpoints.
    Cerebellum {
        /// Cerebellum operation.
        #[command(subcommand)]
        action: CerebellumCommand,
    },
    /// Register, patch, sense, authenticate, bind, unlock, or lock external Body Adapters.
    Body {
        /// Body operation.
        #[command(subcommand)]
        action: BodyCommand,
    },
    /// Inspect live Body sessions, export/follow black-box traces, or trigger emergency stop.
    Session {
        /// Session operation.
        #[command(subcommand)]
        action: SessionCommand,
    },
}

/// Arguments for `om embodied events`.
#[derive(Debug, Args)]
pub struct EventsArgs {
    /// Filter signals to a single `body_id`.
    #[arg(long)]
    pub body: Option<String>,
    /// Optional maximum number of matching signals to emit before exiting.
    #[arg(long)]
    pub limit: Option<usize>,
}

/// Arguments for `om embodied watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Optional single `body_id` to watch.
    #[arg(long)]
    pub body: Option<String>,
    /// Fallback periodic refresh interval in seconds (default `5`).
    #[arg(long, default_value_t = 5)]
    pub interval_secs: u64,
}

/// Subcommands under `om embodied cerebellum`.
#[derive(Debug, Subcommand)]
pub enum CerebellumCommand {
    /// Show built-in Cerebellum protocols, canonical defaults, and curated models.
    Catalog,
    /// Discover live decision models from a supported multi-model gateway (e.g. `OpenRouter`).
    Models(CerebellumModelsArgs),
    /// List registered remote Cerebellum endpoints.
    List(CerebellumListArgs),
    /// Inspect one registered remote Cerebellum.
    Get {
        /// Cerebellum ID.
        id: String,
    },
    /// Register or replace a remote Cerebellum API endpoint.
    Add(Box<CerebellumAddArgs>),
    /// Partially update an existing remote Cerebellum while preserving untouched fields.
    Patch(Box<CerebellumPatchArgs>),
    /// Remove a registered remote Cerebellum.
    Remove {
        /// Cerebellum ID.
        id: String,
    },
    /// Probe connectivity and inference latency of a saved Cerebellum or an unsaved `--draft`.
    Test(Box<CerebellumTestArgs>),
}

/// Filter arguments for `om embodied cerebellum models`.
#[derive(Debug, Args)]
pub struct CerebellumModelsArgs {
    /// Target protocol supporting live model discovery (default `openrouter-decisions`).
    #[arg(long, value_enum, default_value_t = CliProtocol::OpenrouterDecisions)]
    pub protocol: CliProtocol,
    /// Optional custom gateway base URL override.
    #[arg(long)]
    pub url: Option<String>,
    /// Optional case-insensitive substring filter over model ID and display name.
    #[arg(long)]
    pub query: Option<String>,
    /// Only show models accepting image frames.
    #[arg(long)]
    pub vision: bool,
    /// Only show free-tier (`$0`) models.
    #[arg(long)]
    pub free: bool,
    /// Bypass the 5-minute server cache and fetch freshly from upstream.
    #[arg(long)]
    pub refresh: bool,
}

/// Arguments for `om embodied cerebellum test` (manual redacted `Debug`).
#[derive(Args)]
pub struct CerebellumTestArgs {
    /// Existing Cerebellum ID to probe (omit when using `--draft`).
    #[arg(conflicts_with = "draft")]
    pub id: Option<String>,
    /// Probe an unsaved draft Cerebellum configuration without persisting it.
    #[arg(long, conflicts_with = "id")]
    pub draft: bool,
    /// Draft wire protocol driver (required with `--draft`).
    #[arg(long, value_enum, requires = "draft")]
    pub protocol: Option<CliProtocol>,
    /// Optional draft HTTP(S) endpoint URL (defaults from protocol when available).
    #[arg(long, requires = "draft")]
    pub url: Option<String>,
    /// Optional draft model identifier (required for `openrouter-decisions` and `openai-chat`).
    #[arg(long, requires = "draft")]
    pub model: Option<String>,
    /// Optional draft supported action modes (repeatable; defaults from protocol when omitted).
    #[arg(long = "mode", value_enum, requires = "draft")]
    pub modes: Vec<CliActionMode>,
    /// Draft endpoint accepts image/media frames.
    #[arg(long, requires = "draft")]
    pub vision: bool,
    /// Optional draft continuous action space ID.
    #[arg(long, requires = "draft")]
    pub action_space_id: Option<String>,
    /// Draft endpoint tracks stateful `session_id` + `/reset`.
    #[arg(long, requires = "draft")]
    pub stateful: bool,
    /// Optional draft per-request HTTP timeout (ms).
    #[arg(long, requires = "draft")]
    pub timeout_ms: Option<u64>,
    /// Optional draft `max_tokens` for `openai-chat`.
    #[arg(long, requires = "draft")]
    pub max_tokens: Option<u32>,
    /// Optional draft normalized `reasoning_effort` hint.
    #[arg(long, value_enum, requires = "draft")]
    pub reasoning_effort: Option<CliReasoningEffort>,
    /// Optional ephemeral API key for draft probe (never persisted).
    #[arg(
        long,
        hide_env_values = true,
        requires = "draft",
        conflicts_with = "api_key_env",
        conflicts_with = "reuse_secret_from"
    )]
    pub api_key: Option<String>,
    /// Read ephemeral draft API key from an environment variable.
    #[arg(
        long,
        requires = "draft",
        conflicts_with = "api_key",
        conflicts_with = "reuse_secret_from"
    )]
    pub api_key_env: Option<String>,
    /// Reuse the stored vault secret from an existing saved Cerebellum ID for this draft probe.
    #[arg(
        long,
        requires = "draft",
        conflicts_with = "api_key",
        conflicts_with = "api_key_env"
    )]
    pub reuse_secret_from: Option<String>,
    /// Optional custom auth header name override for draft probe.
    #[arg(long, requires = "draft")]
    pub auth_header: Option<String>,
    /// Repeatable extra driver JSON parameters (`KEY=JSON_VALUE`).
    #[arg(long = "extra", requires = "draft")]
    pub extra: Vec<String>,
}

impl fmt::Debug for CerebellumTestArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumTestArgs")
            .field("id", &self.id)
            .field("draft", &self.draft)
            .field("protocol", &self.protocol)
            .field("url", &self.url)
            .field("model", &self.model)
            .field(
                "has_api_key",
                &(self.api_key.is_some() || self.api_key_env.is_some()),
            )
            .field("reuse_secret_from", &self.reuse_secret_from)
            .finish_non_exhaustive()
    }
}

/// Filter arguments for `om embodied cerebellum list`.
#[derive(Debug, Default, Args)]
pub struct CerebellumListArgs {
    /// Filter by wire protocol family.
    #[arg(long, value_enum)]
    pub protocol: Option<CliProtocol>,
    /// Filter by supported `ActionMode`.
    #[arg(long, value_enum)]
    pub mode: Option<CliActionMode>,
}

/// Subcommands under `om embodied body`.
#[derive(Debug, Subcommand)]
pub enum BodyCommand {
    /// List registered Bodies with live status and session state.
    List(BodyListArgs),
    /// Inspect one Body by ID.
    Get {
        /// Body ID.
        body_id: String,
    },
    /// Register or replace an external Body Adapter.
    Add(Box<BodyAddArgs>),
    /// Partially update an existing Body Adapter while preserving untouched fields.
    Patch(Box<BodyPatchArgs>),
    /// Capture an on-demand read-only perception & optional media snapshot (`<ns>.body.sense`).
    Sense(BodySenseArgs),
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

/// Filter arguments for `om embodied body list`.
#[derive(Debug, Default, Args)]
pub struct BodyListArgs {
    /// Filter by live connection status (`true` = online, `false` = offline).
    #[arg(long)]
    pub online: Option<bool>,
    /// Filter by session state machine phase.
    #[arg(long, value_enum)]
    pub state: Option<CliSessionState>,
    /// Filter by bound specialist `BotId`.
    #[arg(long)]
    pub bot: Option<String>,
}

/// Arguments for `om embodied body sense`.
#[derive(Debug, Args)]
pub struct BodySenseArgs {
    /// Target online Body ID.
    pub body_id: String,
    /// Capture fresh media frames and upload them into `/v1/blobs`.
    #[arg(long)]
    pub media: bool,
    /// Optional subset of Body media stream IDs to capture (repeatable).
    #[arg(long = "stream")]
    pub streams: Vec<String>,
    /// Optional directory to download captured media blobs into (requires `--media`).
    #[arg(long, requires = "media")]
    pub out: Option<PathBuf>,
}

/// Subcommands under `om embodied session`.
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// List Body sessions (with optional filters).
    List(SessionListArgs),
    /// Inspect one Body session in detail.
    Inspect {
        /// Body ID.
        body_id: String,
    },
    /// Export or follow black-box ticks from `SessionRecorder`.
    Trace(SessionTraceArgs),
    /// Forcefully detach a Body session from its bound Bot.
    Detach {
        /// Body ID.
        body_id: String,
        /// Optional detach audit reason.
        #[arg(long)]
        reason: Option<String>,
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

/// Filter arguments for `om embodied session list`.
#[derive(Debug, Default, Args)]
pub struct SessionListArgs {
    /// Filter by live connection status (`true` = online, `false` = offline).
    #[arg(long)]
    pub online: Option<bool>,
    /// Filter by session state machine phase.
    #[arg(long, value_enum)]
    pub state: Option<CliSessionState>,
    /// Filter by bound specialist `BotId`.
    #[arg(long)]
    pub bot: Option<String>,
}

/// Arguments for `om embodied session trace`.
#[derive(Debug, Args)]
pub struct SessionTraceArgs {
    /// Body ID.
    pub body_id: String,
    /// Maximum entries per fetch (default `50`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Optional exclusive lower bound `step_sequence` cursor.
    #[arg(long)]
    pub after: Option<u64>,
    /// Follow new trace ticks live until Ctrl-C.
    #[arg(long)]
    pub follow: bool,
    /// Polling cadence in milliseconds when `--follow` is active (default `1000`).
    #[arg(long, default_value_t = 1_000)]
    pub interval_ms: u64,
}

/// Wire protocol choice for CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliProtocol {
    /// `OpenRouter` Decisions API (`https://openrouter.ai/api/alpha/decisions`, multi-model gateway).
    OpenrouterDecisions,
    /// `TypeSafe` AI `SystemOne` direct API (`https://api.typesafe.ai/v1/systemone`).
    TypesafeSystemone,
    /// Google Gemini Decisions direct API (`https://generativelanguage.googleapis.com/v1beta/decisions`).
    GeminiDecisions,
    /// `OpenAI` Decisions direct API (`https://api.openai.com/v1/decisions`).
    OpenaiDecisions,
    /// Local / self-hosted DJev-serve / `NanoJev` evaluate API (`/api/evaluate`).
    DecisionEvaluate,
    /// OpenAI-compatible `/chat/completions` structured JSON.
    OpenaiChat,
    /// Remote VLA continuous action-chunk endpoint.
    ActionChunk,
    /// Canonical `CerebellumStepRequest` / `CerebellumStepResponse` pass-through.
    HttpCustom,
}

impl From<CliProtocol> for CerebellumProtocol {
    fn from(value: CliProtocol) -> Self {
        match value {
            CliProtocol::OpenrouterDecisions => Self::OpenRouterDecisions,
            CliProtocol::TypesafeSystemone => Self::TypeSafeSystemOne,
            CliProtocol::GeminiDecisions => Self::GeminiDecisions,
            CliProtocol::OpenaiDecisions => Self::OpenAiDecisions,
            CliProtocol::DecisionEvaluate => Self::DecisionEvaluate,
            CliProtocol::OpenaiChat => Self::OpenAiChat,
            CliProtocol::ActionChunk => Self::ActionChunk,
            CliProtocol::HttpCustom => Self::HttpCustom,
        }
    }
}

/// Action mode choice for CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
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

/// Session state choice for CLI list filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliSessionState {
    /// No specialist Bot currently holds a lease.
    Detached,
    /// Attached, awaiting explicit operator safety unlock.
    SafetyLocked,
    /// Attached and unlocked, no active directive.
    ReadyIdle,
    /// System-1 Cerebellum loop actively executing.
    CerebellumActive,
    /// System-2 Body domain tool currently running.
    BrainToolActive,
    /// Emergency hold engaged.
    EmergencyHold,
    /// Human takeover or operator stop active.
    PausedByHuman,
}

impl From<CliSessionState> for SessionState {
    fn from(value: CliSessionState) -> Self {
        match value {
            CliSessionState::Detached => Self::Detached,
            CliSessionState::SafetyLocked => Self::SafetyLocked,
            CliSessionState::ReadyIdle => Self::ReadyIdle,
            CliSessionState::CerebellumActive => Self::CerebellumActive,
            CliSessionState::BrainToolActive => Self::BrainToolActive,
            CliSessionState::EmergencyHold => Self::EmergencyHold,
            CliSessionState::PausedByHuman => Self::PausedByHuman,
        }
    }
}

/// Normalized reasoning effort choice for CLI flags.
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
    /// Optional remote HTTP(S) endpoint URL (uses canonical protocol default when omitted).
    #[arg(long)]
    pub url: Option<String>,
    /// Optional human display name.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional model identifier (required for `openrouter-decisions` and `openai-chat`).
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
    /// Endpoint tracks stateful `session_id` + `/reset`.
    #[arg(long)]
    pub stateful: bool,
    /// Optional per-request HTTP timeout (ms).
    #[arg(long)]
    pub timeout_ms: Option<u64>,
    /// Optional `max_tokens` for `openai-chat`.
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
    /// Repeatable extra provider-specific JSON parameters (`KEY=JSON_VALUE`).
    #[arg(long = "extra")]
    pub extra: Vec<String>,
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

/// Arguments for `om embodied cerebellum patch` (manual redacted `Debug`).
#[derive(Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct CerebellumPatchArgs {
    /// Existing Cerebellum identifier to patch.
    pub id: String,
    /// Switch remote wire protocol driver.
    #[arg(long, value_enum)]
    pub protocol: Option<CliProtocol>,
    /// Replace display name.
    #[arg(long, conflicts_with = "clear_name")]
    pub name: Option<String>,
    /// Clear display name.
    #[arg(long)]
    pub clear_name: bool,
    /// Replace remote HTTP(S) endpoint URL.
    #[arg(long)]
    pub url: Option<String>,
    /// Replace model identifier.
    #[arg(long, conflicts_with = "clear_model")]
    pub model: Option<String>,
    /// Clear model identifier.
    #[arg(long)]
    pub clear_model: bool,
    /// Replace supported action modes (repeatable).
    #[arg(long = "mode", value_enum)]
    pub modes: Vec<CliActionMode>,
    /// Toggle vision support (`true`/`false`).
    #[arg(long)]
    pub vision: Option<bool>,
    /// Replace action space ID.
    #[arg(long, conflicts_with = "clear_action_space_id")]
    pub action_space_id: Option<String>,
    /// Clear action space ID.
    #[arg(long)]
    pub clear_action_space_id: bool,
    /// Toggle stateful session tracking (`true`/`false`).
    #[arg(long)]
    pub stateful: Option<bool>,
    /// Replace HTTP timeout (ms).
    #[arg(long, conflicts_with = "clear_timeout_ms")]
    pub timeout_ms: Option<u64>,
    /// Clear custom HTTP timeout.
    #[arg(long)]
    pub clear_timeout_ms: bool,
    /// Replace `max_tokens`.
    #[arg(long, conflicts_with = "clear_max_tokens")]
    pub max_tokens: Option<u32>,
    /// Clear `max_tokens`.
    #[arg(long)]
    pub clear_max_tokens: bool,
    /// Replace normalized `reasoning_effort`.
    #[arg(long, value_enum, conflicts_with = "clear_reasoning_effort")]
    pub reasoning_effort: Option<CliReasoningEffort>,
    /// Clear `reasoning_effort`.
    #[arg(long)]
    pub clear_reasoning_effort: bool,
    /// Replace fallback Cerebellum ID.
    #[arg(long, conflicts_with = "clear_fallback")]
    pub fallback: Option<String>,
    /// Clear fallback Cerebellum ID.
    #[arg(long)]
    pub clear_fallback: bool,
    /// Replace remote API key in `EmbodiedVault`.
    #[arg(
        long,
        hide_env_values = true,
        conflicts_with = "api_key_env",
        conflicts_with = "clear_api_key"
    )]
    pub api_key: Option<String>,
    /// Read replacement API key from an environment variable.
    #[arg(long, conflicts_with = "api_key", conflicts_with = "clear_api_key")]
    pub api_key_env: Option<String>,
    /// Delete stored API key from `EmbodiedVault`.
    #[arg(long)]
    pub clear_api_key: bool,
    /// Replace custom auth header name.
    #[arg(long, conflicts_with = "clear_auth_header")]
    pub auth_header: Option<String>,
    /// Clear custom auth header name.
    #[arg(long)]
    pub clear_auth_header: bool,
    /// Repeatable extra JSON parameter upserts (`KEY=JSON_VALUE`).
    #[arg(long = "extra")]
    pub extra: Vec<String>,
    /// Repeatable extra parameter keys to delete (`KEY`).
    #[arg(long = "clear-extra")]
    pub clear_extra: Vec<String>,
    /// Promote this Cerebellum as global default for the specified `ActionMode`.
    #[arg(long, value_enum, conflicts_with = "clear_default_for_mode")]
    pub default_for_mode: Option<CliActionMode>,
    /// Clear this Cerebellum as global default for the specified `ActionMode`.
    #[arg(long, value_enum, conflicts_with = "default_for_mode")]
    pub clear_default_for_mode: Option<CliActionMode>,
}

impl fmt::Debug for CerebellumPatchArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumPatchArgs")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("url", &self.url)
            .field("model", &self.model)
            .field(
                "has_api_key",
                &(self.api_key.is_some() || self.api_key_env.is_some()),
            )
            .field("clear_api_key", &self.clear_api_key)
            .finish_non_exhaustive()
    }
}

/// Transport type choice for `om embodied body add` / `patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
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

/// Arguments for `om embodied body patch`.
#[derive(Debug, Args)]
pub struct BodyPatchArgs {
    /// Existing Body identifier to patch.
    pub body_id: String,
    /// Replace display name.
    #[arg(long, conflicts_with = "clear_name")]
    pub name: Option<String>,
    /// Clear display name.
    #[arg(long)]
    pub clear_name: bool,
    /// Replace transport driver (`reverse-ws`, `stdio`, `forward-ws`).
    #[arg(long, value_enum)]
    pub transport: Option<CliBodyTransport>,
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
    /// Replace default remote Cerebellum ID.
    #[arg(long, conflicts_with = "clear_cerebellum")]
    pub cerebellum: Option<String>,
    /// Clear default Cerebellum binding.
    #[arg(long)]
    pub clear_cerebellum: bool,
    /// Toggle explicit Brain-only mode (`true`/`false`).
    #[arg(long)]
    pub brain_only: Option<bool>,
    /// Toggle operator safety-unlock override (`true`/`false`).
    #[arg(long)]
    pub force_safety_unlock: Option<bool>,
    /// Replace max cadence cap (Hz).
    #[arg(long, conflicts_with = "clear_max_rate_hz")]
    pub max_rate_hz: Option<u32>,
    /// Clear max cadence cap override.
    #[arg(long)]
    pub clear_max_rate_hz: bool,
}

/// Executes a parsed [`EmbodiedCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: EmbodiedCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_cli_color_mode();
    let client = cli
        .target
        .build_client()
        .map_err(EmbodiedError::Transport)?;
    let namespace = cli
        .target
        .resolve_control_namespace(cli.namespace.as_deref(), EMBODIED_CONTROL_NAMESPACE);
    let handle = EmbodiedControlHandle::new(&client, namespace).map_err(map_gw)?;

    match cli.command {
        EmbodiedCommand::Status => {
            let report = handle.status().await.map_err(map_gw)?;
            print_or_render(&report, json_mode, || ui::render_status(&report, color))
        }
        EmbodiedCommand::Doctor => {
            let report = handle.test_config().await.map_err(map_gw)?;
            print_or_render(&report, json_mode, || ui::render_doctor(&report, color))
        }
        EmbodiedCommand::Events(args) => {
            run_events(&client, handle.namespace(), &args, json_mode, color).await
        }
        EmbodiedCommand::Watch(args) => run_watch(&client, &handle, &args, json_mode, color).await,
        EmbodiedCommand::Cerebellum { action } => {
            dispatch_cerebellum(&handle, action, json_mode, color).await
        }
        EmbodiedCommand::Body { action } => {
            dispatch_body(&client, &handle, action, json_mode, color).await
        }
        EmbodiedCommand::Session { action } => {
            dispatch_session(&handle, action, json_mode, color).await
        }
    }
}

async fn run_events(
    client: &OMachineClient,
    namespace: &str,
    args: &EventsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let pattern = format!("{namespace}.*");
    let mut stream = client
        .connect_signals(SignalFilter::custom([pattern.clone()]))
        .await
        .map_err(map_gw)?;

    if !json_mode {
        println!(
            "{}",
            muted(
                &format!("Subscribed to WS /v1/signal ({pattern}); press Ctrl-C to stop."),
                color,
            )
        );
    }
    if args.limit == Some(0) {
        stream.close().await;
        return Ok(());
    }

    let mut seen = 0usize;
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
                match frame_res.map_err(map_gw)? {
                    SignalServerFrame::Signal { signal: Signal::Custom(custom) } => {
                        if let Some(ref filter_body) = args.body
                            && !signal_matches_body(&custom.name, &custom.payload, filter_body)
                        {
                            continue;
                        }
                        if json_mode {
                            emit_json_line(&custom)?;
                        } else {
                            println!(
                                "{}",
                                ui::render_signal_event_line(
                                    custom.ts_ms,
                                    &custom.name,
                                    &custom.payload,
                                    color,
                                )
                            );
                        }
                        seen += 1;
                        if let Some(limit) = args.limit
                            && seen >= limit
                        {
                            stream.close().await;
                            break;
                        }
                    }
                    SignalServerFrame::Lagged { channel, skipped } if !json_mode => {
                        eprintln!(
                            "{} lagged on signal channel '{channel}' (skipped {skipped} events)",
                            warning_badge("LAGGED", color)
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn run_watch(
    client: &OMachineClient,
    handle: &EmbodiedControlHandle<'_, OMachineClient>,
    args: &WatchArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let pattern = format!("{}.*", handle.namespace());
    let mut stream = client
        .connect_signals(SignalFilter::custom([pattern]))
        .await
        .map_err(map_gw)?;

    let mut recent: VecDeque<String> = VecDeque::with_capacity(MAX_WATCH_RECENT_EVENTS);
    let period = Duration::from_secs(args.interval_secs.max(1));
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let is_tty = std::io::stdout().is_terminal();

    let render_once = |status: &crate::contract::EmbodiedStatusReport,
                       sessions: &SessionListResponse,
                       recent: &VecDeque<String>|
     -> Result<()> {
        if json_mode {
            emit_json_line(&serde_json::json!({
                "status": status,
                "sessions": sessions.sessions,
            }))?;
        } else {
            if is_tty {
                print!("\x1b[2J\x1b[H");
            }
            let recent_vec: Vec<String> = recent.iter().cloned().collect();
            println!(
                "{}",
                ui::render_watch_snapshot(status, sessions, &recent_vec, color)
            );
            let _ = std::io::stdout().flush();
        }
        Ok(())
    };

    loop {
        let status = handle.status().await.map_err(map_gw)?;
        let mut sessions = handle
            .session_list(&SessionListRequest::default())
            .await
            .map_err(map_gw)?;
        if let Some(ref target_body) = args.body {
            sessions.sessions.retain(|s| &s.body_id == target_body);
        }
        render_once(&status, &sessions, &recent)?;

        let should_exit = loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    stream.close().await;
                    break true;
                }
                _ = ticker.tick() => break false,
                maybe_frame = stream.recv() => {
                    let Some(frame_res) = maybe_frame else {
                        break true;
                    };
                    if let SignalServerFrame::Signal { signal: Signal::Custom(custom) } =
                        frame_res.map_err(map_gw)?
                    {
                        if let Some(ref filter_body) = args.body
                            && !signal_matches_body(&custom.name, &custom.payload, filter_body)
                        {
                            continue;
                        }
                        let line = ui::render_signal_event_line(
                            custom.ts_ms,
                            &custom.name,
                            &custom.payload,
                            color,
                        );
                        if recent.len() == MAX_WATCH_RECENT_EVENTS {
                            recent.pop_front();
                        }
                        recent.push_back(line);
                        break false;
                    }
                }
            }
        };
        if should_exit {
            break;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn dispatch_cerebellum(
    handle: &EmbodiedControlHandle<'_, OMachineClient>,
    action: CerebellumCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        CerebellumCommand::Catalog => {
            let catalog = handle.cerebellum_catalog().await.map_err(map_gw)?;
            print_or_render(&catalog, json_mode, || {
                ui::render_cerebellum_catalog(&catalog, color)
            })
        }
        CerebellumCommand::Models(args) => {
            let resp = handle
                .cerebellum_discover_models(&CerebellumDiscoverModelsRequest {
                    protocol: args.protocol.into(),
                    endpoint: args.url,
                    query: args.query,
                    vision_only: args.vision,
                    free_only: args.free,
                    refresh: args.refresh,
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                ui::render_discovered_models(&resp, color)
            })
        }
        CerebellumCommand::List(args) => {
            let list = handle
                .cerebellum_list(&CerebellumListRequest {
                    protocol: args.protocol.map(Into::into),
                    action_mode: args.mode.map(Into::into),
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&list, json_mode, || {
                ui::render_cerebellum_list(&list, color)
            })
        }
        CerebellumCommand::Get { id } => {
            let item = handle.cerebellum_get(&id).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || {
                ui::render_cerebellum_detail(&item, color)
            })
        }
        CerebellumCommand::Add(args) => {
            let resolved_api_key =
                resolve_optional_api_key(args.api_key, args.api_key_env.as_deref())?;
            let extra = parse_extra_map(&args.extra)?;
            let req = CerebellumUpsertRequest {
                id: args.id,
                display_name: args.name,
                protocol: args.protocol.into(),
                endpoint: args.url,
                model: args.model,
                supported_action_modes: args.modes.into_iter().map(Into::into).collect(),
                supports_vision: args.vision,
                action_space_id: args.action_space_id,
                stateful_session: args.stateful,
                timeout_ms: args.timeout_ms,
                max_tokens: args.max_tokens,
                reasoning_effort: args.reasoning_effort.map(Into::into),
                fallback_id: args.fallback,
                api_key: resolved_api_key,
                clear_api_key: false,
                auth_header_name: args.auth_header,
                extra,
                set_default_for_mode: args.default_for_mode.map(Into::into),
            };
            let item = handle.cerebellum_upsert(&req).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || {
                ui::render_cerebellum_detail(&item, color)
            })
        }
        CerebellumCommand::Patch(args) => {
            let resolved_api_key =
                resolve_optional_api_key(args.api_key, args.api_key_env.as_deref())?;
            let mut extra = BTreeMap::new();
            for entry in &args.extra {
                let (k, v) = parse_extra_kv(entry)?;
                extra.insert(k, Some(v));
            }
            for key in args.clear_extra {
                let trimmed = key.trim();
                if trimmed.is_empty() {
                    return Err(EmbodiedError::InvalidArgument(
                        "--clear-extra key cannot be empty".to_owned(),
                    ));
                }
                extra.insert(trimmed.to_owned(), None);
            }
            let modes = args.modes;
            let supported_action_modes =
                (!modes.is_empty()).then(|| modes.into_iter().map(Into::into).collect());
            let req = CerebellumPatchRequest {
                id: args.id,
                protocol: args.protocol.map(Into::into),
                display_name: field_patch_opt(args.name, args.clear_name),
                endpoint: args.url,
                model: field_patch_opt(args.model, args.clear_model),
                supported_action_modes,
                supports_vision: args.vision,
                action_space_id: field_patch_opt(args.action_space_id, args.clear_action_space_id),
                stateful_session: args.stateful,
                timeout_ms: field_patch_opt(args.timeout_ms, args.clear_timeout_ms),
                max_tokens: field_patch_opt(args.max_tokens, args.clear_max_tokens),
                reasoning_effort: field_patch_opt(
                    args.reasoning_effort.map(Into::into),
                    args.clear_reasoning_effort,
                ),
                fallback_id: field_patch_opt(args.fallback, args.clear_fallback),
                api_key: resolved_api_key,
                clear_api_key: args.clear_api_key,
                auth_header_name: field_patch_opt(args.auth_header, args.clear_auth_header),
                extra,
                set_default_for_mode: args.default_for_mode.map(Into::into),
                clear_default_for_mode: args.clear_default_for_mode.map(Into::into),
            };
            let item = handle.cerebellum_patch(&req).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || {
                ui::render_cerebellum_detail(&item, color)
            })
        }
        CerebellumCommand::Remove { id } => {
            let resp = handle.cerebellum_remove(&id).await.map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                if resp.removed {
                    format!("Removed cerebellum '{}'.", resp.id)
                } else {
                    format!("Cerebellum '{}' was not registered.", resp.id)
                }
            })
        }
        CerebellumCommand::Test(args) => {
            let report = if args.draft {
                let protocol = args.protocol.ok_or_else(|| {
                    EmbodiedError::InvalidArgument(
                        "--protocol is required when probing with --draft".to_owned(),
                    )
                })?;
                let resolved_api_key =
                    resolve_optional_api_key(args.api_key, args.api_key_env.as_deref())?;
                let extra = parse_extra_map(&args.extra)?;
                let draft = CerebellumDraftSpec {
                    protocol: protocol.into(),
                    endpoint: args.url,
                    model: args.model,
                    supported_action_modes: args.modes.into_iter().map(Into::into).collect(),
                    supports_vision: args.vision,
                    action_space_id: args.action_space_id,
                    stateful_session: args.stateful,
                    timeout_ms: args.timeout_ms,
                    max_tokens: args.max_tokens,
                    reasoning_effort: args.reasoning_effort.map(Into::into),
                    api_key: resolved_api_key,
                    reuse_secret_from_id: args.reuse_secret_from,
                    auth_header_name: args.auth_header,
                    extra,
                };
                handle.cerebellum_test_draft(&draft).await.map_err(map_gw)?
            } else {
                let id = args.id.ok_or_else(|| {
                    EmbodiedError::InvalidArgument(
                        "specify <id> or pass --draft --protocol <protocol>".to_owned(),
                    )
                })?;
                handle.cerebellum_test(&id).await.map_err(map_gw)?
            };
            print_or_render(&report, json_mode, || {
                ui::render_cerebellum_test(&report, color)
            })
        }
    }
}

fn resolve_optional_api_key(
    api_key: Option<String>,
    api_key_env: Option<&str>,
) -> Result<Option<String>> {
    if let Some(var_name) = api_key_env {
        Ok(Some(read_env_secret(var_name)?))
    } else {
        Ok(api_key)
    }
}

fn parse_extra_map(entries: &[String]) -> Result<serde_json::Map<String, Value>> {
    let mut extra = serde_json::Map::new();
    for entry in entries {
        let (k, v) = parse_extra_kv(entry)?;
        extra.insert(k, v);
    }
    Ok(extra)
}

#[allow(clippy::too_many_lines)]
async fn dispatch_body(
    client: &OMachineClient,
    handle: &EmbodiedControlHandle<'_, OMachineClient>,
    action: BodyCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        BodyCommand::List(args) => {
            let bot_id = args.bot.map(BotId::try_from).transpose().map_err(|err| {
                EmbodiedError::InvalidArgument(format!("invalid --bot id: {err}"))
            })?;
            let list = handle
                .body_list(&BodyListRequest {
                    online: args.online,
                    state: args.state.map(Into::into),
                    bot_id,
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&list, json_mode, || ui::render_body_list(&list, color))
        }
        BodyCommand::Get { body_id } => {
            let item = handle.body_get(&body_id).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::Add(args) => {
            let transport =
                build_transport(args.transport, args.command, args.args, args.cwd, args.url)?;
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
            let item = handle.body_upsert(&req).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::Patch(args) => {
            let transport = match args.transport {
                Some(kind) => Some(build_transport(
                    kind,
                    args.command,
                    args.args,
                    args.cwd,
                    args.url,
                )?),
                None => None,
            };
            let req = BodyPatchRequest {
                body_id: args.body_id,
                display_name: field_patch_opt(args.name, args.clear_name),
                transport,
                default_cerebellum_id: field_patch_opt(args.cerebellum, args.clear_cerebellum),
                cerebellum_disabled: args.brain_only,
                force_require_safety_unlock: args.force_safety_unlock,
                hysteresis_override: FieldPatch::Unchanged,
                max_rate_hz_override: field_patch_opt(args.max_rate_hz, args.clear_max_rate_hz),
            };
            let item = handle.body_patch(&req).await.map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::Sense(args) => {
            let resp = handle
                .body_sense(&BodySenseRpcRequest {
                    body_id: args.body_id,
                    include_media: args.media,
                    stream_ids: args.streams,
                })
                .await
                .map_err(map_gw)?;
            let mut saved_files: Vec<(String, String)> = Vec::new();
            if let Some(out_dir) = args.out
                && !resp.frames.is_empty()
            {
                tokio::fs::create_dir_all(&out_dir).await.map_err(|err| {
                    EmbodiedError::Internal(format!(
                        "create output dir '{}' failed: {err}",
                        out_dir.display()
                    ))
                })?;
                for frame in &resp.frames {
                    let blob = client
                        .blobs()
                        .download(&frame.blob_id)
                        .await
                        .map_err(map_gw)?;
                    let filename = format!(
                        "{}_{}.{}",
                        sanitize_filename_segment(&frame.stream_id),
                        sanitize_filename_segment(&frame.frame_id),
                        mime_extension(&frame.mime)
                    );
                    let path = out_dir.join(filename);
                    tokio::fs::write(&path, &blob.bytes).await.map_err(|err| {
                        EmbodiedError::Internal(format!("write '{}' failed: {err}", path.display()))
                    })?;
                    saved_files.push((frame.frame_id.clone(), path.display().to_string()));
                }
            }
            print_or_render(&resp, json_mode, || {
                ui::render_body_sense(&resp, &saved_files, color)
            })
        }
        BodyCommand::Remove { body_id } => {
            let resp = handle.body_remove(&body_id).await.map_err(map_gw)?;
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
            let item = handle
                .body_bind_cerebellum(&BodyBindCerebellumRequest {
                    body_id,
                    cerebellum_id: cereb,
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&item, json_mode, || ui::render_body_detail(&item, color))
        }
        BodyCommand::TokenCreate { body_id } => {
            let resp = handle.body_token_create(&body_id).await.map_err(map_gw)?;
            print_or_render(&resp, json_mode, || ui::render_body_token(&resp, color))
        }
        BodyCommand::TokenRevoke { body_id } => {
            let resp = handle.body_token_revoke(&body_id).await.map_err(map_gw)?;
            print_or_render(&resp, json_mode, || {
                if resp.removed {
                    format!("Revoked Bearer token for body '{}'.", resp.id)
                } else {
                    format!("No active token found for body '{}'.", resp.id)
                }
            })
        }
        BodyCommand::Unlock { body_id, reason } => {
            let snap = handle
                .body_unlock(&BodySafetyLockRequest { body_id, reason })
                .await
                .map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
        BodyCommand::Lock { body_id, reason } => {
            let snap = handle
                .body_lock(&BodySafetyLockRequest { body_id, reason })
                .await
                .map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn dispatch_session(
    handle: &EmbodiedControlHandle<'_, OMachineClient>,
    action: SessionCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        SessionCommand::List(args) => {
            let bot_id = args.bot.map(BotId::try_from).transpose().map_err(|err| {
                EmbodiedError::InvalidArgument(format!("invalid --bot id: {err}"))
            })?;
            let list = handle
                .session_list(&SessionListRequest {
                    online: args.online,
                    state: args.state.map(Into::into),
                    bot_id,
                })
                .await
                .map_err(map_gw)?;
            print_or_render(&list, json_mode, || ui::render_session_list(&list, color))
        }
        SessionCommand::Inspect { body_id } => {
            let snap = handle.session_inspect(&body_id).await.map_err(map_gw)?;
            print_or_render(&snap, json_mode, || ui::render_session_detail(&snap, color))
        }
        SessionCommand::Trace(args) => {
            if !args.follow {
                let trace = handle
                    .session_trace(&SessionTraceRequest {
                        body_id: args.body_id,
                        limit: Some(args.limit),
                        after_step_sequence: args.after,
                    })
                    .await
                    .map_err(map_gw)?;
                return print_or_render(&trace, json_mode, || {
                    ui::render_session_trace(&trace, color)
                });
            }

            let mut cursor = args.after;
            let poll = Duration::from_millis(args.interval_ms.clamp(100, 10_000));
            let mut printed_any = false;
            loop {
                let trace = handle
                    .session_trace(&SessionTraceRequest {
                        body_id: args.body_id.clone(),
                        limit: Some(args.limit),
                        after_step_sequence: cursor,
                    })
                    .await
                    .map_err(map_gw)?;
                if !trace.entries.is_empty() {
                    if json_mode {
                        for entry in &trace.entries {
                            emit_json_line(entry)?;
                        }
                    } else {
                        println!("{}", ui::render_session_trace(&trace, color));
                    }
                    printed_any = true;
                } else if !printed_any && !json_mode {
                    println!(
                        "{}",
                        muted(
                            &format!("Following trace for '{}' (Ctrl-C to stop)...", args.body_id),
                            color,
                        )
                    );
                    printed_any = true;
                }
                cursor = next_trace_follow_cursor(cursor, &trace);
                if trace.has_more && !trace.entries.is_empty() {
                    continue;
                }
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => break,
                    () = tokio::time::sleep(poll) => {}
                }
            }
            Ok(())
        }
        SessionCommand::Detach { body_id, reason } => {
            let snap = handle
                .session_detach(&SessionDetachRequest { body_id, reason })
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
            let resp = handle
                .session_emergency_stop(&SessionEmergencyStopRequest {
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

fn build_transport(
    kind: CliBodyTransport,
    command: Option<String>,
    args: Vec<String>,
    cwd: Option<String>,
    url: Option<String>,
) -> Result<BodyTransportSpec> {
    match kind {
        CliBodyTransport::ReverseWs => Ok(BodyTransportSpec::ReverseWs),
        CliBodyTransport::Stdio => {
            let command = command.ok_or_else(|| {
                EmbodiedError::InvalidArgument(
                    "--command is required when --transport stdio".to_owned(),
                )
            })?;
            Ok(BodyTransportSpec::Stdio {
                command,
                args,
                cwd,
                env: BTreeMap::new(),
            })
        }
        CliBodyTransport::ForwardWs => {
            let url = url.ok_or_else(|| {
                EmbodiedError::InvalidArgument(
                    "--url is required when --transport forward-ws".to_owned(),
                )
            })?;
            Ok(BodyTransportSpec::ForwardWs { url })
        }
    }
}

fn field_patch_opt<T>(value: Option<T>, clear: bool) -> FieldPatch<T> {
    if clear {
        FieldPatch::Clear
    } else if let Some(v) = value {
        FieldPatch::Set(v)
    } else {
        FieldPatch::Unchanged
    }
}

fn parse_extra_kv(raw: &str) -> Result<(String, Value)> {
    let Some((k, v)) = raw.split_once('=') else {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid --extra '{raw}': expected KEY=JSON_VALUE"
        )));
    };
    let key = k.trim();
    if key.is_empty() {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid --extra '{raw}': key cannot be empty"
        )));
    }
    let val = serde_json::from_str::<Value>(v.trim())
        .unwrap_or_else(|_| Value::String(v.trim().to_owned()));
    Ok((key.to_owned(), val))
}

fn signal_matches_body(name: &str, payload: &Value, body_id: &str) -> bool {
    if payload.get("body_id").and_then(Value::as_str) == Some(body_id) {
        return true;
    }
    name.ends_with(".registry.changed")
        && payload.get("entity").and_then(Value::as_str) == Some("body")
        && payload.get("id").and_then(Value::as_str) == Some(body_id)
}

fn sanitize_filename_segment(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "frame".to_owned()
    } else {
        clean
    }
}

fn mime_extension(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "application/octet-stream" => "bin",
        _ => "dat",
    }
}

fn emit_json_line<T: Serialize>(value: &T) -> Result<()> {
    let line = serde_json::to_string(value)
        .map_err(|err| EmbodiedError::Internal(format!("serialize JSON line failed: {err}")))?;
    println!("{line}");
    let _ = std::io::stdout().flush();
    Ok(())
}

fn print_or_render<T: Serialize>(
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

/// Computes the next `after_step_sequence` cursor for `om embodied session trace --follow`.
///
/// Advances strictly to the last returned entry's `step_sequence` (never jumping ahead to
/// `latest_step_sequence` when `has_more == true`) so bounded pages never drop intermediate ticks.
#[must_use]
pub fn next_trace_follow_cursor(
    current: Option<u64>,
    trace: &crate::contract::SessionTraceResponse,
) -> Option<u64> {
    if let Some(last) = trace.entries.last() {
        return Some(last.step_sequence.max(current.unwrap_or(0)));
    }
    if current.is_none() && trace.latest_step_sequence > 0 {
        return Some(trace.latest_step_sequence);
    }
    current
}

#[allow(clippy::needless_pass_by_value)]
fn map_gw(err: sdk::GatewayError) -> EmbodiedError {
    EmbodiedError::Transport(err.to_string())
}
