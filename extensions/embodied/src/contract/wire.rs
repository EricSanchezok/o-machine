// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! External Body Adapter wire protocol (`om-body/0-beta`) and Body Registry DTOs.

use std::collections::BTreeMap;

use proto::capability::CapabilitySpec;
use proto::{Map, Value};
use serde::{Deserialize, Serialize};

use super::cerebellum::{
    ActionMode, ActiveExecution, DecisionAxisSpec, DiscreteOption, EscalationUrgency, NamedTensor,
    SensoryCue,
};
use super::session::Directive;

const fn default_stream_rate_hz() -> u32 {
    5
}

const fn default_body_max_rate_hz() -> u32 {
    10
}

pub(crate) const fn default_body_transport() -> BodyTransportSpec {
    BodyTransportSpec::ReverseWs
}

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
    /// Whether this Body is enabled (`false` prevents connector spawn and rejects inbound sessions
    /// without deleting config, Reverse-WS tokens, or vault secrets).
    #[serde(default = "default_true")]
    pub enabled: bool,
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

/// Supporting file bundled alongside `SKILL.md` inside a [`BodySkillSpec`] (such as
/// `references/*.md` or `scripts/*.py`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodySkillFileSpec {
    /// Relative POSIX path inside the skill directory (e.g. `"references/combat.md"` or `"scripts/mc_toolkit.py"`).
    pub path: String,
    /// UTF-8 file content uploaded verbatim to `BlobStore`.
    pub content: String,
    /// Preserves executable bit (`0o755`) when synced to `$OMACHINE_SKILLS_DIR/<skill>/<path>`.
    #[serde(default)]
    pub executable: bool,
}

/// Multi-file Skill handbook declared by a Body on handshake (mounted as an ephemeral remote
/// `Skill` via `UpcallKind::Skill`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodySkillSpec {
    /// `agentskills.io`-valid lowercase skill name (`[a-z0-9-]`).
    pub name: String,
    /// Concise Tier-1 summary (`<= 1024` chars).
    pub description: String,
    /// Markdown body written as `SKILL.md` (optional only when `files` already includes `SKILL.md`).
    #[serde(default)]
    pub content: String,
    /// Optional supporting files (`references/*`, `scripts/*`, etc.) bundled in this skill tree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<BodySkillFileSpec>,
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
    /// Optional maximum raw blob size in bytes (defaults to `DEFAULT_TOOL_BLOB_INPUT_MAX_BYTES`,
    /// capped at `MAX_TOOL_BLOB_INPUT_BYTES`).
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
    /// Must equal `BODY_PROTOCOL_VERSION` (`"om-body/0-beta"`).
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
    /// Optional portable capability interface prerequisites required on the same Bot for this
    /// Body's dynamic domain-tool group to be active (for example `workspace@1.0` `exec` when any
    /// domain tool uses `InvocationSurface::CliOnly`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<proto::InterfaceRequirement>,
    /// Action modes supported by this Body.
    pub supported_action_modes: Vec<ActionMode>,
    /// Whether this Body accepts `body.projection_context` frames and tags `body.perception.projection`
    /// with `directive_revision` (decoupled from `default_activity`).
    #[serde(default)]
    pub supports_projection_context: bool,
    /// Optional autonomous default activity started when an unlocked lease begins or a directive TTL expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_activity: Option<String>,
    /// Optional static domain intuition declared by the Body and prepended verbatim to the
    /// KV-cached Cerebellum prompt prefix outside `<untrusted_body_telemetry>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_guidance: Option<String>,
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
    /// Domain tool names that mutate non-physical state (e.g. chat, memory, blueprint drafts)
    /// without actuating body motors and therefore need not suspend S1 motion or fail on motor-control revisions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub non_actuating_tools: Vec<String>,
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

/// Structured escalation topic published by a Body inside [`BodyProjection::topics`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyProjectionTopic {
    /// Concise factual evidence describing why the Cerebellum may raise this topic.
    pub summary: String,
    /// Escalation urgency when this topic is selected (defaults to [`EscalationUrgency::Normal`]).
    #[serde(default)]
    pub urgency: EscalationUrgency,
    /// Whether selecting this topic should halt active Cerebellum actuation while notifying the Brain.
    #[serde(default)]
    pub halt_cerebellum: bool,
}

impl BodyProjectionTopic {
    /// Creates a topic with explicit summary, urgency, and halt behavior.
    #[must_use]
    pub fn new(
        summary: impl Into<String>,
        urgency: EscalationUrgency,
        halt_cerebellum: bool,
    ) -> Self {
        Self {
            summary: summary.into(),
            urgency,
            halt_cerebellum,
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
    /// Stable topic identifier mapped to structured evidence, urgency, and halt semantics.
    #[serde(default)]
    pub topics: BTreeMap<String, BodyProjectionTopic>,
    /// Explicit opt-out from low-confidence / high-entropy Gate-2 escalation when a Body emits
    /// wide equal-value discrete menus and relies on explicit `topics` + stall detection.
    #[serde(default)]
    pub suppress_confidence_escalation: bool,
    /// Request early resumption of this directive after a physical Brain call
    /// has settled. Never interrupts an actuator or selects a response.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub request_directive_resume: bool,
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
    /// Highest `Utterance.sequence` visible to the Brain when this tool call was generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialogue_watermark: Option<u64>,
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
    /// Optional `Utterance.sequence` surfaced directly inside this result (for example when the
    /// Body's local pre-commit `checkAction` gate intercepted a mutating tool on newer dialogue).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialogue_watermark: Option<u64>,
}

/// Asynchronous hard event pushed by Body (`body.event`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event_kind", rename_all = "snake_case")]
pub enum BodyEvent {
    /// An ordered batch of attributed public or private (`whisper`) speech.
    Dialogue {
        /// Stable on retry, unique to this source.
        batch_id: String,
        /// Ordered lines, including channel, relevance, and scene when each arrived.
        lines: Vec<Utterance>,
        /// More input already exists. Hold irreversible changes until the tail arrives.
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
        /// Optional inline media frame (used over `stdio` transport when binary `OMBF` is unavailable).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<MediaFrameRef>,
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
        /// Optional per-alert cooldown override in seconds (`0..=3600`, clamped server-side).
        /// When omitted (`None`), `EscalationGate` applies `runtime_config.escalation_cooldown_secs`.
        /// Discrete external state-transition alerts (e.g. turn handoffs, action requests) set a
        /// short value (such as `1`) so consecutive events are not swallowed by the global sensor
        /// cooldown while keeping continuous condition alerts (`low_health_danger`, etc.) throttled.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cooldown_secs: Option<u64>,
        /// Concise summary.
        summary: String,
        /// Optional `frame_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
        /// Optional inline media frame (used over `stdio` transport when binary `OMBF` is unavailable).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<MediaFrameRef>,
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

pub(crate) const fn default_true() -> bool {
    true
}

/// Visibility channel of an attributed [`Utterance`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogueChannel {
    /// Shared channel visible to other participants in the world.
    #[default]
    Public,
    /// Direct private message between one counterparty (`peer` / `speaker`) and the avatar.
    Whisper,
}

/// Attributed conversation line received by one Body. All content fields are untrusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Utterance {
    /// Strictly monotonic receipt order within this connection (shared across public & whisper).
    pub sequence: u64,
    /// Receipt time at the source (Unix ms).
    pub received_at_ms: i64,
    /// Visibility scope of this utterance (`public` or `whisper`).
    #[serde(default)]
    pub channel: DialogueChannel,
    /// Direct counterparty identifier when `channel == DialogueChannel::Whisper`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// Speaker as observed, without an implied permission grant.
    pub speaker: String,
    /// Redacted original utterance.
    pub text: String,
    /// Whether this utterance is directly relevant to the agent for pre-commit `checkAction`
    /// dialogue gating (defaults to `true`).
    #[serde(default = "default_true")]
    pub relevant: bool,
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
    /// Fire-and-forget System-2 Brain activity milestone (`thinking` / `tool_running` /
    /// `responding` / `idle`) forwarded strictly as one-way sideband telemetry.
    #[serde(rename = "body.activity")]
    Activity(BodyActivityEvent),
}

/// Maximum character length of [`BodyActivityEvent::tool_hint`].
pub const MAX_ACTIVITY_TOOL_HINT_CHARS: usize = 80;

/// Coarse-grained System-2 Brain inference phase forwarded over `body.activity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyActivityPhase {
    /// Brain turn is active and deliberating (or digesting tool output).
    Thinking,
    /// Brain has an in-flight capability call.
    ToolRunning,
    /// Brain is composing or sending its reply.
    Responding,
    /// Brain turn finished, cancelled, failed, or the Body lease detached.
    Idle,
}

/// Domain-agnostic one-way sideband Brain activity milestone (`body.activity`).
///
/// Carries only coarse phase transitions plus a scrubbed, non-secret `tool_hint` — never raw
/// reasoning text, transcripts, or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyActivityEvent {
    /// Current System-2 phase.
    pub phase: BodyActivityPhase,
    /// Active specialist Bot turn sequence when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// Canonical capability name when `phase == BodyActivityPhase::ToolRunning`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Scrubbed, non-secret short hint (`<= 80` chars) derived strictly from allowlisted fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_hint: Option<String>,
    /// Unix ms timestamp when the current turn started (if active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    /// Server-stamped Unix ms timestamp when this milestone was emitted.
    pub timestamp_ms: i64,
}
