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

/// High-level functional family of a [`CerebellumProtocol`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CerebellumProtocolCategory {
    /// Zero-output-token parallel decision model returning calibrated probabilities.
    Decision,
    /// Generative chat-completion LLM coerced into structured JSON output.
    Generative,
    /// Continuous trajectory action-chunk VLA service.
    ActionChunk,
    /// Canonical `CerebellumStepRequest` / `CerebellumStepResponse` pass-through HTTP service.
    Custom,
}

impl CerebellumProtocolCategory {
    /// Stable lowercase wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Generative => "generative",
            Self::ActionChunk => "action_chunk",
            Self::Custom => "custom",
        }
    }
}

impl fmt::Display for CerebellumProtocolCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire protocol spoken by a registered remote Cerebellum endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CerebellumProtocol {
    /// `OpenRouter` unified Decisions API (`POST /api/alpha/decisions`, multimodal `state` +
    /// `image_url`, 48+ decision models behind one endpoint).
    #[serde(rename = "openrouter_decisions")]
    OpenRouterDecisions,
    /// `TypeSafe` AI `SystemOne` API (`POST /v1/systemone`, e.g. `jev-latest`).
    #[serde(rename = "typesafe_systemone")]
    TypeSafeSystemOne,
    /// Google Gemini Decisions API (`POST /v1beta/decisions`, e.g. `gemini-decision-1`,
    /// `x-goog-api-key`, native multimodal `input`).
    GeminiDecisions,
    /// `OpenAI` Decisions API (`POST /v1/decisions`, e.g. `gpt-6-luna`, array `questions`/`answers`).
    OpenAiDecisions,
    /// Self-hosted parallel choice evaluation (`POST /api/evaluate`, e.g. `DJev-serve` / `NanoJev`).
    DecisionEvaluate,
    /// `OpenAI`-compatible `/chat/completions` endpoint with strict JSON output.
    OpenAiChat,
    /// Remote VLA action-chunking server (`POST /step` + optional `POST /reset`).
    ActionChunk,
    /// Canonical `CerebellumStepRequest` / `CerebellumStepResponse` JSON pass-through endpoint.
    HttpCustom,
}

impl CerebellumProtocol {
    /// Every supported [`CerebellumProtocol`] in canonical catalog display order.
    pub const ALL: &'static [Self] = &[
        Self::OpenRouterDecisions,
        Self::TypeSafeSystemOne,
        Self::GeminiDecisions,
        Self::OpenAiDecisions,
        Self::DecisionEvaluate,
        Self::OpenAiChat,
        Self::ActionChunk,
        Self::HttpCustom,
    ];

    /// Stable lowercase wire label matching serde representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouterDecisions => "openrouter_decisions",
            Self::TypeSafeSystemOne => "typesafe_systemone",
            Self::GeminiDecisions => "gemini_decisions",
            Self::OpenAiDecisions => "open_ai_decisions",
            Self::DecisionEvaluate => "decision_evaluate",
            Self::OpenAiChat => "open_ai_chat",
            Self::ActionChunk => "action_chunk",
            Self::HttpCustom => "http_custom",
        }
    }

    /// Human-readable display title for client selectors and CLI tables.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::OpenRouterDecisions => "OpenRouter Decisions",
            Self::TypeSafeSystemOne => "TypeSafe SystemOne (Jev)",
            Self::GeminiDecisions => "Google Gemini Decisions",
            Self::OpenAiDecisions => "OpenAI Decisions",
            Self::DecisionEvaluate => "Self-Hosted Decision Evaluate",
            Self::OpenAiChat => "OpenAI-Compatible Chat JSON",
            Self::ActionChunk => "Remote VLA Action Chunk",
            Self::HttpCustom => "Custom HTTP Pass-Through",
        }
    }

    /// Concise capability summary for client forms and `cerebellum.catalog`.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::OpenRouterDecisions => {
                "Unified multi-vendor Decisions gateway (48+ decision models including Liquid d1.3-ultra, Cloudflare Clef 2, Gemini Decision 1, GPT-6 Luna, TypeSafe Jev, and free Perplexity Decider)."
            }
            Self::TypeSafeSystemOne => {
                "Direct TypeSafe AI SystemOne endpoint (jev-latest) with ultra-low latency discrete choice evaluation and image support."
            }
            Self::GeminiDecisions => {
                "Direct Google Gemini Decisions endpoint (gemini-decision-1) with x-goog-api-key auth and native multimodal input."
            }
            Self::OpenAiDecisions => {
                "Direct OpenAI Decisions endpoint (gpt-6-luna) with prompt caching and multimodal input."
            }
            Self::DecisionEvaluate => {
                "Self-hosted parallel choice evaluation server (POST /api/evaluate, e.g. DJev-serve, NanoJev, or local vLLM/SGLang gateway)."
            }
            Self::OpenAiChat => {
                "OpenAI-compatible /chat/completions fallback coerced into strict JSON decisions (DeepSeek, Groq, vLLM, etc.)."
            }
            Self::ActionChunk => {
                "Continuous motor trajectory chunk server (POST /step + optional /reset) for VLA robotics policies."
            }
            Self::HttpCustom => {
                "Canonical CerebellumStepRequest / CerebellumStepResponse JSON pass-through HTTP endpoint."
            }
        }
    }

    /// High-level functional category of this protocol.
    #[must_use]
    pub const fn category(self) -> CerebellumProtocolCategory {
        match self {
            Self::OpenRouterDecisions
            | Self::TypeSafeSystemOne
            | Self::GeminiDecisions
            | Self::OpenAiDecisions
            | Self::DecisionEvaluate => CerebellumProtocolCategory::Decision,
            Self::OpenAiChat => CerebellumProtocolCategory::Generative,
            Self::ActionChunk => CerebellumProtocolCategory::ActionChunk,
            Self::HttpCustom => CerebellumProtocolCategory::Custom,
        }
    }

    /// Returns `true` for zero-output-token parallel decision model protocols.
    #[must_use]
    pub const fn is_decision(self) -> bool {
        matches!(self.category(), CerebellumProtocolCategory::Decision)
    }

    /// Canonical default HTTP(S) endpoint URL when one exists for this vendor protocol.
    #[must_use]
    pub const fn default_endpoint(self) -> Option<&'static str> {
        match self {
            Self::OpenRouterDecisions => Some("https://openrouter.ai/api/alpha/decisions"),
            Self::TypeSafeSystemOne => Some("https://api.typesafe.ai/v1/systemone"),
            Self::GeminiDecisions => {
                Some("https://generativelanguage.googleapis.com/v1beta/decisions")
            }
            Self::OpenAiDecisions => Some("https://api.openai.com/v1/decisions"),
            Self::DecisionEvaluate | Self::OpenAiChat | Self::ActionChunk | Self::HttpCustom => {
                None
            }
        }
    }

    /// Canonical default model identifier when the endpoint serves a single flagship model.
    #[must_use]
    pub const fn default_model(self) -> Option<&'static str> {
        match self {
            Self::TypeSafeSystemOne => Some("jev-latest"),
            Self::GeminiDecisions => Some("gemini-decision-1"),
            Self::OpenAiDecisions => Some("gpt-6-luna"),
            Self::DecisionEvaluate => Some("local-decision"),
            Self::OpenRouterDecisions | Self::OpenAiChat | Self::ActionChunk | Self::HttpCustom => {
                None
            }
        }
    }

    /// Default custom HTTP authentication header (`None` means `Authorization: Bearer <key>`).
    #[must_use]
    pub const fn default_auth_header(self) -> Option<&'static str> {
        match self {
            Self::GeminiDecisions => Some("x-goog-api-key"),
            _ => None,
        }
    }

    /// Suggested API key environment variable names for CLI and GUI hints.
    #[must_use]
    pub const fn default_env_vars(self) -> &'static [&'static str] {
        match self {
            Self::OpenRouterDecisions => &["OPENROUTER_API_KEY"],
            Self::TypeSafeSystemOne => &["TYPESAFE_API_KEY"],
            Self::GeminiDecisions => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            Self::OpenAiDecisions => &["OPENAI_API_KEY"],
            Self::DecisionEvaluate | Self::OpenAiChat | Self::ActionChunk | Self::HttpCustom => &[],
        }
    }

    /// Default supported [`ActionMode`]s when omitted on upsert.
    #[must_use]
    pub fn default_action_modes(self) -> Vec<ActionMode> {
        match self {
            Self::OpenRouterDecisions
            | Self::TypeSafeSystemOne
            | Self::GeminiDecisions
            | Self::OpenAiDecisions
            | Self::DecisionEvaluate => vec![ActionMode::DiscreteChoice],
            Self::OpenAiChat => vec![ActionMode::StructuredCommand, ActionMode::DiscreteChoice],
            Self::ActionChunk => vec![ActionMode::ActionChunk],
            Self::HttpCustom => vec![
                ActionMode::DiscreteChoice,
                ActionMode::StructuredCommand,
                ActionMode::ActionChunk,
            ],
        }
    }

    /// Whether `model` must be supplied explicitly (multi-model gateways/endpoints).
    #[must_use]
    pub const fn requires_model(self) -> bool {
        matches!(self, Self::OpenRouterDecisions | Self::OpenAiChat)
    }

    /// Whether `endpoint` must be supplied explicitly (no single canonical vendor URL).
    #[must_use]
    pub const fn requires_endpoint(self) -> bool {
        self.default_endpoint().is_none()
    }

    /// Whether this protocol natively accepts multimodal image frames by default.
    #[must_use]
    pub const fn supports_vision_by_default(self) -> bool {
        matches!(
            self,
            Self::OpenRouterDecisions
                | Self::TypeSafeSystemOne
                | Self::GeminiDecisions
                | Self::OpenAiDecisions
        )
    }

    /// Whether `<ns>.cerebellum.discover_models` supports live catalog discovery for this protocol.
    #[must_use]
    pub const fn supports_live_model_discovery(self) -> bool {
        matches!(self, Self::OpenRouterDecisions)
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
    /// Optional model identifier (required for `openrouter_decisions` and `open_ai_chat`;
    /// defaults to each vendor's flagship model on direct decision endpoints).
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
#[serde(deny_unknown_fields)]
pub struct CerebellumUpsertRequest {
    /// Unique identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`).
    pub id: String,
    /// Optional human display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Wire protocol driver.
    pub protocol: CerebellumProtocol,
    /// Optional remote HTTP(S) endpoint URL (defaults to `protocol.default_endpoint()` when available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Optional model name (required for `openrouter_decisions` and `open_ai_chat`).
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
    /// Optional custom auth header name (overrides protocol default header).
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

/// Ephemeral draft Cerebellum configuration probed via `embodied.cerebellum.test` without persisting
/// to `StateStore` or `EmbodiedVault` (manual redacted `Debug` for `api_key`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CerebellumDraftSpec {
    /// Wire protocol driver to test.
    pub protocol: CerebellumProtocol,
    /// Optional HTTP(S) endpoint URL (defaults to `protocol.default_endpoint()` when available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Optional model identifier (required for `openrouter_decisions` and `open_ai_chat`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional supported action modes (defaults from `protocol` when empty).
    #[serde(default)]
    pub supported_action_modes: Vec<ActionMode>,
    /// Whether this draft endpoint accepts visual frames.
    #[serde(default)]
    pub supports_vision: bool,
    /// Optional continuous action space ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_space_id: Option<String>,
    /// Optional stateful session flag.
    #[serde(default)]
    pub stateful_session: bool,
    /// Optional per-request timeout in milliseconds (`50..=60000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional `max_tokens` for `open_ai_chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Optional normalized `reasoning_effort` for `open_ai_chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Optional ephemeral plaintext API key used only for this probe (never persisted or echoed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Optional existing Cerebellum ID whose vault secret is reused for this probe when `api_key`
    /// is omitted (mutually exclusive with `api_key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_secret_from_id: Option<String>,
    /// Optional custom auth header name (overrides protocol default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header_name: Option<String>,
    /// Optional extra driver options.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for CerebellumDraftSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CerebellumDraftSpec")
            .field("protocol", &self.protocol)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("has_api_key", &self.api_key.is_some())
            .field("reuse_secret_from_id", &self.reuse_secret_from_id)
            .finish_non_exhaustive()
    }
}

/// Connectivity & inference test report returned by `embodied.cerebellum.test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CerebellumTestReport {
    /// Registered Cerebellum identifier when probing a saved entry (`None` for unsaved drafts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_id: Option<String>,
    /// Protocol driver tested.
    pub protocol: CerebellumProtocol,
    /// Effective resolved endpoint URL probed.
    pub resolved_endpoint: String,
    /// Effective resolved model identifier probed, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    /// Whether the probe succeeded.
    pub ok: bool,
    /// Measured round-trip latency in milliseconds.
    pub latency_ms: u64,
    /// Concise status summary or error diagnostic.
    pub message: String,
}

/// Curated recommended model metadata surfaced inside [`CerebellumCatalogProtocol`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumCatalogPresetModel {
    /// Exact model identifier to pass in `model`.
    pub id: String,
    /// Human-friendly display title.
    pub name: String,
    /// Whether this model accepts image frames.
    pub supports_vision: bool,
    /// Approximate context window in tokens (`None` when provider-variable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    /// Approximate input price per million tokens in USD (`0.0` for free tier, `None` if unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_price_per_million_usd: Option<f64>,
    /// Concise positioning note for client UIs.
    pub summary: String,
}

/// Built-in protocol descriptor returned by `<ns>.cerebellum.catalog` for multi-client forms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct CerebellumCatalogProtocol {
    /// Canonical protocol enum value.
    pub protocol: CerebellumProtocol,
    /// Human-readable display name.
    pub display_name: String,
    /// High-level functional category (`decision`, `generative`, `action_chunk`, `custom`).
    pub category: CerebellumProtocolCategory,
    /// Concise protocol summary.
    pub description: String,
    /// Canonical default HTTP(S) endpoint URL, when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_endpoint: Option<String>,
    /// Canonical default model identifier, when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Default custom auth header name (`None` = `Authorization: Bearer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_auth_header: Option<String>,
    /// Suggested API key environment variable names.
    #[serde(default)]
    pub default_env_vars: Vec<String>,
    /// Default supported [`ActionMode`]s.
    pub default_action_modes: Vec<ActionMode>,
    /// Whether `endpoint` must be supplied explicitly.
    pub requires_endpoint: bool,
    /// Whether `model` must be supplied explicitly.
    pub requires_model: bool,
    /// Whether this protocol natively accepts image frames by default.
    pub supports_vision_by_default: bool,
    /// Whether `<ns>.cerebellum.discover_models` supports live remote model listing.
    pub supports_live_model_discovery: bool,
    /// Curated recommended models for quick selection.
    #[serde(default)]
    pub recommended_models: Vec<CerebellumCatalogPresetModel>,
}

/// Response for `<ns>.cerebellum.catalog`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumCatalogResponse {
    /// All supported protocols in canonical display order.
    pub protocols: Vec<CerebellumCatalogProtocol>,
}

/// Request for `<ns>.cerebellum.discover_models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CerebellumDiscoverModelsRequest {
    /// Target protocol supporting live model discovery (currently `openrouter_decisions`).
    pub protocol: CerebellumProtocol,
    /// Optional custom gateway base URL (operator Control actor only when specified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Optional case-insensitive substring filter over model `id` and `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Only return models accepting image inputs.
    #[serde(default)]
    pub vision_only: bool,
    /// Only return free-tier (`$0`) models.
    #[serde(default)]
    pub free_only: bool,
    /// Bypass the in-memory TTL cache and fetch freshly from upstream.
    #[serde(default)]
    pub refresh: bool,
}

/// Single live-discovered decision model returned by `<ns>.cerebellum.discover_models`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredCerebellumModel {
    /// Exact model slug (e.g. `"liquid/d1.3-ultra"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Maximum context window in tokens (`0` when unspecified upstream).
    pub context_length: u64,
    /// Declared input modalities (e.g. `["text", "image"]`).
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// Whether `"image"` is present in `input_modalities`.
    pub supports_vision: bool,
    /// Input token price in USD per 1M tokens (`0.0` when free).
    pub prompt_price_per_million_usd: f64,
    /// `true` when input price is `$0`.
    pub is_free: bool,
    /// Upstream creation timestamp (Unix seconds), if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_secs: Option<i64>,
}

/// Response for `<ns>.cerebellum.discover_models`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CerebellumDiscoverModelsResponse {
    /// Protocol queried.
    pub protocol: CerebellumProtocol,
    /// Upstream catalog URL queried.
    pub source_url: String,
    /// Whether this result was served from the in-memory TTL cache.
    pub cached: bool,
    /// Timestamp (Unix ms) when the upstream list was fetched.
    pub fetched_at_ms: i64,
    /// Filtered models sorted newest-first (upstream order).
    pub models: Vec<DiscoveredCerebellumModel>,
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

/// Dynamic Body-declared auxiliary decision axis evaluated in parallel by decision protocols or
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
    /// Optional static domain intuition declared by the Body (`BodyHandshake::cerebellum_guidance`),
    /// placed in the KV-cached prompt prefix before the active directive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_guidance: Option<String>,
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
