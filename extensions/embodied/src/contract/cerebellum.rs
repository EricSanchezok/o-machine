// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Remote System-1 Cerebellum policy interface DTOs (`CerebellumSpec`, step request/response,
//! discrete options, decision axes, confidence, and escalation envelopes).

use std::collections::BTreeMap;
use std::fmt;

use proto::event::Priority;
use proto::{Map, ReasoningEffort, Value};
use serde::{Deserialize, Serialize};

use super::wire::BodyProjectionTopic;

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

const fn default_true() -> bool {
    true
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionAxisSpec {
    /// Unique axis name (e.g. `"speed_mode"`, `"grip_force"`).
    pub name: String,
    /// Natural-language evaluation prompt for this axis.
    pub instructions: String,
    /// Allowed choice key -> human-readable choice description.
    pub choices: BTreeMap<String, String>,
    /// Optional minimum commitment window in milliseconds before switching this axis on weak margin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_hold_ms: Option<u64>,
    /// Optional probability margin `(p_new - p_current)` required to switch during `min_hold_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_margin: Option<f32>,
}

/// Run-length compressed summary of recent Cerebellum decisions under the active `directive_revision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CerebellumTrajectoryRun {
    /// Selected primary option identifier for this run.
    pub action_id: String,
    /// Committed auxiliary axis choices active during this run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub axis_choices: BTreeMap<String, String>,
    /// Number of consecutive ticks in this run.
    pub tick_count: u32,
    /// Wall-clock span from first to last tick in this run (milliseconds).
    pub span_ms: u64,
    /// Age of the last tick in this run relative to the current request (milliseconds).
    pub ended_age_ms: u64,
    /// Most recent execution acknowledgement status observed for this run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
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
    /// Structured descriptions and urgency metadata of available escalation topics.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub topics: BTreeMap<String, BodyProjectionTopic>,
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
    /// Compressed recent decision trajectory under the active directive (oldest -> newest).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_steps: Vec<CerebellumTrajectoryRun>,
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
    /// Optional per-axis probability distributions (`axis_name -> (choice -> probability)`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub axis_probabilities: BTreeMap<String, BTreeMap<String, f32>>,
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

/// Provider token-usage measurements returned by a remote Cerebellum step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CerebellumUsage {
    /// Model identifier returned by the endpoint.
    pub model: String,
    /// Provider-reported total input tokens consumed.
    pub input_tokens: u64,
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
