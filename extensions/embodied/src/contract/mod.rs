// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts, constants, validators, untrusted-telemetry sanitizers, Control
//! Plane RPC/Signal DTOs (`rpc`), and declarative JSON Schemas (`schema`) for `om-ext-embodied`,
//! shared identically across `oms-ext-embodied` (`host`), `om-embodied` (`client`), and
//! lightweight sibling extensions (`ext-client`).

pub mod cerebellum;
pub mod rpc;
pub mod schema;
pub mod session;
pub mod validation;
pub mod wire;

use thiserror::Error;

pub use cerebellum::*;
pub use rpc::*;
pub use schema::{control_service_spec, signal_specs};
pub use session::*;
pub use validation::*;
pub use wire::*;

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
/// Return built-in Cerebellum protocol presets and curated recommended models.
pub const CONTROL_CEREBELLUM_CATALOG: &str = "cerebellum.catalog";
/// Discover live decision models from a supported multi-model gateway (e.g. `OpenRouter`).
pub const CONTROL_CEREBELLUM_DISCOVER_MODELS: &str = "cerebellum.discover_models";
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
/// Hot-enable or disable a Body without deleting its config, Reverse-WS token, or vault secrets.
pub const CONTROL_BODY_SET_ENABLED: &str = "body.set_enabled";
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
/// Hard aggregate byte ceiling across all blob attachments in a single tool invocation (`16 MiB`).
pub const MAX_TOTAL_TOOL_BLOB_INPUT_BYTES: u64 = 16 * 1024 * 1024;
/// Hard ceiling on serialized JSON Schema byte size inside `body.handshake` (`64 KiB`).
pub const MAX_HANDSHAKE_SCHEMA_BYTES: usize = 64 * 1024;
/// Hard UTF-8 byte ceiling on Body-declared static Cerebellum guidance inside `body.handshake` (`16 KiB`).
pub const MAX_CEREBELLUM_GUIDANCE_BYTES: usize = 16 * 1024;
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
