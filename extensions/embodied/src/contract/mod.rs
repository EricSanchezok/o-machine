// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts, constants, validators, untrusted-telemetry sanitizers, Control
//! Plane RPC/Signal DTOs (`rpc`), and declarative JSON Schemas (`schema`) for `om-ext-embodied`,
//! shared identically across `oms-ext-embodied` (`host`), `om-embodied` (`client`), and
//! lightweight sibling extensions (`ext-client`).

pub mod rpc;
pub mod schema;

use std::collections::BTreeMap;
use std::fmt;

use proto::capability::{CapabilitySpec, is_valid_group_name, sanitize_group_segment};
use proto::event::Priority;
use proto::{BotId, Map, ReasoningEffort, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use rpc::*;
pub use schema::{control_service_spec, signal_specs};

/// Canonical extension identifier declared in `extension.toml`.
pub const EMBODIED_EXTENSION_ID: &str = "embodied";
/// Canonical Control Plane namespace registered on `WS /v1/extension`.
pub const EMBODIED_CONTROL_NAMESPACE: &str = "embodied";
/// Default raw Capability Group name for the base 6 Bot tools (`ext_embodied_body__*`).
pub const DEFAULT_EMBODIED_GROUP: &str = "body";
/// Wire protocol version for external Body Adapters (`om-body/0-beta`).
pub const BODY_PROTOCOL_VERSION: &str = "om-body/0-beta";
/// `BeforeInfer` hook identifier injecting compact bound-body telemetry into `Zone 3A`.
pub const HOOK_EMBODIED_STATE: &str = "embodied_state";
/// Extension-namespaced `Bot.labels` coordinate key (`ext:embodied:body`) binding a specialist
/// `Bot` to a default/active `Body` ID for zero-RTT tool resolution and `BotStore::query` discovery.
pub const LABEL_EMBODIED_BODY: &str = "ext:embodied:body";
/// Default `BeforeInfer` hook timeout in milliseconds.
pub const DEFAULT_BEFORE_INFER_TIMEOUT_MS: u64 = 100;
/// Hard UTF-8 byte ceiling on `BeforeInfer` `Zone 3A` injection (`2 KiB`).
pub const MAX_BEFORE_INFER_BYTES: usize = 2_048;
/// Maximum UTF-8 byte length for a single untrusted Body free-text field.
pub const MAX_UNTRUSTED_TEXT_BYTES: usize = 1_024;
/// Maximum byte length of a single binary `OMBF` media frame payload (`16 MiB`).
pub const MAX_MEDIA_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Maximum length of Body and Cerebellum identifiers.
pub const MAX_IDENTIFIER_LEN: usize = 64;

/// Base Bot capability tool names (mounted under `DEFAULT_EMBODIED_GROUP`).
pub const TOOL_LIST_BODIES: &str = "list_bodies";
/// Attach current Bot as the exclusive writer of a Body.
pub const TOOL_ATTACH: &str = "attach";
/// Stop Cerebellum and release a Body lease.
pub const TOOL_DETACH: &str = "detach";
/// Publish or atomically update a `Directive` card and activate the Cerebellum loop.
pub const TOOL_SET_DIRECTIVE: &str = "set_directive";
/// Halt Cerebellum and Body actuation while retaining the Body lease.
pub const TOOL_STOP: &str = "stop";
/// Pull an atomic `body.sense` snapshot (optionally capturing media frames as `Part::Blob`).
pub const TOOL_OBSERVE: &str = "observe";

/// Control Plane RPC action names under `"embodied.*"`.
pub const CONTROL_STATUS: &str = "status";
/// Validate current declarative runtime configuration.
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// List registered remote Cerebellums.
pub const CONTROL_CEREBELLUM_LIST: &str = "cerebellum.list";
/// Inspect one remote Cerebellum by ID.
pub const CONTROL_CEREBELLUM_GET: &str = "cerebellum.get";
/// Create or update a named remote Cerebellum.
pub const CONTROL_CEREBELLUM_UPSERT: &str = "cerebellum.upsert";
/// Partially update a named remote Cerebellum while preserving omitted fields.
pub const CONTROL_CEREBELLUM_PATCH: &str = "cerebellum.patch";
/// Remove a named remote Cerebellum.
pub const CONTROL_CEREBELLUM_REMOVE: &str = "cerebellum.remove";
/// Probe connectivity to a named remote Cerebellum.
pub const CONTROL_CEREBELLUM_TEST: &str = "cerebellum.test";
/// List registered and/or live connected Bodies.
pub const CONTROL_BODY_LIST: &str = "body.list";
/// Inspect one Body by ID.
pub const CONTROL_BODY_GET: &str = "body.get";
/// Create or update a Body registry entry.
pub const CONTROL_BODY_UPSERT: &str = "body.upsert";
/// Partially update a Body registry entry while preserving omitted fields.
pub const CONTROL_BODY_PATCH: &str = "body.patch";
/// Remove a Body registry entry (disconnects and unregisters its dynamic tools).
pub const CONTROL_BODY_REMOVE: &str = "body.remove";
/// Bind or clear a Body's default remote Cerebellum (`null` = Brain-only `none` mode).
pub const CONTROL_BODY_BIND_CEREBELLUM: &str = "body.bind_cerebellum";
/// Mint a fresh Bearer token for a Reverse-WS Body (returned once; stored hashed).
pub const CONTROL_BODY_TOKEN_CREATE: &str = "body.token_create";
/// Revoke a Body's active Bearer token and drop any live Reverse-WS session.
pub const CONTROL_BODY_TOKEN_REVOKE: &str = "body.token_revoke";
/// Explicitly unlock a Body's safety lock (`SafetyLocked -> ReadyIdle`).
pub const CONTROL_BODY_UNLOCK: &str = "body.unlock";
/// Explicitly lock a Body's safety lock (`ReadyIdle/Active -> SafetyLocked`).
pub const CONTROL_BODY_LOCK: &str = "body.lock";
/// Pull an atomic perception snapshot (and optional `/v1/blobs` visual frames for `blob.presign`).
pub const CONTROL_BODY_SENSE: &str = "body.sense";
/// List all active Body sessions and their state machine phases.
pub const CONTROL_SESSION_LIST: &str = "session.list";
/// Inspect one Body session's full live state, active Directive, and recent perception summary.
pub const CONTROL_SESSION_INSPECT: &str = "session.inspect";
/// Export recent bounded black-box trace ticks from `SessionRecorder`.
pub const CONTROL_SESSION_TRACE: &str = "session.trace";
/// Forcefully detach a Body session from its bound Bot.
pub const CONTROL_SESSION_DETACH: &str = "session.detach";
/// Trigger operator emergency stop (`PausedByHuman` + `body.control(EmergencyHold)`).
pub const CONTROL_SESSION_EMERGENCY_STOP: &str = "session.emergency_stop";

/// Relative `SignalBus` event suffixes combined with the active instance prefix via [`signal_name`].
pub const SIGNAL_SUFFIX_BODY_ONLINE: &str = "body.online";
/// Relative suffix emitted when a Body disconnects.
pub const SIGNAL_SUFFIX_BODY_OFFLINE: &str = "body.offline";
/// Relative suffix emitted on session lifecycle, directive, lease, or takeover transitions.
pub const SIGNAL_SUFFIX_SESSION_CHANGED: &str = "session.changed";
/// Relative suffix emitted when `EscalationGate` dispatches an escalation to a Bot.
pub const SIGNAL_SUFFIX_SESSION_ESCALATED: &str = "session.escalated";
/// Relative suffix emitted when a Body, escalation, or operator triggers emergency hold / pause.
pub const SIGNAL_SUFFIX_SESSION_EMERGENCY: &str = "session.emergency";
/// Relative suffix emitted when a Body session's safety lock state changes.
pub const SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED: &str = "session.safety_lock_changed";
/// Relative suffix emitted when a Cerebellum or Body registry record changes.
pub const SIGNAL_SUFFIX_REGISTRY_CHANGED: &str = "registry.changed";

/// Default-namespace `SignalBus` event names emitted under `signal_emit = ["embodied"]`.
pub const SIGNAL_BODY_ONLINE: &str = "embodied.body.online";
/// Default-namespace signal emitted when a Body disconnects.
pub const SIGNAL_BODY_OFFLINE: &str = "embodied.body.offline";
/// Default-namespace signal emitted on session lifecycle, directive, lease, or takeover transitions.
pub const SIGNAL_SESSION_CHANGED: &str = "embodied.session.changed";
/// Default-namespace signal emitted when `EscalationGate` dispatches an escalation to a Bot.
pub const SIGNAL_SESSION_ESCALATED: &str = "embodied.session.escalated";
/// Default-namespace signal emitted when a Body, escalation, or operator triggers emergency hold.
pub const SIGNAL_SESSION_EMERGENCY: &str = "embodied.session.emergency";
/// Default-namespace signal emitted when a Body session's safety lock state changes.
pub const SIGNAL_SESSION_SAFETY_LOCK_CHANGED: &str = "embodied.session.safety_lock_changed";
/// Default-namespace signal emitted when a Cerebellum or Body registry record changes.
pub const SIGNAL_REGISTRY_CHANGED: &str = "embodied.registry.changed";

/// Builds the full custom `SignalBus` event name (`"<namespace>.<suffix>"`) for an embodied node.
#[inline]
#[must_use]
pub fn signal_name(namespace: &str, suffix: &str) -> String {
    format!("{namespace}.{suffix}")
}

/// Declarative `[config]` keys matching `extensions/embodied/extension.toml`.
pub const CONFIG_KEY_WS_LISTEN_ADDR: &str = "ws_listen_addr";
/// Disconnect grace window (seconds) before unregistering a Body's dynamic `CapabilityGroup`.
pub const CONFIG_KEY_DISCONNECT_GRACE_SECS: &str = "disconnect_grace_secs";
/// Default max negotiated perception/control cadence (Hz).
pub const CONFIG_KEY_DEFAULT_MAX_RATE_HZ: &str = "default_max_rate_hz";
/// Default per-step Cerebellum HTTP timeout (ms).
pub const CONFIG_KEY_DEFAULT_CEREBELLUM_TIMEOUT_MS: &str = "default_cerebellum_timeout_ms";
/// Default discrete hysteresis switch margin (`0.0..=1.0`).
pub const CONFIG_KEY_DEFAULT_SWITCH_MARGIN: &str = "default_switch_margin";
/// Default discrete hysteresis minimum commit window (ms).
pub const CONFIG_KEY_DEFAULT_MIN_COMMIT_MS: &str = "default_min_commit_ms";
/// Consecutive ticks required to confirm non-urgent Cerebellum escalation.
pub const CONFIG_KEY_ESCALATION_CONFIRM_TICKS: &str = "escalation_confirm_ticks";
/// Cooldown seconds between repeated escalations for the same `(body_id, code)`.
pub const CONFIG_KEY_ESCALATION_COOLDOWN_SECS: &str = "escalation_cooldown_secs";
/// Top-1 probability floor triggering Gate-2 low-confidence escalation.
pub const CONFIG_KEY_ESCALATION_MIN_CONFIDENCE: &str = "escalation_min_confidence";
/// Normalized Shannon entropy ceiling triggering Gate-2 high-entropy escalation.
pub const CONFIG_KEY_ESCALATION_MAX_ENTROPY: &str = "escalation_max_entropy";
/// Consecutive Cerebellum failures before tripping circuit breaker / failing over.
pub const CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD: &str = "circuit_breaker_threshold";
/// Maximum dynamic domain tools mounted per Body.
pub const CONFIG_KEY_MAX_TOOLS_PER_BODY: &str = "max_tools_per_body";
/// Maximum black-box ticks retained per Body session in `SessionRecorder`.
pub const CONFIG_KEY_TRACE_RING_CAPACITY: &str = "trace_ring_capacity";
/// Operator-level override forcing `require_safety_unlock = true` for all Bodies.
pub const CONFIG_KEY_FORCE_REQUIRE_SAFETY_UNLOCK: &str = "force_require_safety_unlock";

/// `StateStore` relative key prefixes (transparently scoped to `ext:embodied:*` by `oms`).
pub const STATE_PREFIX_CEREBELLUM: &str = "cerebellum:";
/// `StateStore` relative key prefix for persisted Body registry records.
pub const STATE_PREFIX_BODY: &str = "body:";
/// `StateStore` relative key prefix for persisted interrupted-work records (`work:<body_id>`).
pub const STATE_PREFIX_WORK: &str = "work:";
/// Default maximum raw byte size for a Body domain-tool blob attachment (`2 MiB`).
pub const DEFAULT_TOOL_BLOB_INPUT_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Hard ceiling on per-tool declared blob attachment size (`8 MiB`).
pub const MAX_TOOL_BLOB_INPUT_BYTES: u64 = 8 * 1024 * 1024;
/// Hard ceiling on serialized JSON Schema byte size inside `body.handshake` (`64 KiB`).
pub const MAX_HANDSHAKE_SCHEMA_BYTES: usize = 64 * 1024;
/// `StateStore` relative key prefix for mode-level default Cerebellum bindings.
pub const STATE_PREFIX_MODE_DEFAULT: &str = "mode_default:";

/// Result alias using [`EmbodiedError`].
pub type Result<T> = std::result::Result<T, EmbodiedError>;

/// Structured domain error for `om-ext-embodied`.
#[derive(Debug, Error)]
pub enum EmbodiedError {
    /// Invalid request parameter, schema violation, or identifier syntax error.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Referenced Body, Cerebellum, or Session was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// State conflict such as Body already leased by another Bot or invalid state transition.
    #[error("conflict: {0}")]
    Conflict(String),
    /// Caller lacks permission (e.g. non-Bot invoking Bot-only tool, invalid Body token).
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Body safety lock is engaged (`SafetyLocked`) and requires explicit operator `unlock`.
    #[error("safety locked: {0}")]
    SafetyLocked(String),
    /// Cerebellum and Body contracts are incompatible (`action_mode`, vision, or `action_space_id`).
    #[error("incompatible: {0}")]
    Incompatible(String),
    /// Remote Body or Cerebellum is offline or temporarily unavailable.
    #[error("temporarily unavailable: {0}")]
    TemporarilyUnavailable(String),
    /// Operation timed out waiting on remote Body or Cerebellum.
    #[error("timeout: {0}")]
    Timeout(String),
    /// Operation was cooperatively cancelled via `CancelToken`.
    #[error("cancelled")]
    Cancelled,
    /// Quota or payload size limit exceeded.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// Encrypted vault or master key failure.
    #[error("vault error: {0}")]
    Vault(String),
    /// Network, WebSocket, subprocess, or gateway transport error.
    #[error("transport error: {0}")]
    Transport(String),
    /// Local filesystem I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Internal runtime error.
    #[error("internal error: {0}")]
    Internal(String),
}

impl EmbodiedError {
    /// Stable `snake_case` machine error code surfaced over Control Plane and Capability Upcalls.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Unauthorized(_) => "unauthorized",
            Self::SafetyLocked(_) => "safety_locked",
            Self::Incompatible(_) => "incompatible",
            Self::TemporarilyUnavailable(_) => "temporarily_unavailable",
            Self::Timeout(_) => "timeout",
            Self::Cancelled => "cancelled",
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::Vault(_) => "vault_error",
            Self::Transport(_) => "transport_error",
            Self::Io(_) => "io_error",
            Self::Internal(_) => "internal_error",
        }
    }
}

#[cfg(feature = "host")]
impl From<EmbodiedError> for sdk::ExtensionHandlerError {
    fn from(err: EmbodiedError) -> Self {
        Self::new(err.code(), err.to_string())
    }
}

// ---------------------------------------------------------------------------
// Cerebellum Policy Interface DTOs
// ---------------------------------------------------------------------------

/// Action representation mode supported by a Body and/or remote Cerebellum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionMode {
    /// Selects from Body-provided discrete options (+ optional `decision_axes`).
    DiscreteChoice,
    /// Emits a structured JSON command matching Body-provided options or schema.
    StructuredCommand,
    /// Emits a continuous trajectory chunk (`horizon × dims`) for local S0 execution.
    ActionChunk,
}

impl ActionMode {
    /// Stable lowercase wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DiscreteChoice => "discrete_choice",
            Self::StructuredCommand => "structured_command",
            Self::ActionChunk => "action_chunk",
        }
    }
}

impl fmt::Display for ActionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire protocol spoken by a registered remote Cerebellum endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CerebellumProtocol {
    /// `TypeSafe` AI `SystemOne` (`POST /v1/systemone`), `OpenRouter` Decisions, or self-hosted
    /// `DJev-serve` / `NanoJev` (`POST /api/evaluate`) parallel choice evaluation.
    DjevEvaluate,
    /// OpenAI-compatible `/chat/completions` endpoint with strict JSON output.
    OpenAiChat,
    /// Remote VLA action-chunking server (`POST /step` + optional `POST /reset`).
    ActionChunk,
    /// Canonical `CerebellumStepRequest` / `CerebellumStepResponse` JSON pass-through endpoint.
    HttpCustom,
}

impl CerebellumProtocol {
    /// Stable lowercase wire label matching serde representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DjevEvaluate => "djev_evaluate",
            Self::OpenAiChat => "open_ai_chat",
            Self::ActionChunk => "action_chunk",
            Self::HttpCustom => "http_custom",
        }
    }
}

impl fmt::Display for CerebellumProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Escalation urgency mapped 1:1 onto O-Machine `bot.talk` `Priority`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EscalationUrgency {
    /// Standard asynchronous notification (`Priority::Normal`).
    #[default]
    Normal,
    /// High-priority wakeup (`Priority::High`).
    High,
    /// Single-step preemptive emergency wakeup (`Priority::Urgent`).
    Urgent,
}

impl EscalationUrgency {
    /// Converts into O-Machine kernel [`Priority`].
    #[must_use]
    pub const fn to_priority(self) -> Priority {
        match self {
            Self::Normal => Priority::Normal,
            Self::High => Priority::High,
            Self::Urgent => Priority::Urgent,
        }
    }

    /// Stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

impl fmt::Display for EscalationUrgency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted remote Cerebellum specification stored in `StateStore` (`cerebellum:<id>`).
///
/// Never holds plaintext credentials; secrets live exclusively in `EmbodiedVault` referenced by
/// [`Self::auth_secret_ref`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumSpec {
    /// Unique identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`).
    pub id: String,
    /// Human-readable display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Wire protocol driver used to invoke this remote service.
    pub protocol: CerebellumProtocol,
    /// Remote HTTP(S) base URL or endpoint URL.
    pub endpoint: String,
    /// Optional model identifier (required for `open_ai_chat`; optional for `djev_evaluate`/`action_chunk`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Supported [`ActionMode`]s declared for compatibility verification.
    pub supported_action_modes: Vec<ActionMode>,
    /// Whether this remote endpoint accepts visual frames.
    #[serde(default)]
    pub supports_vision: bool,
    /// Optional continuous action space identifier (for `ActionChunk` compatibility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_space_id: Option<String>,
    /// Optional continuous observation space identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_space_id: Option<String>,
    /// Whether the remote service maintains stateful temporal sessions (`session_id` + `/reset`).
    #[serde(default)]
    pub stateful_session: bool,
    /// Optional per-endpoint HTTP timeout override in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional `max_tokens` cap for `open_ai_chat` (default `256`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Optional normalized `reasoning_effort` hint for `open_ai_chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Optional fallback Cerebellum ID used when this endpoint trips the circuit breaker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_id: Option<String>,
    /// Vault secret key name (`cerebellum:<id>`) if a Bearer/API key is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret_ref: Option<String>,
    /// Optional custom HTTP header name for auth (defaults to `Authorization: Bearer <key>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header_name: Option<String>,
    /// Arbitrary non-secret driver options passed through as metadata.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
    /// Creation timestamp (Unix ms).
    #[serde(default)]
    pub created_at_ms: i64,
    /// Last update timestamp (Unix ms).
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Live summary of a registered remote Cerebellum including runtime health metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumSummary {
    /// Persisted specification (redacted — never contains secrets).
    pub spec: CerebellumSpec,
    /// Whether an API key is currently stored in `EmbodiedVault`.
    pub has_secret: bool,
    /// Consecutive remote failure count since last success.
    pub consecutive_failures: u32,
    /// Whether the circuit breaker is currently open.
    pub circuit_open: bool,
    /// Last observed round-trip latency in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_latency_ms: Option<u64>,
    /// Last recorded error string, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Request payload for `embodied.cerebellum.upsert` (manual redacted `Debug` for `api_key`).
#[derive(Clone, Serialize, Deserialize)]
pub struct CerebellumUpsertRequest {
    /// Unique identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`).
    pub id: String,
    /// Optional human display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Wire protocol driver.
    pub protocol: CerebellumProtocol,
    /// Remote HTTP(S) endpoint URL.
    pub endpoint: String,
    /// Optional model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Supported action modes (defaults based on `protocol` when empty).
    #[serde(default)]
    pub supported_action_modes: Vec<ActionMode>,
    /// Whether this endpoint accepts image/video frames.
    #[serde(default)]
    pub supports_vision: bool,
    /// Optional continuous action space ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_space_id: Option<String>,
    /// Optional continuous observation space ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_space_id: Option<String>,
    /// Whether the endpoint tracks stateful `session_id` + `/reset`.
    #[serde(default)]
    pub stateful_session: bool,
    /// Optional per-request timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional `max_tokens` for `open_ai_chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Optional normalized `reasoning_effort` for `open_ai_chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Optional fallback Cerebellum ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_id: Option<String>,
    /// Optional write-only API key stored exclusively in `EmbodiedVault` (never echoed back).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Clear any stored API key from `EmbodiedVault`.
    #[serde(default)]
    pub clear_api_key: bool,
    /// Optional custom auth header name (default `Authorization` with `Bearer ` prefix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header_name: Option<String>,
    /// Optional extra driver options.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
    /// Optional action mode to set this Cerebellum as global mode default for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_default_for_mode: Option<ActionMode>,
}

impl fmt::Debug for CerebellumUpsertRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumUpsertRequest")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("supported_action_modes", &self.supported_action_modes)
            .field("has_api_key", &self.api_key.is_some())
            .finish_non_exhaustive()
    }
}

/// Connectivity & inference test report returned by `embodied.cerebellum.test`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumTestReport {
    /// Tested Cerebellum identifier.
    pub cerebellum_id: String,
    /// Protocol driver tested.
    pub protocol: CerebellumProtocol,
    /// Whether the probe succeeded.
    pub ok: bool,
    /// Measured round-trip latency in milliseconds.
    pub latency_ms: u64,
    /// Concise status summary or error diagnostic.
    pub message: String,
}

/// Canonical directive subset forwarded to a remote Cerebellum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumDirectiveInput {
    /// Core natural-language intent authored by the Brain (`Bot`).
    pub intent: String,
    /// Natural-language behavioral constraints and escalation criteria.
    #[serde(default)]
    pub rules: Vec<String>,
    /// Domain-neutral structured parameters (validated against Body's `directive_params_schema`).
    #[serde(default)]
    pub params: Map<String, Value>,
}

/// Named numeric tensor transmitted in perception payloads (`proprioception`, `lidar`, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedTensor {
    /// Tensor name (e.g. `"proprioception"`, `"joint_positions"`).
    pub name: String,
    /// Shape dimensions.
    pub shape: Vec<usize>,
    /// Flat row-major f32 values.
    pub values: Vec<f32>,
}

/// Base64-encoded visual/media frame forwarded to vision-capable remote Cerebellums.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CerebellumMediaFrame {
    /// Body-declared stream identifier (e.g. `"primary_rgb"`, `"wrist_rgb"`).
    pub stream_id: String,
    /// MIME type (e.g. `"image/jpeg"`, `"image/png"`).
    pub mime: String,
    /// Optional image width in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional image height in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Base64-encoded image bytes.
    pub data_base64: String,
}

/// Read-only ambient environmental sensory cue observed by a Body (never a chat input channel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensoryCue {
    /// Source category label (e.g. `"ambient_text"`, `"ambient_audio_transcript"`).
    pub source: String,
    /// Short observed cue text.
    pub text: String,
    /// Age of the cue relative to the perception frame in milliseconds.
    #[serde(default)]
    pub age_ms: u64,
}

/// Progress report of the Body's currently executing action (used for hysteresis and stall detection).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveExecution {
    /// Identifier of the currently running action/option.
    pub action_id: String,
    /// Elapsed wall-clock execution duration in milliseconds.
    pub elapsed_ms: u64,
    /// Optional normalized completion progress (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    /// Whether this action may be interrupted by normal switching.
    #[serde(default = "default_true")]
    pub interruptible: bool,
    /// Whether the Body's local S0 layer detected execution stall/blockage.
    #[serde(default)]
    pub stalled: bool,
}

/// Single physically valid discrete option proposed by a Body on the current perception tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscreteOption {
    /// Stable option identifier used in `body.execute`.
    pub id: String,
    /// Concise human/model-readable action description.
    pub label: String,
    /// Optional domain-neutral tags (opaque to `om-ext-embodied`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Optional opaque target handle inside the Body's world.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    /// Whether executing this option is interruptible.
    #[serde(default = "default_true")]
    pub interruptible: bool,
    /// When `true`, Body explicitly declares this option may bypass hysteresis commit hold.
    #[serde(default)]
    pub preempt_hysteresis: bool,
    /// Optional estimated execution duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_duration_ms: Option<u64>,
}

/// Dynamic Body-declared auxiliary decision axis evaluated in parallel by `djev_evaluate` or
/// structured Cerebellum drivers (zero hardcoded domain enums).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionAxisSpec {
    /// Unique axis name (e.g. `"speed_mode"`, `"grip_force"`).
    pub name: String,
    /// Natural-language evaluation prompt for this axis.
    pub instructions: String,
    /// Allowed choice key -> human-readable choice description.
    pub choices: BTreeMap<String, String>,
}

/// Perception slice passed inside [`CerebellumStepRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumPerceptionInput {
    /// Monotonic Body perception sequence number.
    pub sequence: u64,
    /// Body-reported Unix timestamp in milliseconds.
    pub timestamp_ms: i64,
    /// Compact text projection of current state.
    pub summary_text: String,
    /// Arbitrary structured JSON state projected by Body.
    #[serde(default)]
    pub state: Value,
    /// Named numerical tensors (proprioception, force sensors, etc.).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tensors: Vec<NamedTensor>,
    /// Visual frames (populated only when Cerebellum `supports_vision == true`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<CerebellumMediaFrame>,
    /// Read-only ambient cues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<SensoryCue>,
    /// Currently active execution status, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_execution: Option<ActiveExecution>,
}

/// Continuous action-chunking metadata passed to `ActionChunk` Cerebellums (including optional RTC
/// frozen prefix from Physical Intelligence's Real-Time Chunking).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumChunkSpec {
    /// Continuous action space identifier declared by the Body.
    pub action_space_id: String,
    /// Target step interval in milliseconds (`dt_ms`).
    pub dt_ms: u32,
    /// Requested action chunk horizon length (number of steps).
    pub horizon: usize,
    /// Optional already-committed prefix steps for Real-Time Chunking (RTC) inpainting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rtc_frozen_prefix: Vec<Vec<f32>>,
}

/// Action-space request payload inside [`CerebellumStepRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumActionRequest {
    /// Descriptions of available requests for assistance.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub topics: BTreeMap<String, String>,
    /// Requested action mode for this step.
    pub mode: ActionMode,
    /// Physically valid discrete options (populated in `DiscreteChoice` / `StructuredCommand`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DiscreteOption>,
    /// Optional Body-declared parallel decision axes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_axes: Vec<DecisionAxisSpec>,
    /// Open escalation reason codes declared by the Body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalation_codes: Vec<String>,
    /// Continuous chunk specification (populated in `ActionChunk` mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_spec: Option<CerebellumChunkSpec>,
}

/// Canonical remote Cerebellum inference request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumStepRequest {
    /// Unique request correlation ID.
    pub request_id: String,
    /// Optional stateful remote session identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Owning Body identifier.
    pub body_id: String,
    /// Monotonic `Directive` version for staleness detection.
    pub directive_revision: u64,
    /// Monotonic per-session Cerebellum step sequence number.
    pub step_sequence: u64,
    /// Deterministic prefix cache key (`sha256:...`) stable across constant `directive_revision`.
    pub prefix_cache_key: String,
    /// Caller-enforced latency budget in milliseconds.
    pub budget_ms: u64,
    /// Active Brain `Directive`.
    pub directive: CerebellumDirectiveInput,
    /// Atomic same-tick Body perception.
    pub perception: CerebellumPerceptionInput,
    /// Requested action structure.
    pub action_request: CerebellumActionRequest,
}

/// Continuous action chunk returned by a VLA Cerebellum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionChunkPayload {
    /// Unique chunk identifier.
    pub chunk_id: String,
    /// Step period in milliseconds.
    pub dt_ms: u32,
    /// Action space identifier validated against Body handshake.
    pub action_space_id: String,
    /// Sequence of continuous action vectors (`horizon × dims`).
    pub steps: Vec<Vec<f32>>,
}

/// Primary decision returned by a remote Cerebellum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumDecision {
    /// Mode in which this decision was produced.
    pub mode: ActionMode,
    /// Chosen discrete option identifier (`DiscreteChoice` / `StructuredCommand`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_option_id: Option<String>,
    /// Chosen values for any Body-declared `decision_axes`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub axis_choices: BTreeMap<String, String>,
    /// Optional structured command parameters (`StructuredCommand`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub params: Map<String, Value>,
    /// Continuous action chunk (`ActionChunk`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_chunk: Option<ActionChunkPayload>,
    /// Optional probability that the current subtask should terminate (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_probability: Option<f32>,
}

/// Probability / uncertainty telemetry returned by a remote Cerebellum.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CerebellumConfidence {
    /// Top-1 probability (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top1_probability: Option<f32>,
    /// Normalized Shannon entropy (`0.0..=1.0`, `0` = certain, `1` = uniform).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_entropy: Option<f32>,
    /// Total probability mass landing on valid candidates (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_mass: Option<f32>,
    /// Full candidate probability distribution (`option_id -> probability`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub distribution: BTreeMap<String, f32>,
}

/// Escalation judgment returned by a remote Cerebellum.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CerebellumEscalation {
    /// Open domain escalation reason code (`None` = do not escalate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Escalation urgency mapped to `bot.talk` `Priority`.
    #[serde(default)]
    pub urgency: EscalationUrgency,
    /// Whether to halt the Cerebellum loop when escalating.
    #[serde(default)]
    pub halt_cerebellum: bool,
    /// Optional confidence of the escalation decision (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// Optional concise explanation for the Brain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Canonical remote Cerebellum inference response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumStepResponse {
    /// Correlated request identifier.
    pub request_id: String,
    /// Identifier of the Cerebellum that produced this response.
    pub cerebellum_id: String,
    /// Echoed monotonic `directive_revision` used for staleness filtering.
    pub directive_revision: u64,
    /// Echoed monotonic `step_sequence`.
    pub step_sequence: u64,
    /// Measured remote latency in milliseconds.
    pub latency_ms: u64,
    /// Primary motor/action decision.
    pub decision: CerebellumDecision,
    /// Optional probability/entropy diagnostics.
    #[serde(default)]
    pub confidence: CerebellumConfidence,
    /// Optional escalation request.
    #[serde(default)]
    pub escalation: CerebellumEscalation,
    /// Provider-reported token usage when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CerebellumUsage>,
}

// ---------------------------------------------------------------------------
// Body Protocol (`om-body/0-beta`) & Body Registry DTOs
// ---------------------------------------------------------------------------

/// Transport mechanism connecting `oms-ext-embodied` with an external Body Adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BodyTransportSpec {
    /// Body dials into `oms-ext-embodied`'s reverse WebSocket listener with a Bearer token (primary).
    ReverseWs,
    /// `oms-ext-embodied` spawns and supervises a local NDJSON `stdio` Body subprocess.
    Stdio {
        /// Executable binary or path.
        command: String,
        /// Command-line arguments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Optional working directory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Optional non-secret environment variables.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// `oms-ext-embodied` dials out to a Body WebSocket server on a fixed LAN address.
    ForwardWs {
        /// Target `ws://` or `wss://` URL.
        url: String,
    },
}

/// Optional hysteresis defaults suggested by a Body or overridden by an operator.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HysteresisHint {
    /// Probability margin required to switch interruptible actions during `min_commit_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_margin: Option<f32>,
    /// Minimum commitment window in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_commit_ms: Option<u64>,
}

/// Persisted Body registry record stored in `StateStore` (`body:<id>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodySpec {
    /// Unique Body identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`).
    pub id: String,
    /// Optional human-friendly display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Transport configuration.
    pub transport: BodyTransportSpec,
    /// Optional default remote Cerebellum ID (`None` means Brain-only unless overridden or mode-default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cerebellum_id: Option<String>,
    /// Explicit Brain-only flag (`true` disables mode-default Cerebellum fallback).
    #[serde(default)]
    pub cerebellum_disabled: bool,
    /// Operator override forcing `SafetyLocked` on attach regardless of Body's handshake declaration.
    #[serde(default)]
    pub force_require_safety_unlock: bool,
    /// Optional operator hysteresis override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hysteresis_override: Option<HysteresisHint>,
    /// Optional operator max cadence cap (Hz).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rate_hz_override: Option<u32>,
    /// Creation timestamp (Unix ms).
    #[serde(default)]
    pub created_at_ms: i64,
    /// Last update timestamp (Unix ms).
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// One continuous action dimension declared inside [`ActionSpaceSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionDimensionSpec {
    /// Dimension name (e.g. `"joint_0"`, `"linear_x"`).
    pub name: String,
    /// Physical unit (e.g. `"rad"`, `"m/s"`, `"normalized"`).
    pub unit: String,
    /// Minimum safe bound.
    pub min: f32,
    /// Maximum safe bound.
    pub max: f32,
}

/// Continuous action-space contract required when a Body supports [`ActionMode::ActionChunk`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionSpaceSpec {
    /// Stable identifier matched against `CerebellumSpec::action_space_id`.
    pub action_space_id: String,
    /// Reference coordinate frame (e.g. `"base_link"`, `"ee_frame"`, `"world"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_frame: Option<String>,
    /// Control step interval in milliseconds (`dt_ms`).
    pub dt_ms: u32,
    /// Preferred chunk horizon length.
    pub horizon: usize,
    /// Ordered per-dimension specifications.
    pub dimensions: Vec<ActionDimensionSpec>,
}

/// Media stream advertised by a Body during `body.handshake`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaStreamSpec {
    /// Unique stream identifier within this Body (e.g. `"primary_rgb"`, `"depth"`).
    pub stream_id: String,
    /// Media category label (e.g. `"image"`, `"audio"`, `"point_cloud"`).
    pub media_kind: String,
    /// MIME type (e.g. `"image/jpeg"`, `"image/png"`).
    pub mime: String,
    /// Optional pixel width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional pixel height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Maximum rate this stream can emit (Hz).
    #[serde(default = "default_stream_rate_hz")]
    pub max_rate_hz: u32,
}

/// Lightweight Skill handbook declared by a Body on handshake (mounted as an ephemeral remote
/// `Skill` via `UpcallKind::Skill`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodySkillSpec {
    /// `agentskills.io`-valid lowercase skill name (`[a-z0-9-]`).
    pub name: String,
    /// Concise Tier-1 summary (`<= 1024` chars).
    pub description: String,
    /// Markdown body written as `SKILL.md`.
    pub content: String,
    /// Optional mounted capability interface prerequisites governing actor visibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<proto::InterfaceRequirement>,
}

/// Declarative binding indicating that a Body domain-tool string argument carries an O-Machine
/// `BlobId` whose bytes should be downloaded by `oms-ext-embodied` and attached in
/// [`BodyInvokeToolCommand::blobs`] without mutating `args`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolBlobInputSpec {
    /// Raw domain-tool name declared in `BodyHandshake::domain_tools`.
    pub tool_name: String,
    /// Top-level string property name inside that tool's `params_schema`.
    pub arg_name: String,
    /// Optional maximum raw blob size in bytes (defaults to [`DEFAULT_TOOL_BLOB_INPUT_MAX_BYTES`],
    /// capped at [`MAX_TOOL_BLOB_INPUT_BYTES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Optional MIME allowlist (empty = any MIME type permitted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_mimes: Vec<String>,
}

/// Resolved O-Machine blob attachment delivered out-of-band inside [`BodyInvokeToolCommand::blobs`]
/// while keeping [`BodyInvokeToolCommand::args`] strictly schema-faithful.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyBlobAttachment {
    /// Content-addressed `BlobId` matching the string argument in `args`.
    pub blob_id: String,
    /// Verified MIME type stored in `BlobStore`.
    pub mime: String,
    /// Optional original filename stored in `BlobStore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Exact raw byte length before base64 encoding.
    pub size_bytes: u64,
    /// Standard base64-encoded raw payload bytes.
    pub data_base64: String,
}

/// What the Body may initiate while the controlling connection is down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisconnectPolicy {
    /// Stop voluntary actuation. Hardware safety remains independent.
    #[default]
    Stop,
    /// Permit declared local protection when no hold is active.
    LocalProtection,
}

/// Initial self-description sent by an external Body Adapter upon connecting (`body.handshake`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyHandshake {
    /// Must equal [`BODY_PROTOCOL_VERSION`] (`"om-body/0-beta"`).
    pub protocol_version: String,
    /// Body identifier matching the registered `BodySpec::id` (and Bearer token).
    pub body_id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Pure display tag (e.g. `"game"`, `"sim"`, `"manipulator"`, `"humanoid"` — never branched on by runtime logic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    /// One-sentence capability summary surfaced in `list_bodies` and Foreground claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional portable [`proto::InterfaceContract`] advertised by this Body's dynamic domain-tool
    /// capability group (e.g. `"minecraft@1.0"`). Omitted by default so unrelated Bodies never collide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_interface: Option<proto::InterfaceContract>,
    /// Action modes supported by this Body.
    pub supported_action_modes: Vec<ActionMode>,
    /// Whether this Body accepts `body.projection_context` frames and tags `body.perception.projection`
    /// with `directive_revision` (decoupled from `default_activity`).
    #[serde(default)]
    pub supports_projection_context: bool,
    /// Optional autonomous default activity started when an unlocked lease begins or a directive TTL expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_activity: Option<String>,
    /// Optional JSON Schema describing `perception.state`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_schema: Option<Value>,
    /// Continuous action space spec (required if `supported_action_modes` contains `ActionChunk`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_space_spec: Option<ActionSpaceSpec>,
    /// Optional JSON Schema validating `Directive::params`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive_params_schema: Option<Value>,
    /// Advertised media streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_streams: Vec<MediaStreamSpec>,
    /// Dynamic auxiliary decision axes declared by this Body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_axes: Vec<DecisionAxisSpec>,
    /// Open escalation reason codes recognized by this Body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalation_codes: Vec<String>,
    /// Low-frequency System-2 domain tools mounted dynamically as `ext_embodied_b_<slug>__*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domain_tools: Vec<CapabilitySpec>,
    /// Optional declarative blob-attachment bindings for `domain_tools` arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_blob_inputs: Vec<ToolBlobInputSpec>,
    /// Optional operational manuals mounted via `UpcallKind::Skill`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<BodySkillSpec>,
    /// Local protection allowed after transport loss.
    #[serde(default)]
    pub disconnect_policy: DisconnectPolicy,
    /// Explicit safety-lock declaration: `true` enforces `SafetyLocked` on attach until operator `unlock`.
    #[serde(default)]
    pub require_safety_unlock: bool,
    /// Local hardware/body disconnect watchdog timeout in milliseconds, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog_ms: Option<u64>,
    /// Optional hysteresis hints suggested by this Body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hysteresis_hint: Option<HysteresisHint>,
    /// Maximum perception/control cadence this Body intends to emit (Hz).
    #[serde(default = "default_body_max_rate_hz")]
    pub max_rate_hz: u32,
}

/// Handshake acknowledgement sent from `oms-ext-embodied` to the Body (`body.handshake_ack`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyHandshakeAck {
    /// Confirmed protocol version (`"om-body/0-beta"`).
    pub protocol_version: String,
    /// Confirmed Body identifier.
    pub body_id: String,
    /// Negotiated active `stream_id`s to transmit when needed.
    pub negotiated_media_streams: Vec<String>,
    /// Negotiated maximum perception push rate (Hz).
    pub negotiated_max_rate_hz: u32,
    /// Recommended heartbeat interval in milliseconds.
    pub heartbeat_ms: u64,
}

/// Reference inside `body.perception` or `body.tool_result` pointing to either a prior Binary
/// `OMBF` frame (`frame_id`) or inline base64 fallback (used over `stdio` transport).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaFrameRef {
    /// Frame correlation identifier matching an `OMBF` binary frame header.
    pub frame_id: String,
    /// Advertised `stream_id` (e.g. `"primary_rgb"`).
    pub stream_id: String,
    /// MIME type.
    pub mime: String,
    /// Optional width in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional height in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Optional inline base64 data (fallback when transport has no binary frames, e.g. `stdio`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

/// Wire projection assignment sent from `oms-ext-embodied` -> Body (`body.projection_context`),
/// exposing strictly the active assignment without leaking internal extension fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyProjectionContext {
    /// Strictly monotonic directive revision.
    pub directive_revision: u64,
    /// Natural-language core objective.
    pub intent: String,
    /// Natural-language behavioral constraints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<String>,
    /// Structured directive parameters validated against `directive_params_schema`.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub params: Map<String, Value>,
    /// Assignment creation timestamp (Unix ms).
    pub created_at_ms: i64,
    /// Optional expiration timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

impl From<&Directive> for BodyProjectionContext {
    fn from(directive: &Directive) -> Self {
        Self {
            directive_revision: directive.directive_revision,
            intent: directive.intent.clone(),
            rules: directive.rules.clone(),
            params: directive.params.clone(),
            created_at_ms: directive.created_at_ms,
            expires_at_ms: directive.expires_at_ms,
        }
    }
}

/// Control metadata kept separate from model-visible state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyProjection {
    /// Assignment that the Body used to generate its options.
    pub directive_revision: u64,
    /// Only choices the Body can apply in this frame.
    #[serde(default)]
    pub decision_axes: Vec<DecisionAxisSpec>,
    /// Stable topic identifier and evidence to send when selected.
    #[serde(default)]
    pub topics: BTreeMap<String, String>,
    /// Explicit opt-out from low-confidence / high-entropy Gate-2 escalation when a Body emits
    /// wide equal-value discrete menus and relies on explicit `topics` + stall detection.
    #[serde(default)]
    pub suppress_confidence_escalation: bool,
}

/// Provider token-usage measurements returned by a remote Cerebellum step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CerebellumUsage {
    /// Model identifier returned by the endpoint.
    pub model: String,
    /// Provider-reported total input tokens consumed.
    pub input_tokens: u64,
}

/// Atomic same-tick perception frame pushed by Body (`body.perception`) or returned by `body.sense`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyPerceptionFrame {
    /// Strictly monotonic per-connection sequence number.
    pub sequence: u64,
    /// Authority under which this sample was captured.
    pub control_revision: u64,
    /// Body-reported Unix timestamp in milliseconds.
    pub timestamp_ms: i64,
    /// Compact text summary of world/body state.
    pub summary_text: String,
    /// Arbitrary JSON state matching optional `observation_schema`.
    #[serde(default)]
    pub state: Value,
    /// Named numerical tensors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tensors: Vec<NamedTensor>,
    /// Media frame references correlated with preceding `OMBF` binary frames (or inline fallback).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<MediaFrameRef>,
    /// Read-only environmental sensory cues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<SensoryCue>,
    /// Currently executing action report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_execution: Option<ActiveExecution>,
    /// Physically valid discrete options captured on the exact same tick as `state`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DiscreteOption>,
    /// Controls and decision topics available for this exact sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<BodyProjection>,
}

/// Payload inside `body.execute`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BodyExecutePayload {
    /// Execute one discrete option (+ optional Body-declared `axis_choices` and structured `params`).
    Discrete {
        /// Selected option identifier from the current perception tick.
        option_id: String,
        /// Optional values selected across Body-declared `decision_axes`.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        axis_choices: BTreeMap<String, String>,
        /// Optional structured arguments (`StructuredCommand` mode).
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        params: Map<String, Value>,
    },
    /// Execute a continuous trajectory chunk at local S0 rate.
    ActionChunk {
        /// Unique chunk identifier.
        chunk_id: String,
        /// Step duration in milliseconds.
        dt_ms: u32,
        /// Validated action space identifier.
        action_space_id: String,
        /// Trajectory steps (`horizon × dims`).
        steps: Vec<Vec<f32>>,
    },
}

/// Command sent from `oms-ext-embodied` to Body (`body.execute`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyExecuteCommand {
    /// Authority of the observation used for this decision.
    pub control_revision: u64,
    /// Original observation sequence, independent of dispatch order.
    pub source_perception_sequence: u64,
    /// Active `Directive` revision that produced this command.
    pub directive_revision: u64,
    /// Strictly monotonic command sequence number.
    pub sequence: u64,
    /// Absolute Unix ms deadline after which the Body must drop this command as stale.
    pub valid_until_ms: i64,
    /// Action payload.
    pub payload: BodyExecutePayload,
}

/// Execution acknowledgement status reported by Body (`body.execute_ack`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyExecuteStatus {
    /// Not started. A new decision may try again from a new sample.
    Deferred,
    /// Accepted by local S0 controller.
    Accepted,
    /// Dropped because `sequence` was non-monotonic or `valid_until_ms` expired.
    StaleDropped,
    /// Rejected by Body's local safety envelope.
    SafetyRejected,
}

/// Execution acknowledgement from Body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyExecuteAck {
    /// Echoed command `sequence`.
    pub sequence: u64,
    /// Disposition status.
    pub status: BodyExecuteStatus,
    /// Optional human-readable diagnostic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Stop mode sent to Body (`body.control`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyControlMode {
    /// Operator interlock. Only explicit release restores remote control.
    SafetyLock,
    /// An operator has assumed direct control.
    Manual,
    /// Release remote holds without reviving interrupted work.
    Release,
    /// Controlled deceleration / pause retaining safe posture.
    SoftPause,
    /// Immediate hardware/simulation emergency stop.
    EmergencyHold,
}

/// Stop command sent from `oms-ext-embodied` to Body (`body.control`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyControlCommand {
    /// Stop severity.
    pub mode: BodyControlMode,
    /// Current `directive_revision`.
    pub directive_revision: u64,
    /// Human-readable stop reason.
    pub reason: String,
}

/// Pull-based atomic sense request (`body.sense`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodySenseRequest {
    /// Correlation request identifier.
    pub request_id: String,
    /// Whether to capture fresh media frames.
    #[serde(default)]
    pub include_media: bool,
    /// Optional subset of `stream_id`s to capture.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_ids: Vec<String>,
}

/// System-2 domain tool invocation forwarded from Brain to Body (`body.invoke_tool`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyInvokeToolCommand {
    /// Body authority when this invocation began.
    pub control_revision: u64,
    /// Correlation call identifier.
    pub call_id: String,
    /// Raw `CapabilitySpec::name` declared in `body.handshake.domain_tools`.
    pub tool_name: String,
    /// Schema-validated JSON arguments (never mutated by blob resolution).
    pub args: Value,
    /// Verified host blob attachments keyed by `BlobId` for arguments declared in `tool_blob_inputs`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub blobs: BTreeMap<String, BodyBlobAttachment>,
    /// Invocation timeout in milliseconds.
    pub timeout_ms: u64,
}

/// Cooperative cancellation signal for an in-flight `body.invoke_tool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyToolCancelCommand {
    /// Correlation call identifier to cancel.
    pub call_id: String,
    /// Cancellation reason.
    pub reason: String,
}

/// Liveness progress notification from Body for an in-flight `body.invoke_tool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyToolProgress {
    /// Correlation call identifier.
    pub call_id: String,
    /// Optional progress status line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Multimodal output part returned by a Body domain tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BodyToolPart {
    /// UTF-8 text output (sanitized/wrapped if needed).
    Text {
        /// Text content.
        text: String,
    },
    /// Reference to a binary `OMBF` media frame (or inline base64) uploaded to `/v1/blobs` as `Part::Blob`.
    Media {
        /// Referenced frame metadata.
        frame: MediaFrameRef,
    },
    /// Structured JSON output serialized as text.
    Json {
        /// Arbitrary JSON value.
        value: Value,
    },
}

/// Domain tool completion payload returned by Body (`body.tool_result`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyToolResult {
    /// Correlation call identifier.
    pub call_id: String,
    /// Ordered output parts.
    #[serde(default)]
    pub parts: Vec<BodyToolPart>,
    /// Semantic domain error indicator (maps 1:1 to `CapabilityOutput::is_error`).
    #[serde(default)]
    pub is_error: bool,
}

/// Asynchronous hard event pushed by Body (`body.event`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event_kind", rename_all = "snake_case")]
pub enum BodyEvent {
    /// An ordered batch of attributed public speech. Private text stays at the source.
    Dialogue {
        /// Stable on retry, unique to this source.
        batch_id: String,
        /// Ordered lines, including the scene when each arrived.
        lines: Vec<Utterance>,
        /// More input already exists. Withhold irreversible work until the tail arrives.
        pending: bool,
    },
    /// Critical hazard requiring immediate `EmergencyHold`, tool cancellation, and `Priority::Urgent` wakeup.
    Emergency {
        /// Open domain emergency code.
        code: String,
        /// Concise hazard summary.
        summary: String,
        /// Optional `frame_id` referencing a preceding `OMBF` snapshot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    /// High-priority or notable domain alert forwarded via `EscalationGate`.
    Alert {
        /// Open domain alert code.
        code: String,
        /// Alert urgency.
        #[serde(default)]
        urgency: EscalationUrgency,
        /// Whether this alert should soft-pause the active Cerebellum (`ReadyIdle`) while waking
        /// the Brain (for example `subtask_succeeded` or `episode_limit`). `Urgent` alerts always
        /// halt into `EmergencyHold` regardless of this flag.
        #[serde(default)]
        halt_cerebellum: bool,
        /// Concise summary.
        summary: String,
        /// Optional `frame_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    /// Human operator took or released local manual control of the Body.
    HumanTakeover {
        /// `true` when human seized control (`PausedByHuman`), `false` when released.
        active: bool,
        /// Optional operator identifier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<String>,
    },
    /// Hardware/local safety interlock changed state.
    SafetyLockChanged {
        /// `true` if now safety-locked.
        locked: bool,
        /// Reason string.
        reason: String,
    },
    /// Local S0 layer detected action stall.
    ExecutionStuck {
        /// Stalled action identifier.
        action_id: String,
        /// Elapsed milliseconds stuck.
        elapsed_ms: u64,
    },
}

/// Public conversation received by one Body. All fields are untrusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Utterance {
    /// Receipt order within this connection.
    pub sequence: u64,
    /// Receipt time at the source.
    pub received_at_ms: u64,
    /// Speaker as observed, without an implied permission grant.
    pub speaker: String,
    /// Redacted original utterance.
    pub text: String,
    /// Facts available when the utterance arrived.
    pub scene: Value,
}

/// Inbound JSON Text Frame sent from Body -> `oms-ext-embodied` (`om-body/0-beta`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BodyInboundEnvelope {
    /// Initial capability and schema handshake.
    #[serde(rename = "body.handshake")]
    Handshake(Box<BodyHandshake>),
    /// Streaming atomic perception frame.
    #[serde(rename = "body.perception")]
    Perception(Box<BodyPerceptionFrame>),
    /// Response to a pull `body.sense` request.
    #[serde(rename = "body.sense_result")]
    SenseResult {
        /// Correlated `body.sense` request ID.
        request_id: String,
        /// Captured perception snapshot.
        perception: Box<BodyPerceptionFrame>,
    },
    /// Execution acknowledgement for `body.execute`.
    #[serde(rename = "body.execute_ack")]
    ExecuteAck(BodyExecuteAck),
    /// Confirmation after the Body applied a control command.
    #[serde(rename = "body.control_ack")]
    ControlAck {
        /// Task revision sent in the request.
        directive_revision: u64,
        /// Effective local control revision.
        control_revision: u64,
        /// Requested transition.
        mode: BodyControlMode,
        /// Whether motion remains inhibited.
        held: bool,
    },
    /// In-flight tool liveness heartbeat.
    #[serde(rename = "body.tool_progress")]
    ToolProgress(BodyToolProgress),
    /// Completion of `body.invoke_tool`.
    #[serde(rename = "body.tool_result")]
    ToolResult(BodyToolResult),
    /// Asynchronous hard event.
    #[serde(rename = "body.event")]
    Event(BodyEvent),
    /// Application-level keepalive pong.
    #[serde(rename = "body.pong")]
    Pong {
        /// Echoed timestamp.
        timestamp_ms: i64,
    },
}

/// Outbound JSON Text Frame sent from `oms-ext-embodied` -> Body (`om-body/0-beta`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BodyOutboundEnvelope {
    /// Handshake acknowledgement.
    #[serde(rename = "body.handshake_ack")]
    HandshakeAck(BodyHandshakeAck),
    /// Handshake rejection prior to closing transport.
    #[serde(rename = "body.handshake_error")]
    HandshakeError {
        /// Machine error code.
        code: String,
        /// Human-readable error explanation.
        message: String,
    },
    /// Pull atomic perception snapshot.
    #[serde(rename = "body.sense")]
    Sense(BodySenseRequest),
    /// Execute a Cerebellum motor decision.
    #[serde(rename = "body.execute")]
    Execute(BodyExecuteCommand),
    /// Install the effective assignment before publishing a menu.
    #[serde(rename = "body.projection_context")]
    ProjectionContext(BodyProjectionContext),
    /// Stop Body execution.
    #[serde(rename = "body.control")]
    Control(BodyControlCommand),
    /// Invoke a Body-declared System-2 domain tool.
    #[serde(rename = "body.invoke_tool")]
    InvokeTool(BodyInvokeToolCommand),
    /// Cooperatively cancel an in-flight domain tool.
    #[serde(rename = "body.tool_cancel")]
    ToolCancel(BodyToolCancelCommand),
    /// Application-level keepalive ping.
    #[serde(rename = "body.ping")]
    Ping {
        /// Sender timestamp in Unix ms.
        timestamp_ms: i64,
    },
}

// ---------------------------------------------------------------------------
// Session State Machine, Directive & Recorder DTOs
// ---------------------------------------------------------------------------

/// Domain-neutral Brain-authored directive card governing the Cerebellum loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Directive {
    /// Strictly monotonic revision incremented on every `set_directive` or `stop`.
    pub directive_revision: u64,
    /// Natural-language core objective.
    pub intent: String,
    /// Natural-language behavioral constraints and escalation instructions.
    #[serde(default)]
    pub rules: Vec<String>,
    /// Opaque structured parameters (validated against Body's `directive_params_schema` if present).
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Optional per-directive Cerebellum override (`Some("none")` disables Cerebellum explicitly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_override: Option<String>,
    /// Optional TTL in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Creation timestamp (Unix ms).
    pub created_at_ms: i64,
    /// Optional expiration timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Finite state machine phase of a Body session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// No Bot currently owns the write lease.
    Detached,
    /// Attached to a Bot, but safety lock is engaged until operator calls `unlock`.
    SafetyLocked,
    /// Attached and unlocked, awaiting a `Directive` or Brain domain-tool invocation.
    ReadyIdle,
    /// System-1 remote Cerebellum control loop is actively steering the Body.
    CerebellumActive,
    /// Brain is executing a System-2 Body domain tool (normal S1 suspended; emergency watch active).
    BrainToolActive,
    /// Emergency stop triggered by Body hazard or Urgent escalation.
    EmergencyHold,
    /// Human operator seized control via kill-switch, Body `HumanTakeover`, or `realtime` Floor Control.
    PausedByHuman,
}

impl SessionState {
    /// Stable lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::SafetyLocked => "safety_locked",
            Self::ReadyIdle => "ready_idle",
            Self::CerebellumActive => "cerebellum_active",
            Self::BrainToolActive => "brain_tool_active",
            Self::EmergencyHold => "emergency_hold",
            Self::PausedByHuman => "paused_by_human",
        }
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Disposition recorded for each Cerebellum step in [`SessionTraceEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HysteresisDecisionKind {
    /// Decision dispatched to Body via `body.execute`.
    Executed,
    /// Kept current action because candidate did not beat `switch_margin` during `min_commit_ms`.
    HeldByCommitWindow,
    /// Kept current action because `active_execution.interruptible == false`.
    HeldByNonInterruptible,
    /// Preempted current action via Body-declared `preempt_hysteresis == true`.
    Preempted,
    /// Suppressed because a Brain System-2 domain tool is currently running.
    SuppressedByBrainTool,
    /// Dropped because `response.directive_revision < current_revision`.
    DroppedStaleRevision,
    /// Remote Cerebellum invocation failed (timeout, transport error, or invalid output).
    StepFailed,
}

impl HysteresisDecisionKind {
    /// Canonical `snake_case` label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::HeldByCommitWindow => "held_by_commit_window",
            Self::HeldByNonInterruptible => "held_by_non_interruptible",
            Self::Preempted => "preempted",
            Self::SuppressedByBrainTool => "suppressed_by_brain_tool",
            Self::DroppedStaleRevision => "dropped_stale_revision",
            Self::StepFailed => "step_failed",
        }
    }
}

impl fmt::Display for HysteresisDecisionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Single bounded black-box tick recorded by `SessionRecorder` (`embodied.session.trace`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTraceEntry {
    /// Wall-clock timestamp (Unix ms).
    pub timestamp_ms: i64,
    /// Body identifier.
    pub body_id: String,
    /// Active `directive_revision` when evaluated.
    pub directive_revision: u64,
    /// Monotonic step sequence number.
    pub step_sequence: u64,
    /// Correlated perception sequence number.
    pub perception_sequence: u64,
    /// Observed sample age at disposition, including remote inference and admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_age_ms: Option<i64>,
    /// Cerebellum ID invoked.
    pub cerebellum_id: String,
    /// Measured remote latency in milliseconds.
    pub latency_ms: u64,
    /// Number of discrete options presented (0 in `ActionChunk`).
    pub option_count: usize,
    /// Candidate selected by Cerebellum (if discrete/structured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_option_id: Option<String>,
    /// Requested secondary choices, before local arbitration.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub axis_choices: BTreeMap<String, String>,
    /// Top-1 probability if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top1_probability: Option<f32>,
    /// Normalized Shannon entropy if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_entropy: Option<f32>,
    /// Hysteresis / arbitration disposition.
    pub disposition: HysteresisDecisionKind,
    /// Admission at the Body. Absence leaves the outcome unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_status: Option<BodyExecuteStatus>,
    /// Dispatched `body.execute` command sequence (when executed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_sequence: Option<u64>,
    /// Triggered escalation code, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_code: Option<String>,
    /// Optional error note (timeout / circuit failover / transport issue).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Provider token usage when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CerebellumUsage>,
}

/// Live snapshot of a Body session surfaced via `embodied.session.{list,inspect}` and `list_bodies`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Body identifier.
    pub body_id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Pure display label from handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    /// Whether the Body transport is currently connected.
    pub online: bool,
    /// Current session state machine phase.
    pub state: SessionState,
    /// Bound specialist `BotId`, if attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_bot_id: Option<BotId>,
    /// Effective `require_safety_unlock` policy (Body handshake OR operator override).
    pub require_safety_unlock: bool,
    /// Current safety lock status (`true` = locked).
    pub safety_locked: bool,
    /// Effective active Cerebellum ID (`None` = Brain-only mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_cerebellum_id: Option<String>,
    /// Current monotonic `directive_revision`.
    pub directive_revision: u64,
    /// Active Brain `Directive`, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive: Option<Directive>,
    /// Mounted raw dynamic `CapabilityGroup` name (`b_<slug>`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_group_name: Option<String>,
    /// Mounted kernel-namespaced `CapabilityGroup` name (`ext_embodied_b_<slug>`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespaced_group_name: Option<String>,
    /// Last received perception sequence.
    pub last_perception_sequence: u64,
    /// Last received perception timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_perception_at_ms: Option<i64>,
    /// Compact sanitized preview of the latest perception summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary_preview: Option<String>,
    /// Total Cerebellum steps evaluated in this session.
    pub total_steps: u64,
    /// Total stale responses dropped due to `directive_revision` mismatch.
    pub stale_dropped_steps: u64,
    /// Total escalations dispatched to the bound Bot.
    pub total_escalations: u64,
    /// Last emergency or pause reason, if in `EmergencyHold` or `PausedByHuman`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Base Bot Capability Tool Args (`ext_embodied_body__*`)
// ---------------------------------------------------------------------------

/// Arguments for `list_bodies`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListBodiesToolArgs {
    /// Include registered offline Bodies (default `false`).
    #[serde(default)]
    pub include_offline: bool,
}

/// Arguments for `attach`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachToolArgs {
    /// Target Body identifier (optional when the Bot carries `ext:embodied:body`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Optional explicit Cerebellum binding for this session (`"none"` forces Brain-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_id: Option<String>,
}

/// Arguments for `detach`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetachToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
}

/// Arguments for `set_directive`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDirectiveToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Core natural-language objective.
    pub intent: String,
    /// Optional natural-language behavioral constraints and escalation rules.
    #[serde(default)]
    pub rules: Vec<String>,
    /// Optional structured Body-specific parameters (validated against `directive_params_schema`).
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Optional per-directive Cerebellum override (`"none"` disables Cerebellum).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_override: Option<String>,
    /// Optional directive TTL in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// Arguments for `stop`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Send `EmergencyHold` instead of `SoftPause`.
    #[serde(default)]
    pub emergency: bool,
    /// Optional human-readable stop reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Arguments for `observe`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserveToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Capture fresh media frames and upload them to `/v1/blobs` as `Part::Blob`.
    #[serde(default)]
    pub include_media: bool,
    /// Optional subset of `stream_id`s to capture when `include_media == true`.
    #[serde(default)]
    pub stream_ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// Pure Validators, Naming Helpers & Prompt-Injection Boundary
// ---------------------------------------------------------------------------

const fn default_true() -> bool {
    true
}

const fn default_stream_rate_hz() -> u32 {
    5
}

const fn default_body_max_rate_hz() -> u32 {
    10
}

pub(crate) const fn default_body_transport() -> BodyTransportSpec {
    BodyTransportSpec::ReverseWs
}

/// Validates a Body or Cerebellum identifier: `1..=64` ASCII `[a-zA-Z0-9._-]`, no leading/trailing
/// dots, and never `"none"`.
pub fn validate_identifier(raw: &str, kind: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_IDENTIFIER_LEN {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': must be 1..={MAX_IDENTIFIER_LEN} characters"
        )));
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': 'none' is reserved for Brain-only mode"
        )));
    }
    if trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': must not start/end with '.' or contain '..'"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': only ASCII [a-zA-Z0-9._-] permitted"
        )));
    }
    Ok(())
}

/// Computes a deterministic, collision-safe raw `CapabilityGroup` name `b_<slug>` (`<= 17` chars)
/// for `body_id` so kernel `namespace_remote_group("ext:embodied", "b_<slug>")` always produces a
/// valid `<= 30`-character group name `ext_embodied_b_<slug>` with zero `"__"` sequences.
#[must_use]
pub fn body_dynamic_group_name(body_id: &str) -> String {
    // Maximum raw group length so `"ext_embodied_"` (13) + raw <= 30 is 17 chars.
    // `"b_"` consumes 2 chars, leaving 15 chars for `<slug>`.
    const MAX_SLUG_LEN: usize = 15;
    let sanitized = sanitize_group_segment(body_id).to_ascii_lowercase();
    let candidate = format!("b_{sanitized}");
    let exact_lossless = sanitized == body_id && sanitized.len() <= MAX_SLUG_LEN;
    if exact_lossless && is_valid_group_name(&candidate) && candidate.len() <= 17 {
        return candidate;
    }

    // Deterministic 4-hex FNV-1a disambiguator avoids collisions for truncated or mixed-char IDs.
    let hash = fnv1a_32(body_id.as_bytes());
    let tag = format!("{:04x}", (hash >> 16) ^ (hash & 0xffff));
    let max_prefix = MAX_SLUG_LEN - 5; // 10 chars + '_' + 4 hex = 15 chars
    let prefix = sanitized[..max_prefix.min(sanitized.len())].trim_end_matches('_');
    if prefix.is_empty() {
        format!("b_{tag}")
    } else {
        format!("b_{prefix}_{tag}")
    }
}

/// Validates a remote Cerebellum's default supported action modes when caller omitted them.
#[must_use]
pub fn default_modes_for_protocol(protocol: CerebellumProtocol) -> Vec<ActionMode> {
    match protocol {
        CerebellumProtocol::DjevEvaluate => vec![ActionMode::DiscreteChoice],
        CerebellumProtocol::OpenAiChat => {
            vec![ActionMode::StructuredCommand, ActionMode::DiscreteChoice]
        }
        CerebellumProtocol::ActionChunk => vec![ActionMode::ActionChunk],
        CerebellumProtocol::HttpCustom => vec![
            ActionMode::DiscreteChoice,
            ActionMode::StructuredCommand,
            ActionMode::ActionChunk,
        ],
    }
}

/// Canonical `extra.dialect` values supported by `CerebellumProtocol::DjevEvaluate`.
pub const DJEV_DIALECT_TYPESAFE_SYSTEMONE: &str = "typesafe_systemone";
/// Canonical `extra.dialect` value for `OpenRouter` Decisions (`/api/alpha/decisions`).
pub const DJEV_DIALECT_OPENROUTER_DECISIONS: &str = "openrouter_decisions";
/// Canonical `extra.dialect` value for self-hosted `DJev-serve` / `NanoJev` (`/api/evaluate`).
pub const DJEV_DIALECT_LOCAL_EVALUATE: &str = "local_evaluate";

/// Validates that `spec` satisfies protocol and transport invariants.
pub fn validate_cerebellum_spec(spec: &CerebellumSpec) -> Result<()> {
    validate_identifier(&spec.id, "cerebellum")?;
    let endpoint = spec.endpoint.trim();
    if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' endpoint must start with http:// or https://",
            spec.id
        )));
    }
    if spec.supported_action_modes.is_empty() {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' must declare at least one supported_action_mode",
            spec.id
        )));
    }
    if spec.protocol == CerebellumProtocol::OpenAiChat
        && spec.model.as_deref().map_or("", str::trim).is_empty()
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' with protocol open_ai_chat requires non-empty 'model'",
            spec.id
        )));
    }
    if spec.protocol == CerebellumProtocol::DjevEvaluate
        && let Some(raw_dialect) = spec.extra.get("dialect")
    {
        let Some(dialect_str) = raw_dialect.as_str() else {
            return Err(EmbodiedError::InvalidArgument(format!(
                "cerebellum '{}' extra.dialect must be a string ('{DJEV_DIALECT_TYPESAFE_SYSTEMONE}', '{DJEV_DIALECT_OPENROUTER_DECISIONS}', or '{DJEV_DIALECT_LOCAL_EVALUATE}')",
                spec.id
            )));
        };
        let normalized = dialect_str.trim().to_ascii_lowercase();
        if !matches!(
            normalized.as_str(),
            DJEV_DIALECT_TYPESAFE_SYSTEMONE
                | DJEV_DIALECT_OPENROUTER_DECISIONS
                | DJEV_DIALECT_LOCAL_EVALUATE
        ) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "cerebellum '{}' has invalid extra.dialect '{dialect_str}' (expected '{DJEV_DIALECT_TYPESAFE_SYSTEMONE}', '{DJEV_DIALECT_OPENROUTER_DECISIONS}', or '{DJEV_DIALECT_LOCAL_EVALUATE}')",
                spec.id
            )));
        }
    }
    if let Some(timeout_ms) = spec.timeout_ms
        && !(50..=60_000).contains(&timeout_ms)
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' timeout_ms must be within 50..=60000 (got {timeout_ms})",
            spec.id
        )));
    }
    if let Some(ref fb) = spec.fallback_id {
        validate_identifier(fb, "fallback cerebellum")?;
        if fb == &spec.id {
            return Err(EmbodiedError::InvalidArgument(format!(
                "cerebellum '{}' cannot set fallback_id to itself",
                spec.id
            )));
        }
    }
    Ok(())
}

/// Validates a [`BodyHandshake`] according to `om-body/0-beta` and Spec 0020 strict schema rules.
pub fn validate_body_handshake(handshake: &BodyHandshake, max_tools: usize) -> Result<()> {
    if handshake.protocol_version != BODY_PROTOCOL_VERSION {
        return Err(EmbodiedError::Incompatible(format!(
            "unsupported Body protocol version '{}' (expected '{BODY_PROTOCOL_VERSION}')",
            handshake.protocol_version
        )));
    }
    validate_identifier(&handshake.body_id, "body")?;
    if handshake.display_name.trim().is_empty() {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake requires non-empty display_name".to_owned(),
        ));
    }
    if let Some(ref default_activity) = handshake.default_activity
        && default_activity.trim().is_empty()
    {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake default_activity must not be blank when supplied".to_owned(),
        ));
    }
    if let Some(ref schema) = handshake.directive_params_schema {
        validate_directive_params_schema(schema)?;
    }
    if handshake.supported_action_modes.is_empty() {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake must declare at least one supported_action_mode".to_owned(),
        ));
    }
    if handshake
        .supported_action_modes
        .contains(&ActionMode::ActionChunk)
    {
        let Some(ref space) = handshake.action_space_spec else {
            return Err(EmbodiedError::InvalidArgument(
                "body.handshake supporting action_chunk must include action_space_spec".to_owned(),
            ));
        };
        if space.action_space_id.trim().is_empty()
            || space.dimensions.is_empty()
            || space.horizon == 0
        {
            return Err(EmbodiedError::InvalidArgument(
                "action_space_spec requires non-empty action_space_id, dimensions, and horizon > 0"
                    .to_owned(),
            ));
        }
    }
    if handshake.domain_tools.len() > max_tools {
        return Err(EmbodiedError::LimitExceeded(format!(
            "body '{}' declared {} domain_tools exceeding max_tools_per_body ({max_tools})",
            handshake.body_id,
            handshake.domain_tools.len()
        )));
    }
    for tool in &handshake.domain_tools {
        if !proto::capability::is_valid_capability_name(&tool.name) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "invalid Body domain_tool name '{}'",
                tool.name
            )));
        }
        // Spec 0020: enforce strict `"additionalProperties": false` on every object tool schema.
        let strict_ok = tool
            .params_schema
            .get("additionalProperties")
            .and_then(Value::as_bool)
            == Some(false);
        if !strict_ok {
            return Err(EmbodiedError::InvalidArgument(format!(
                "Body domain_tool '{}' params_schema must declare \"additionalProperties\": false",
                tool.name
            )));
        }
    }
    validate_tool_blob_inputs(&handshake.domain_tools, &handshake.tool_blob_inputs)?;
    for skill in &handshake.skills {
        if !proto::skill::is_valid_skill_name(&skill.name) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "invalid Body skill name '{}'",
                skill.name
            )));
        }
        if skill.description.trim().is_empty()
            || skill.description.chars().count() > proto::skill::MAX_SKILL_DESCRIPTION_CHARS
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "invalid Body skill '{}' description length",
                skill.name
            )));
        }
        proto::validate_interface_requirements(&skill.requires).map_err(|reason| {
            EmbodiedError::InvalidArgument(format!(
                "invalid Body skill '{}' requires: {reason}",
                skill.name
            ))
        })?;
    }
    Ok(())
}

fn validate_directive_params_schema(schema: &Value) -> Result<()> {
    if !schema.is_object() {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake directive_params_schema must be a JSON object".to_owned(),
        ));
    }
    let encoded_len = serde_json::to_vec(schema).map_or(usize::MAX, |b| b.len());
    if encoded_len > MAX_HANDSHAKE_SCHEMA_BYTES {
        return Err(EmbodiedError::LimitExceeded(format!(
            "body.handshake directive_params_schema exceeds {MAX_HANDSHAKE_SCHEMA_BYTES} bytes"
        )));
    }
    #[cfg(feature = "host")]
    if let Err(err) = jsonschema::options().build(schema) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "body.handshake directive_params_schema is not a valid JSON Schema: {err}"
        )));
    }
    Ok(())
}

fn validate_tool_blob_inputs(
    domain_tools: &[CapabilitySpec],
    tool_blob_inputs: &[ToolBlobInputSpec],
) -> Result<()> {
    let mut seen_blob_inputs = std::collections::BTreeSet::new();
    for spec in tool_blob_inputs {
        let Some(tool) = domain_tools.iter().find(|tool| tool.name == spec.tool_name) else {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs references unknown domain_tool '{}'",
                spec.tool_name
            )));
        };
        if spec.arg_name.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs for '{}' requires non-empty arg_name",
                spec.tool_name
            )));
        }
        if !seen_blob_inputs.insert((spec.tool_name.as_str(), spec.arg_name.as_str())) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "duplicate tool_blob_inputs binding for '{}.{}'",
                spec.tool_name, spec.arg_name
            )));
        }
        let arg_type = tool
            .params_schema
            .get("properties")
            .and_then(|props| props.get(&spec.arg_name))
            .and_then(|prop| prop.get("type"))
            .and_then(Value::as_str);
        if arg_type != Some("string") {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs '{}.{}' must match a string property in params_schema",
                spec.tool_name, spec.arg_name
            )));
        }
        if let Some(max_bytes) = spec.max_bytes
            && (max_bytes == 0 || max_bytes > MAX_TOOL_BLOB_INPUT_BYTES)
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs '{}.{}' max_bytes must be within 1..={MAX_TOOL_BLOB_INPUT_BYTES}",
                spec.tool_name, spec.arg_name
            )));
        }
    }
    Ok(())
}

/// Checks whether a Cerebellum is contractually compatible with a Body handshake and returns the
/// negotiated [`ActionMode`] when compatible.
pub fn resolve_compatible_action_mode(
    body: &BodyHandshake,
    cerebellum: &CerebellumSpec,
) -> Result<ActionMode> {
    let common_mode = body
        .supported_action_modes
        .iter()
        .copied()
        .find(|mode| cerebellum.supported_action_modes.contains(mode))
        .ok_or_else(|| {
            let body_modes = body
                .supported_action_modes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let cereb_modes = cerebellum
                .supported_action_modes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            EmbodiedError::Incompatible(format!(
                "body '{}' modes ({body_modes}) have no overlap with cerebellum '{}' modes ({cereb_modes})",
                body.body_id, cerebellum.id
            ))
        })?;

    if common_mode == ActionMode::ActionChunk {
        let body_space = body
            .action_space_spec
            .as_ref()
            .map_or("", |s| s.action_space_id.as_str());
        if let Some(ref cereb_space) = cerebellum.action_space_id
            && cereb_space != body_space
        {
            return Err(EmbodiedError::Incompatible(format!(
                "action_space_id mismatch: body '{}' declares '{body_space}' but cerebellum '{}' requires '{cereb_space}'",
                body.body_id, cerebellum.id
            )));
        }
    }

    Ok(common_mode)
}

/// Truncates `raw` cleanly on a UTF-8 character boundary to at most `max_bytes`, strips ASCII
/// control characters (keeping `\n` and `\t`), and neutralizes closing telemetry tags so untrusted
/// external Bodies cannot escape `<untrusted_body_telemetry>`.
#[must_use]
pub fn sanitize_untrusted_text(raw: &str, max_bytes: usize) -> String {
    let neutralized = neutralize_telemetry_tags(raw);
    let mut cleaned = String::with_capacity(neutralized.len().min(max_bytes));
    for ch in neutralized.chars() {
        let mapped = if ch.is_control() && ch != '\n' && ch != '\t' {
            ' '
        } else {
            ch
        };
        if cleaned.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        cleaned.push(mapped);
    }
    cleaned
}

fn neutralize_telemetry_tags(raw: &str) -> String {
    const CLOSE_TAG: &str = "</untrusted_body_telemetry";
    const OPEN_TAG: &str = "<untrusted_body_telemetry";

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0;
    let bytes = raw.as_bytes();
    while cursor < raw.len() {
        if bytes[cursor] == b'<' {
            let tail = &raw[cursor..];
            if tail
                .get(..CLOSE_TAG.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CLOSE_TAG))
            {
                out.push_str("< ");
                out.push_str(&raw[cursor + 1..cursor + CLOSE_TAG.len()]);
                cursor += CLOSE_TAG.len();
                continue;
            }
            if tail
                .get(..OPEN_TAG.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(OPEN_TAG))
            {
                out.push_str("< ");
                out.push_str(&raw[cursor + 1..cursor + OPEN_TAG.len()]);
                cursor += OPEN_TAG.len();
                continue;
            }
        }
        if let Some(ch) = raw[cursor..].chars().next() {
            out.push(ch);
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Wraps untrusted external Body text inside explicit prompt-injection boundary tags.
#[must_use]
pub fn wrap_untrusted_body_telemetry(body_id: &str, content: &str, max_bytes: usize) -> String {
    let safe_id = sanitize_group_segment(body_id);
    let prefix = format!("<untrusted_body_telemetry body=\"{safe_id}\">\n");
    let suffix = "\n</untrusted_body_telemetry>";
    let budget = max_bytes.saturating_sub(prefix.len() + suffix.len());
    let body = sanitize_untrusted_text(content, budget);
    format!("{prefix}{body}{suffix}")
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}
