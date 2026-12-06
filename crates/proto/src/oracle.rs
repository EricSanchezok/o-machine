// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable model metadata, wire protocols, pricing, `inference.generate` Syscall,
//! and host `oracle.*` Control Plane management contracts.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize as _;

use crate::event::{AssistantTurn, Part};
use crate::identity::FieldPatch;
use crate::telemetry::Usage;
use crate::{Map, Value};

/// Built-in host Control Plane namespace serving live Oracle provider, route, catalog, and probe operations (`oracle.*`).
pub const ORACLE_CONTROL_NAMESPACE: &str = "oracle";

/// Maximum ASCII length of an Oracle provider identifier or logical route alias (`1..=64`).
pub const MAX_ORACLE_IDENTIFIER_LEN: usize = 64;

/// Validates an Oracle provider ID or route alias (`1..=64` ASCII `[a-zA-Z0-9._-]`, starting with
/// ASCII alphanumeric, without consecutive `"__"` or path separators).
#[inline]
#[must_use]
pub fn is_valid_oracle_identifier(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ORACLE_IDENTIFIER_LEN {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    if raw.contains("__") {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Supported upstream wire protocol families covering 300+ model providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireProtocol {
    /// `OpenAI` Chat Completions (`/chat/completions`) and compatible vendors (`DeepSeek`, Qwen, Kimi, GLM, `OpenRouter`, Groq, xAI, Ollama, vLLM).
    OpenAiChat,
    /// `OpenAI` Responses API (`/responses`) with native reasoning items and encrypted signatures.
    OpenAiResponses,
    /// Anthropic Messages API (`/messages`) with explicit Prompt Caching breakpoints and thinking signatures.
    Anthropic,
    /// Google Gemini Streaming API (`:streamGenerateContent?alt=sse`) with native multimodal `inlineData` and `thoughtSignature`.
    Gemini,
}

impl WireProtocol {
    /// Canonical `snake_case` wire identifier matching serde and TOML representations.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "open_ai_chat",
            Self::OpenAiResponses => "open_ai_responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    /// Parses canonical `snake_case` or kebab-case protocol names (`open_ai_chat`, `openai-chat`, `anthropic`, etc.).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open_ai_chat" | "openai_chat" | "openai-chat" => Some(Self::OpenAiChat),
            "open_ai_responses" | "openai_responses" | "openai-responses" => {
                Some(Self::OpenAiResponses)
            }
            "anthropic" => Some(Self::Anthropic),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }
}

impl fmt::Display for WireProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Token pricing expressed in USD per 1,000,000 tokens matching `models.dev` cost conventions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    /// USD per 1M uncached input tokens.
    pub input: f64,
    /// USD per 1M visible output tokens.
    pub output: f64,
    /// Optional USD per 1M reasoning/thinking tokens (defaults to `output` when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    /// Optional USD per 1M prompt-cache read tokens (defaults to `input` when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// Optional USD per 1M prompt-cache write tokens (defaults to `input` when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

impl ModelPricing {
    /// Computes exact non-negative USD cost from `usage`'s five strictly disjoint token buckets.
    pub fn estimate_cost_usd(&self, usage: &Usage) -> Option<f64> {
        let input_rate = sanitize_rate(self.input)?;
        let output_rate = sanitize_rate(self.output)?;
        let reasoning_rate = self
            .reasoning
            .and_then(sanitize_rate)
            .unwrap_or(output_rate);
        let cache_read_rate = self
            .cache_read
            .and_then(sanitize_rate)
            .unwrap_or(input_rate);
        let cache_write_rate = self
            .cache_write
            .and_then(sanitize_rate)
            .unwrap_or(input_rate);

        let total = tokens_to_millions(usage.input_tokens) * input_rate
            + tokens_to_millions(usage.cached_read_tokens) * cache_read_rate
            + tokens_to_millions(usage.cached_write_tokens) * cache_write_rate
            + tokens_to_millions(usage.output_tokens) * output_rate
            + tokens_to_millions(usage.reasoning_tokens) * reasoning_rate;
        total.is_finite().then_some(total)
    }
}

fn sanitize_rate(rate: f64) -> Option<f64> {
    (rate.is_finite() && rate >= 0.0).then_some(rate)
}

fn tokens_to_millions(tokens: u64) -> f64 {
    let hi = u32::try_from(tokens >> 32).unwrap_or(u32::MAX);
    let lo = u32::try_from(tokens & u64::from(u32::MAX)).unwrap_or(u32::MAX);
    (f64::from(hi) * 4_294_967_296.0 + f64::from(lo)) / 1_000_000.0
}

/// Optional per-model capability or pricing override layered on top of `ModelCatalog`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelOverride {
    /// Override supported MIME patterns (e.g. `["text/*", "image/*", "application/pdf"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_mimes: Option<Vec<String>>,
    /// Override total context window in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<usize>,
    /// Override maximum single-step output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<usize>,
    /// Override USD-per-1M-token pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    /// Optional interleaved reasoning replay field for OpenAI-compatible vendors (e.g. `"reasoning_content"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interleaved_reasoning_field: Option<String>,
}

/// Single `(provider, model)` hop inside a logical failover route chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteTarget {
    /// Registered provider identifier.
    pub provider: String,
    /// Upstream model identifier passed verbatim to the provider.
    pub model: String,
}

impl RouteTarget {
    /// Constructs a [`RouteTarget`] for `(provider, model)`.
    #[must_use]
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }
}

/// Structured outcome of a successful live connectivity probe (`oracle.probe`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReport {
    /// Resolved upstream vendor/provider identifier (matching `Usage.vendor`).
    pub provider: String,
    /// Resolved concrete upstream model identifier (matching `Usage.model`).
    pub model: String,
    /// Time to first streamed delta in milliseconds, when reported by the stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    /// End-to-end probe latency in milliseconds.
    pub latency_ms: u64,
    /// Compact trimmed visible text preview returned by the model (may be empty for reasoning-only bursts).
    pub reply_preview: String,
}

/// Authoritative provenance of a provider or route entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderOrigin {
    /// Auto-discovered from host `secrets.env` / ambient environment variables.
    Env,
    /// Declared statically in `config.toml` (`[oracle.providers.*]` / `[[oracle.routes.*]]`).
    Config,
    /// Created purely at runtime via Control Plane (`oracle.*`) and persisted in `StateStore` / `oracle.vault`.
    Managed,
}

impl ProviderOrigin {
    /// Canonical lowercase label matching serde representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Config => "config",
            Self::Managed => "managed",
        }
    }
}

impl fmt::Display for ProviderOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Non-secret summary of a configured or tombstoned LLM provider (`oracle.provider.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSummary {
    /// Provider identifier (e.g. `"openai"`, `"anthropic"`, `"local-ollama"`).
    pub id: String,
    /// Upstream wire protocol.
    pub protocol: WireProtocol,
    /// Provider base URL.
    pub base_url: String,
    /// Baseline origin (`env`, `config`, or `managed`).
    pub origin: ProviderOrigin,
    /// `true` when runtime managed state overrides a bootstrap (`env`/`config`) entry.
    pub overridden: bool,
    /// `true` when active in `OracleRouter`; `false` when disabled/tombstoned.
    pub enabled: bool,
    /// `true` when an API key is configured (never exposes plaintext).
    pub has_api_key: bool,
    /// Sorted non-secret static header names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_keys: Vec<String>,
    /// Sorted encrypted secret header names stored in `oracle.vault` (never values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_header_keys: Vec<String>,
    /// Number of explicit per-model overrides attached to this provider.
    pub model_override_count: usize,
    /// Number of models known for this provider in the active `ModelCatalog`.
    pub catalog_model_count: usize,
}

/// Non-secret full inspection view of one provider (`oracle.provider.get` / `oracle.provider.put`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderDetail {
    /// Summary metadata and status flags.
    pub summary: ProviderSummary,
    /// Non-secret static HTTP headers (encrypted secret headers remain omitted).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Explicit per-model capability or pricing overrides.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelOverride>,
}

/// Request payload for Control Plane `"oracle.provider.put"`.
///
/// Implements redacted [`fmt::Debug`] and zeroizes secret buffers on [`Drop`].
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPutRequest {
    /// Provider identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`, no `"__"`).
    pub id: String,
    /// Upstream wire protocol.
    pub protocol: WireProtocol,
    /// Provider base URL (`http://` or `https://`).
    pub base_url: String,
    /// Optional API key mutation (`Unchanged` preserves existing stored/bootstrap key, `Clear` removes it, `Set` stores encrypted in `oracle.vault`).
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub api_key: FieldPatch<String>,
    /// Optional replacement map of non-secret static HTTP headers (`None` preserves existing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Optional per-key patch for encrypted secret HTTP headers (`Set` upserts, `Clear` removes, omitted keys preserved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_headers: Option<BTreeMap<String, FieldPatch<String>>>,
    /// Optional replacement map of per-model capability/pricing overrides (`None` preserves existing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<BTreeMap<String, ModelOverride>>,
    /// Optional enabled toggle (defaults to `true` when creating or re-enabling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl fmt::Debug for ProviderPutRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let api_key_state = match &self.api_key {
            FieldPatch::Unchanged => "unchanged",
            FieldPatch::Clear => "clear",
            FieldPatch::Set(_) => "[REDACTED]",
        };
        let secret_header_keys: Vec<&str> = self
            .secret_headers
            .as_ref()
            .map_or_default(|m| m.keys().map(String::as_str).collect());
        f.debug_struct("ProviderPutRequest")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &api_key_state)
            .field(
                "header_keys",
                &self.headers.as_ref().map(|m| m.keys().collect::<Vec<_>>()),
            )
            .field("secret_header_keys", &secret_header_keys)
            .field("model_overrides", &self.models.as_ref().map(BTreeMap::len))
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl Drop for ProviderPutRequest {
    fn drop(&mut self) {
        if let FieldPatch::Set(key) = &mut self.api_key {
            key.zeroize();
        }
        if let Some(headers) = &mut self.secret_headers {
            for patch in headers.values_mut() {
                if let FieldPatch::Set(val) = patch {
                    val.zeroize();
                }
            }
        }
    }
}

/// Response payload for Control Plane `"oracle.provider.put"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderPutResult {
    /// Updated non-secret provider detail.
    pub provider: ProviderDetail,
    /// `true` when a brand-new provider ID was created rather than updating an existing entry.
    pub created: bool,
}

/// Response payload for Control Plane `"oracle.provider.delete"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDeleteResult {
    /// Target provider identifier.
    pub id: String,
    /// `true` when the provider existed and was removed or disabled.
    pub removed: bool,
    /// `true` when a bootstrap (`env`/`config`) provider was tombstoned disabled rather than absent.
    pub disabled_bootstrap: bool,
}

/// Response payload for Control Plane `"oracle.provider.reset"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderResetResult {
    /// Target provider identifier.
    pub id: String,
    /// `true` when a runtime override or disabled tombstone existed and was cleared.
    pub cleared_override: bool,
    /// Restored bootstrap provider detail, or `None` if no bootstrap baseline exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderDetail>,
}

/// Summary of one named failover route alias (`oracle.route.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteSummary {
    /// Logical route alias (e.g. `"default"`, `"smart"`).
    pub alias: String,
    /// Ordered failover targets.
    pub targets: Vec<RouteTarget>,
    /// Baseline origin (`config` or `managed`).
    pub origin: ProviderOrigin,
    /// `true` when runtime state overrides a `config.toml` route.
    pub overridden: bool,
    /// `true` when active in `OracleRouter`.
    pub enabled: bool,
}

/// Request payload for Control Plane `"oracle.route.put"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePutRequest {
    /// Logical route alias (`1..=64` ASCII `[a-zA-Z0-9._-]`, no `"__"`).
    pub alias: String,
    /// Non-empty ordered list of `(provider, model)` failover targets.
    pub targets: Vec<RouteTarget>,
}

/// Response payload for Control Plane `"oracle.route.put"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePutResult {
    /// Updated route summary.
    pub route: RouteSummary,
    /// `true` when a new route alias was created.
    pub created: bool,
}

/// Response payload for Control Plane `"oracle.route.delete"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDeleteResult {
    /// Target route alias.
    pub alias: String,
    /// `true` when the route existed and was removed or disabled.
    pub removed: bool,
    /// `true` when a `config.toml` route was tombstoned disabled.
    pub disabled_bootstrap: bool,
}

/// Response payload for Control Plane `"oracle.route.reset"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteResetResult {
    /// Target route alias.
    pub alias: String,
    /// `true` when a runtime override or tombstone existed and was cleared.
    pub cleared_override: bool,
    /// Restored `config.toml` route, or `None` if no bootstrap route exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<RouteSummary>,
}

/// Unsaved draft provider specification tested via `"oracle.probe"` prior to saving.
///
/// Implements redacted [`fmt::Debug`] and zeroizes secrets on [`Drop`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftProviderProbe {
    /// Upstream wire protocol.
    pub protocol: WireProtocol,
    /// Candidate base URL (`http://` or `https://`).
    pub base_url: String,
    /// Optional API key patch (`Set` uses supplied key, `Unchanged` optionally falls back to `reuse_secrets_from_provider`, `Clear` sends no key).
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub api_key: FieldPatch<String>,
    /// Optional existing provider ID whose stored encrypted API key / secret headers are reused when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_secrets_from_provider: Option<String>,
    /// Optional static HTTP headers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Optional sensitive HTTP headers for this draft probe.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_headers: BTreeMap<String, String>,
}

impl fmt::Debug for DraftProviderProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let api_key_state = match &self.api_key {
            FieldPatch::Unchanged => "unchanged",
            FieldPatch::Clear => "clear",
            FieldPatch::Set(_) => "[REDACTED]",
        };
        f.debug_struct("DraftProviderProbe")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &api_key_state)
            .field(
                "reuse_secrets_from_provider",
                &self.reuse_secrets_from_provider,
            )
            .field("header_keys", &self.headers.keys().collect::<Vec<_>>())
            .field(
                "secret_header_keys",
                &self.secret_headers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Drop for DraftProviderProbe {
    fn drop(&mut self) {
        if let FieldPatch::Set(key) = &mut self.api_key {
            key.zeroize();
        }
        for val in self.secret_headers.values_mut() {
            val.zeroize();
        }
    }
}

/// Request payload for Control Plane `"oracle.probe"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OracleProbeRequest {
    /// Target model route/ID (e.g. `"default"`, `"openai/gpt-4o-mini"`, or raw model ID when `draft_provider` is set).
    pub model: String,
    /// Optional probe timeout in milliseconds (clamped to `1_000..=60_000`, default `15_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional unsaved draft provider configuration tested in isolation without persisting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_provider: Option<DraftProviderProbe>,
}

/// Summary of one known provider in the active `models.dev` catalog (`oracle.catalog.providers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogProviderSummary {
    /// Canonical provider ID (e.g. `"openai"`, `"anthropic"`, `"deepseek"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Default wire protocol.
    pub protocol: WireProtocol,
    /// Canonical base URL.
    pub base_url: String,
    /// Conventional environment variable names for this vendor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_vars: Vec<String>,
    /// Total models registered under this vendor in the catalog.
    pub model_count: usize,
    /// `true` when this provider is currently active in `OracleRouter`.
    pub configured: bool,
}

/// Summary of one catalog model entry under a provider (`oracle.catalog.models`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogModelSummary {
    /// Raw upstream model ID (e.g. `"gpt-5.2"`).
    pub id: String,
    /// Canonical vendor ID (e.g. `"openai"`).
    pub vendor: String,
    /// Maximum context window in tokens.
    pub max_context_tokens: usize,
    /// Maximum output tokens per step.
    pub max_output_tokens: usize,
    /// Supported multimodal MIME patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_mimes: Vec<String>,
    /// Whether reasoning streams are supported.
    pub supports_reasoning: bool,
    /// Whether structured tool calls are supported.
    pub supports_tool_call: bool,
    /// Whether marked deprecated upstream.
    pub deprecated: bool,
    /// Optional per-million-token USD pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
}

/// Outcome returned by Control Plane `"oracle.catalog.refresh"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogRefreshResult {
    /// `true` when a newer catalog was fetched and activated; `false` on `304 Not Modified`.
    pub updated: bool,
    /// Current cached `ETag`, if supplied by upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// Total providers available in the active catalog.
    pub provider_count: usize,
    /// Total models available in the active catalog.
    pub model_count: usize,
}

/// Capabilities and window budgets of a concrete model endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Concrete model identifier (e.g. `"claude-sonnet-4-5"`, `"gemini-2.5-pro"`).
    pub id: String,
    /// Vendor identifier (e.g. `"anthropic"`, `"google"`, `"openai"`).
    pub vendor: String,
    /// Supported multimodal MIME patterns (e.g. `"image/png"`, `"audio/*"`).
    pub supported_mimes: Vec<String>,
    /// Maximum combined input + output context window in tokens.
    pub max_context_tokens: usize,
    /// Maximum output tokens the model can emit in a single turn.
    pub max_output_tokens: usize,
}

impl ModelSpec {
    /// Conservative fallback specification used when an `Oracle` does not publish metadata
    /// for a configured model route/ID.
    #[must_use]
    pub fn fallback(model_id: impl Into<String>) -> Self {
        Self {
            id: model_id.into(),
            vendor: "unknown".to_owned(),
            supported_mimes: vec!["text/*".to_owned()],
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
        }
    }

    /// Checks whether `mime` (stripping optional `; charset=...` parameters) matches any pattern
    /// in [`ModelSpec::supported_mimes`] (`"*/*"`, `"type/*"`, or exact `"type/subtype"`).
    #[must_use]
    pub fn supports_mime(&self, mime: &str) -> bool {
        let essence = mime.split(';').next().unwrap_or("").trim();
        let Some((media_type, subtype)) = essence.split_once('/') else {
            return false;
        };
        let media_type = media_type.trim();
        let subtype = subtype.trim();
        if media_type.is_empty() || subtype.is_empty() {
            return false;
        }

        self.supported_mimes.iter().any(|pattern| {
            let pat = pattern.split(';').next().unwrap_or("").trim();
            if pat == "*/*" {
                return true;
            }
            let Some((pat_type, pat_sub)) = pat.split_once('/') else {
                return false;
            };
            pat_type.trim().eq_ignore_ascii_case(media_type)
                && (pat_sub.trim() == "*" || pat_sub.trim().eq_ignore_ascii_case(subtype))
        })
    }
}

/// Normalized termination reason of a single `Oracle::infer` generation step.
// Source: Anthropic Messages `stop_reason` & OpenTelemetry GenAI `finish_reasons` —
// https://docs.anthropic.com/en/api/handling-stop-reasons
// Derived: explicit `MaxTokens` vs `ToolCalls` distinction prevents executing truncated tool-call JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Natural completion (`"end_turn"` / `"stop"` / `STOP`).
    #[default]
    Stop,
    /// Model paused generation to invoke one or more capabilities (`"tool_use"` / `"tool_calls"`).
    ToolCalls,
    /// Generation hit `max_tokens` / `max_output_tokens` ceiling (`"max_tokens"` / `"length"`).
    MaxTokens,
    /// Generation halted by safety or policy filters (`"refusal"` / `"content_filter"` / `SAFETY`).
    ContentFilter,
    /// Generation preempted cooperatively via cancellation.
    Cancelled,
}

/// Request payload for Syscall `"inference.generate"`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct InferenceGenerateRequest {
    /// Optional model override (defaults to kernel `utility_model` / `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional system instructions parts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system: Vec<Part>,
    /// Non-empty user prompt parts.
    pub parts: Vec<Part>,
    /// Optional sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Optional completion token cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Optional reasoning effort hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional provider-specific extra parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

/// Outcome returned by Syscall `"inference.generate"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InferenceGenerateResult {
    /// Concatenated visible text generated by the model.
    pub text: String,
    /// Complete structured assistant turn.
    pub turn: AssistantTurn,
    /// Metered token & USD usage record.
    pub usage: Usage,
    /// Provider finish reason.
    pub finish_reason: FinishReason,
}
