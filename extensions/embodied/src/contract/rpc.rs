// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable Control Plane RPC request/response DTOs and strongly-typed `SignalBus`
//! payload structs for `om-ext-embodied` (`<namespace>.*`).

use std::collections::BTreeMap;
use std::fmt;

use proto::control::DoctorCheck;
use proto::identity::FieldPatch;
use proto::{BlobId, BotId, ReasoningEffort, Value};
use serde::{Deserialize, Serialize};

use super::{
    ActionMode, ActiveExecution, BodyHandshake, BodySpec, BodyTransportSpec, CerebellumDraftSpec,
    CerebellumProtocol, CerebellumSummary, DiscreteOption, EscalationUrgency, HysteresisHint,
    NamedTensor, SensoryCue, SessionSnapshot, SessionState, SessionTraceEntry,
    default_body_transport, default_true,
};

// ---------------------------------------------------------------------------
// Control Plane RPC DTOs (`<namespace>.*`)
// ---------------------------------------------------------------------------

/// Summary entry combining persisted [`BodySpec`] with live online / session status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodySummary {
    /// Persisted specification.
    pub spec: BodySpec,
    /// Whether a Reverse-WS Bearer token hash is configured for this Body.
    pub has_token: bool,
    /// Sorted names of Vault-encrypted `stdio` secret environment variables (values never echoed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env_keys: Vec<String>,
    /// Whether the Body transport is currently connected.
    pub online: bool,
    /// Live handshake metadata when connected (or cached during disconnect grace window).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handshake: Option<BodyHandshake>,
    /// Current mounted dynamic `CapabilityGroup` raw name (`b_<slug>`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_group_name: Option<String>,
    /// Current session state snapshot.
    pub session: SessionSnapshot,
    /// Disconnect grace deadline (Unix ms) when offline but still retaining dynamic group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_expires_at_ms: Option<i64>,
}

/// Status report returned by `<ns>.status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbodiedStatusReport {
    /// Authoritative `SourceId` of this extension daemon.
    pub source_id: String,
    /// Active Control Plane namespace (e.g. `"embodied"` or `"embodied-lab"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_namespace: Option<String>,
    /// Latest applied host declarative `[config]` revision (`0` when standalone).
    #[serde(default)]
    pub config_revision: u64,
    /// Active reverse WebSocket bound listen address (`None` if disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_listen_addr: Option<String>,
    /// Base raw capability group name (`"body"` -> `ext_embodied_body__*`).
    pub base_group: String,
    /// Number of registered remote Cerebellums.
    pub cerebellum_count: usize,
    /// Number of registered Bodies.
    pub body_count: usize,
    /// Number of currently online Bodies.
    pub online_body_count: usize,
    /// Number of currently attached Body sessions.
    pub active_session_count: usize,
    /// Number of mounted dynamic per-Body capability groups.
    pub dynamic_group_count: usize,
    /// Global per-`ActionMode` default Cerebellum bindings.
    pub mode_defaults: BTreeMap<ActionMode, String>,
    /// Active runtime configuration summary.
    pub disconnect_grace_secs: u64,
    /// Default max cadence (Hz).
    pub default_max_rate_hz: u32,
    /// Whether global `force_require_safety_unlock` override is enabled.
    pub force_require_safety_unlock: bool,
}

/// Config validation and readiness report returned by `<ns>.test_config` (backs `ext.config.test`
/// and `om embodied doctor`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedConfigTestReport {
    /// Whether runtime configuration is valid and operational.
    pub ok: bool,
    /// Bound reverse WebSocket address, if enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_listen_addr: Option<String>,
    /// Concise human-readable status message.
    pub message: String,
    /// Ordered structured diagnostic checks (aligned with `proto::DoctorCheck`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<DoctorCheck>,
}

/// Optional filters for `<ns>.cerebellum.list`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CerebellumListRequest {
    /// Filter by wire protocol family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<CerebellumProtocol>,
    /// Filter by supported [`ActionMode`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_mode: Option<ActionMode>,
}

/// Response for `<ns>.cerebellum.list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumListResponse {
    /// Sorted registered Cerebellums.
    pub cerebellums: Vec<CerebellumSummary>,
    /// Mode-level default bindings.
    pub mode_defaults: BTreeMap<ActionMode, String>,
}

/// Request for `<ns>.cerebellum.get` / `remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CerebellumIdRequest {
    /// Target Cerebellum identifier.
    pub id: String,
}

/// Request for `<ns>.cerebellum.test`: probes either a registered Cerebellum (`id`) or an unsaved
/// draft configuration (`draft`), mutually exclusive (manual redacted `Debug`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CerebellumTestRequest {
    /// Probe an existing registered Cerebellum by ID (mutually exclusive with `draft`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Probe an unsaved draft configuration before saving (mutually exclusive with `id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<CerebellumDraftSpec>,
}

impl CerebellumTestRequest {
    /// Creates a probe request targeting a saved Cerebellum `id`.
    #[must_use]
    pub fn by_id(id: impl Into<String>) -> Self {
        Self {
            id: Some(id.into()),
            draft: None,
        }
    }

    /// Creates a probe request targeting an unsaved draft configuration.
    #[must_use]
    pub const fn by_draft(draft: CerebellumDraftSpec) -> Self {
        Self {
            id: None,
            draft: Some(draft),
        }
    }
}

impl fmt::Debug for CerebellumTestRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumTestRequest")
            .field("id", &self.id)
            .field("draft", &self.draft)
            .finish()
    }
}

/// Partial update request for `<ns>.cerebellum.patch` (manual redacted `Debug` for `api_key`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CerebellumPatchRequest {
    /// Existing Cerebellum identifier to patch.
    pub id: String,
    /// Optional replacement wire protocol driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<CerebellumProtocol>,
    /// Optional replacement or removal (`null`) of `display_name`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub display_name: FieldPatch<String>,
    /// Optional replacement HTTP(S) endpoint URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Optional replacement or removal (`null`) of `model`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub model: FieldPatch<String>,
    /// Optional replacement supported action modes list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_action_modes: Option<Vec<ActionMode>>,
    /// Optional vision support toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// Optional replacement or removal (`null`) of `action_space_id`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub action_space_id: FieldPatch<String>,
    /// Optional stateful session toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stateful_session: Option<bool>,
    /// Optional replacement or removal (`null`) of `timeout_ms`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub timeout_ms: FieldPatch<u64>,
    /// Optional replacement or removal (`null`) of `max_tokens`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub max_tokens: FieldPatch<u32>,
    /// Optional replacement or removal (`null`) of normalized `reasoning_effort`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub reasoning_effort: FieldPatch<ReasoningEffort>,
    /// Optional replacement or removal (`null`) of `fallback_id`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub fallback_id: FieldPatch<String>,
    /// Optional write-only replacement API key stored exclusively in `EmbodiedVault`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Clear any stored API key from `EmbodiedVault`.
    #[serde(default)]
    pub clear_api_key: bool,
    /// Optional replacement or removal (`null`) of custom `auth_header_name`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub auth_header_name: FieldPatch<String>,
    /// Optional partial `extra` key updates (`Some(v)` upserts, `None` deletes key).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Option<Value>>,
    /// Optional `ActionMode` to promote this Cerebellum as global mode default for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_default_for_mode: Option<ActionMode>,
    /// Optional `ActionMode` whose global default binding should be cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_default_for_mode: Option<ActionMode>,
}

impl fmt::Debug for CerebellumPatchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumPatchRequest")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("endpoint", &self.endpoint)
            .field("has_api_key", &self.api_key.is_some())
            .field("clear_api_key", &self.clear_api_key)
            .finish_non_exhaustive()
    }
}

/// Response for `<ns>.cerebellum.remove` / `<ns>.body.remove` / `<ns>.body.token_revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveResponse {
    /// Target identifier.
    pub id: String,
    /// `true` if existed and removed.
    pub removed: bool,
}

/// Optional filters for `<ns>.body.list`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyListRequest {
    /// Filter by current live connection state (`Some(true)` = online only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    /// Filter by enabled toggle (`Some(true)` = enabled only, `Some(false)` = disabled only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Filter by session state machine phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SessionState>,
    /// Filter by currently bound specialist `BotId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
}

/// Response for `<ns>.body.list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyListResponse {
    /// Sorted registered Bodies matching optional filters.
    pub bodies: Vec<BodySummary>,
}

/// Request for `<ns>.body.get` / `remove` / `token_create` / `token_revoke` / `session.inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyIdRequest {
    /// Target Body identifier.
    pub body_id: String,
}

/// Request for `<ns>.body.upsert` (manual redacted `Debug` for write-only `secret_env`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
pub struct BodyUpsertRequest {
    /// Unique Body identifier.
    pub body_id: String,
    /// Optional human-friendly display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Transport configuration (defaults to `ReverseWs` when omitted).
    #[serde(default = "default_body_transport")]
    pub transport: BodyTransportSpec,
    /// Whether this Body is enabled (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional write-only `stdio` secret environment variables stored encrypted in `EmbodiedVault`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env: Option<BTreeMap<String, String>>,
    /// Delete any stored `stdio` secret environment variables for this Body from `EmbodiedVault`.
    #[serde(default)]
    pub clear_secret_env: bool,
    /// Optional default Cerebellum binding (`None` leaves unchanged or unset on create).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cerebellum_id: Option<String>,
    /// Explicitly disable Cerebellum (Brain-only mode).
    #[serde(default)]
    pub cerebellum_disabled: bool,
    /// Operator override forcing safety lock on attach.
    #[serde(default)]
    pub force_require_safety_unlock: bool,
    /// Optional hysteresis override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hysteresis_override: Option<HysteresisHint>,
    /// Optional cadence cap override (Hz).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rate_hz_override: Option<u32>,
}

impl Default for BodyUpsertRequest {
    fn default() -> Self {
        Self {
            body_id: String::new(),
            display_name: None,
            transport: BodyTransportSpec::ReverseWs,
            enabled: true,
            secret_env: None,
            clear_secret_env: false,
            default_cerebellum_id: None,
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
        }
    }
}

impl fmt::Debug for BodyUpsertRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secret_keys: Vec<&str> = self
            .secret_env
            .as_ref()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        f.debug_struct("BodyUpsertRequest")
            .field("body_id", &self.body_id)
            .field("display_name", &self.display_name)
            .field("transport", &self.transport)
            .field("enabled", &self.enabled)
            .field("secret_env_keys", &secret_keys)
            .field("clear_secret_env", &self.clear_secret_env)
            .finish_non_exhaustive()
    }
}

/// Partial update request for `<ns>.body.patch` preserving omitted fields (manual redacted `Debug`).
#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyPatchRequest {
    /// Existing Body identifier to patch.
    pub body_id: String,
    /// Optional replacement or removal (`null`) of `display_name`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub display_name: FieldPatch<String>,
    /// Optional replacement transport configuration (restarts supervised connector if changed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<BodyTransportSpec>,
    /// Optional hot-enable or disable toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Optional write-only `stdio` secret env entries to upsert in `EmbodiedVault` (preserving untouched keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env: Option<BTreeMap<String, String>>,
    /// Specific `stdio` secret env keys to delete from `EmbodiedVault`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_secret_env: Vec<String>,
    /// Delete all stored `stdio` secret env entries for this Body from `EmbodiedVault`.
    #[serde(default)]
    pub clear_secret_env: bool,
    /// Optional replacement or removal (`null`) of default Cerebellum binding.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub default_cerebellum_id: FieldPatch<String>,
    /// Optional toggle for explicit Brain-only mode (`cerebellum_disabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_disabled: Option<bool>,
    /// Optional operator safety-unlock override toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_require_safety_unlock: Option<bool>,
    /// Optional replacement or removal (`null`) of hysteresis override.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub hysteresis_override: FieldPatch<HysteresisHint>,
    /// Optional replacement or removal (`null`) of max cadence cap (Hz).
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub max_rate_hz_override: FieldPatch<u32>,
}

impl fmt::Debug for BodyPatchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secret_keys: Vec<&str> = self
            .secret_env
            .as_ref()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        f.debug_struct("BodyPatchRequest")
            .field("body_id", &self.body_id)
            .field("transport", &self.transport)
            .field("enabled", &self.enabled)
            .field("secret_env_keys", &secret_keys)
            .field("unset_secret_env", &self.unset_secret_env)
            .field("clear_secret_env", &self.clear_secret_env)
            .finish_non_exhaustive()
    }
}

/// Request for `<ns>.body.set_enabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodySetEnabledRequest {
    /// Target Body identifier.
    pub body_id: String,
    /// `true` to enable (spawn connector / accept inbound sessions), `false` to disable immediately.
    pub enabled: bool,
}

/// Request for `<ns>.body.bind_cerebellum`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyBindCerebellumRequest {
    /// Target Body identifier.
    pub body_id: String,
    /// Target Cerebellum ID (`None` or `"none"` switches Body to explicit Brain-only mode).
    #[serde(default)]
    pub cerebellum_id: Option<String>,
}

/// Response for `<ns>.body.token_create` (manual redacted `Debug` for `bearer_token`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyTokenCreateResponse {
    /// Target Body identifier.
    pub body_id: String,
    /// Plaintext Bearer token shown **once** to the operator (only salted SHA-256 hash is stored).
    pub bearer_token: String,
    /// Suggested Reverse-WS endpoint URL if listener is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
}

impl fmt::Debug for BodyTokenCreateResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BodyTokenCreateResponse")
            .field("body_id", &self.body_id)
            .field("bearer_token", &"[REDACTED]")
            .field("ws_url", &self.ws_url)
            .finish()
    }
}

/// Request for `<ns>.body.unlock` / `<ns>.body.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodySafetyLockRequest {
    /// Target Body identifier.
    pub body_id: String,
    /// Optional operator reason recorded in audit logs and signal payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request for read-only Control Plane `<ns>.body.sense`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodySenseRpcRequest {
    /// Target online Body identifier.
    pub body_id: String,
    /// Capture fresh media frames and upload them into `/v1/blobs` (consumable via `blob.presign`).
    #[serde(default)]
    pub include_media: bool,
    /// Optional subset of Body `media_streams` stream IDs to capture.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_ids: Vec<String>,
}

/// Uploaded visual/media frame descriptor returned by `<ns>.body.sense`.
///
/// Clients can pass `blob_id` directly to Spec 0026 `blob.presign` to obtain a short-lived
/// browser-native `?ticket=` URL for `<img>` / `<video>` rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedSenseFrame {
    /// Body-declared media stream identifier (e.g. `"primary_rgb"`, `"wrist_rgb"`).
    pub stream_id: String,
    /// Frame identifier assigned by the Body Adapter.
    pub frame_id: String,
    /// Content-addressed [`BlobId`] stored in `oms` `/v1/blobs`.
    pub blob_id: BlobId,
    /// MIME type (e.g. `"image/jpeg"`, `"image/png"`).
    pub mime: String,
    /// Optional pixel width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional pixel height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Exact uploaded byte length.
    pub size_bytes: u64,
    /// Capture timestamp reported by the Body (Unix ms).
    pub timestamp_ms: i64,
}

/// Response for read-only Control Plane `<ns>.body.sense`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodySenseRpcResponse {
    /// Target Body identifier.
    pub body_id: String,
    /// Monotonic Body perception sequence number.
    pub sequence: u64,
    /// Body-reported capture timestamp (Unix ms).
    pub timestamp_ms: i64,
    /// Human/model-readable summary text from the Body (untrusted external telemetry).
    #[serde(default)]
    pub summary_text: String,
    /// Arbitrary structured telemetry state JSON from the Body.
    #[serde(default)]
    pub state: Value,
    /// Named numerical tensors (`proprioception`, `joint_positions`, etc.).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tensors: Vec<NamedTensor>,
    /// Captured media frames uploaded to `/v1/blobs` (populated when `include_media == true`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<EmbodiedSenseFrame>,
    /// Frame IDs that could not be resolved or uploaded from the Body media buffer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_frames: Vec<String>,
    /// Read-only ambient sensory cues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<SensoryCue>,
    /// Currently executing Body action, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_execution: Option<ActiveExecution>,
    /// Discrete action options offered by the Body, if applicable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DiscreteOption>,
}

/// Optional filters for `<ns>.session.list`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionListRequest {
    /// Filter by current Body online connectivity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    /// Filter by session state machine phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SessionState>,
    /// Filter by bound specialist `BotId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
}

/// Response for `<ns>.session.list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionListResponse {
    /// Sorted live session snapshots matching optional filters.
    pub sessions: Vec<SessionSnapshot>,
}

/// Request for `<ns>.session.trace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTraceRequest {
    /// Target Body identifier.
    pub body_id: String,
    /// Maximum number of entries to return (`1..=4096`, default `50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Optional exclusive lower bound returning only ticks with `step_sequence > after_step_sequence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_step_sequence: Option<u64>,
}

/// Response for `<ns>.session.trace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTraceResponse {
    /// Target Body identifier.
    pub body_id: String,
    /// Chronologically ordered trace entries (`oldest -> newest`).
    pub entries: Vec<SessionTraceEntry>,
    /// Highest `step_sequence` currently present in `SessionRecorder` (`0` when empty).
    #[serde(default)]
    pub latest_step_sequence: u64,
    /// `true` when additional newer/older entries exist beyond `limit`.
    #[serde(default)]
    pub has_more: bool,
}

/// Request for `<ns>.session.detach`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionDetachRequest {
    /// Target Body identifier.
    pub body_id: String,
    /// Optional human- or extension-supplied detach reason recorded in logs and signals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request for `<ns>.session.emergency_stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionEmergencyStopRequest {
    /// Target Body identifier (`None` emergency-stops ALL active Bodies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Operator or authorized safety-extension reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response for `<ns>.session.emergency_stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEmergencyStopResponse {
    /// Body IDs transitioned into `PausedByHuman` / stopped.
    pub stopped_bodies: Vec<String>,
}

// ---------------------------------------------------------------------------
// Strongly-Typed `SignalBus` Event DTOs (`<namespace>.*`)
// ---------------------------------------------------------------------------

/// Payload emitted on `<ns>.body.online`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedBodyOnlineSignal {
    /// Connected Body identifier.
    pub body_id: String,
    /// Human-readable display name from handshake.
    pub display_name: String,
    /// Optional pure display category label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    /// Whether the Body declared `require_safety_unlock = true`.
    pub require_safety_unlock: bool,
    /// Number of dynamic System-2 domain tools mounted for this Body.
    pub domain_tool_count: usize,
    /// Declared media stream identifiers available for `body.sense`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_stream_ids: Vec<String>,
    /// Connection timestamp (Unix ms).
    pub connected_at_ms: i64,
}

/// Payload emitted on `<ns>.body.offline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedBodyOfflineSignal {
    /// Disconnected Body identifier.
    pub body_id: String,
    /// Human-readable disconnect reason.
    pub reason: String,
    /// Configured dynamic-group disconnect grace window in seconds.
    pub grace_secs: u64,
    /// Disconnect timestamp (Unix ms).
    pub disconnected_at_ms: i64,
}

/// Lifecycle cause recorded on `<ns>.session.changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbodiedSessionChangeKind {
    /// Specialist Bot acquired the exclusive write lease (`attach`).
    Attached,
    /// Lease released (`detach`, `BotStatus::Closed`, or `TokenRevoked`).
    Detached,
    /// Active Brain `Directive` created or updated (`set_directive`).
    DirectiveUpdated,
    /// Cerebellum halted while retaining lease (`stop`, TTL expiry, or cerebellum unavailable).
    Stopped,
    /// Human takeover engaged (`PausedByHuman` via hardware event or `realtime.floor.changed`).
    HumanTakeover,
    /// Human takeover released (`PausedByHuman` -> `ReadyIdle`/`SafetyLocked`/`Detached`).
    HumanReleased,
    /// Underlying Body transport disconnected while retaining lease for grace window.
    Disconnected,
}

/// Payload emitted on `<ns>.session.changed` for zero-polling UI / CLI reactivity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedSessionChangedSignal {
    /// Target Body identifier.
    pub body_id: String,
    /// Concrete transition kind.
    pub change: EmbodiedSessionChangeKind,
    /// Resulting session state machine phase.
    pub state: SessionState,
    /// Bound specialist `BotId`, if leased.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_bot_id: Option<BotId>,
    /// Current safety lock flag (`true` = locked).
    pub safety_locked: bool,
    /// Current monotonic `directive_revision`.
    pub directive_revision: u64,
    /// Sanitized active directive intent preview, if a directive is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive_intent: Option<String>,
    /// Effective active Cerebellum ID, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_cerebellum_id: Option<String>,
    /// Optional hold or transition reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
    /// Transition timestamp (Unix ms).
    pub changed_at_ms: i64,
}

/// Payload emitted on `<ns>.session.escalated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedSessionEscalatedSignal {
    /// Target Body identifier.
    pub body_id: String,
    /// Bound specialist `BotId` notified via `bot.talk`, if attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_bot_id: Option<BotId>,
    /// Open escalation code (e.g. `"subtask_succeeded"`, `"low_confidence"`, `"directive_expired"`).
    pub code: String,
    /// Escalation urgency tier.
    pub urgency: EscalationUrgency,
    /// Whether this escalation halted active Cerebellum execution.
    pub halt_cerebellum: bool,
    /// Sanitized concise escalation reason.
    pub reason: String,
    /// Active `directive_revision` at escalation time.
    pub directive_revision: u64,
    /// Escalation timestamp (Unix ms).
    pub escalated_at_ms: i64,
}

/// Origin of an emergency hold or kill-switch event emitted on `<ns>.session.emergency`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbodiedEmergencySource {
    /// Operator or authorized safety extension invoked `<ns>.session.emergency_stop`.
    Operator,
    /// External Body Adapter raised a hardware/safety `BodyEvent::Emergency`.
    Body,
    /// `EscalationGate` or Cerebellum raised an `Urgent` escalation.
    Escalation,
}

/// Canonical unified payload emitted on `<ns>.session.emergency`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedSessionEmergencySignal {
    /// Target Body identifier.
    pub body_id: String,
    /// Originator of the emergency stop / hold.
    pub source: EmbodiedEmergencySource,
    /// Machine-readable emergency code (e.g. `"operator_emergency_stop"` or hazard code).
    pub code: String,
    /// Urgency tier (always `Urgent` for emergency events).
    pub urgency: EscalationUrgency,
    /// Always `true` for emergency halts.
    pub halt_cerebellum: bool,
    /// Sanitized human-readable emergency reason.
    pub reason: String,
    /// Monotonic `directive_revision` after halting actuation.
    pub directive_revision: u64,
    /// Emergency timestamp (Unix ms).
    pub triggered_at_ms: i64,
}

/// Payload emitted on `<ns>.session.safety_lock_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedSafetyLockChangedSignal {
    /// Target Body identifier.
    pub body_id: String,
    /// `true` if safety lock is now engaged, `false` if unlocked.
    pub locked: bool,
    /// Resulting session state machine phase.
    pub state: SessionState,
    /// Audit reason recorded for the lock transition.
    pub reason: String,
    /// Transition timestamp (Unix ms).
    pub changed_at_ms: i64,
}

/// Registry entity kind recorded on `<ns>.registry.changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbodiedRegistryEntity {
    /// Remote System-1 Cerebellum endpoint.
    Cerebellum,
    /// External Body Adapter registry entry.
    Body,
}

/// Registry mutation action recorded on `<ns>.registry.changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbodiedRegistryAction {
    /// Entry created or replaced (`upsert`).
    Upserted,
    /// Entry partially modified (`patch`).
    Patched,
    /// Entry deleted (`remove`).
    Removed,
    /// Body enabled (`body.set_enabled(true)`).
    Enabled,
    /// Body disabled (`body.set_enabled(false)`).
    Disabled,
    /// Body-to-Cerebellum binding updated (`bind_cerebellum`).
    Bound,
    /// Body Reverse-WS Bearer token minted (`token_create`).
    TokenCreated,
    /// Body Reverse-WS Bearer token revoked (`token_revoke`).
    TokenRevoked,
}

/// Payload emitted on `<ns>.registry.changed` whenever Cerebellum or Body metadata changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbodiedRegistryChangedSignal {
    /// Mutated registry entity kind.
    pub entity: EmbodiedRegistryEntity,
    /// Target Cerebellum ID or Body ID.
    pub id: String,
    /// Mutation action performed.
    pub action: EmbodiedRegistryAction,
    /// Mutation timestamp (Unix ms).
    pub changed_at_ms: i64,
}
