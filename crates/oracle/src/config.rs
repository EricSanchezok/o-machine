// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed configuration, wire-protocol selection, pricing models, and secret-redacted
//! provider descriptors for [`crate::OracleRouter`].

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use kernel::telemetry::Usage;
use serde::{Deserialize, Serialize};

/// Default ceiling for inlining a single `Part::Blob` payload into a provider request (`20 MiB`).
pub const DEFAULT_MAX_INLINE_BLOB_BYTES: usize = 20 * 1024 * 1024;

/// Default TCP + TLS connect timeout for upstream provider calls (`15s`).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default per-attempt HTTP header/read timeout when no bytes arrive (`120s`).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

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

/// Optional per-model capability or pricing override layered on top of [`crate::ModelCatalog`].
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

/// Concrete upstream provider endpoint, wire protocol, and authentication configuration.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Upstream wire protocol spoken by this endpoint.
    pub protocol: WireProtocol,
    /// Base API URL without trailing path segment (e.g. `"https://api.openai.com/v1"`).
    pub base_url: String,
    /// Optional API key (`None` permitted for local endpoints such as Ollama or vLLM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Additional static HTTP headers sent with every request (e.g. `OpenRouter` `HTTP-Referer`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Explicit per-model overrides taking highest precedence over `ModelCatalog`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelOverride>,
}

impl ProviderConfig {
    /// Constructs a [`ProviderConfig`] with default empty headers and model overrides.
    pub fn new(
        protocol: WireProtocol,
        base_url: impl Into<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            protocol,
            base_url: base_url.into(),
            api_key,
            headers: BTreeMap::new(),
            models: BTreeMap::new(),
        }
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("headers_count", &self.headers.len())
            .field("models_count", &self.models.len())
            .finish()
    }
}

/// Single `(provider, model)` hop inside a logical [`RouteConfig`] failover chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTarget {
    /// Registered provider key in [`OracleConfig::providers`].
    pub provider: String,
    /// Upstream model identifier passed verbatim to the provider.
    pub model: String,
}

impl RouteTarget {
    /// Constructs a [`RouteTarget`] for `(provider, model)`.
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }
}

/// Ordered failover chain bound to a logical route alias (e.g. `"smart"` or `"foreground"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteConfig {
    /// Candidate targets tried in order on pre-first-delta retryable errors.
    pub targets: Vec<RouteTarget>,
}

impl RouteConfig {
    /// Creates a [`RouteConfig`] from an ordered target list.
    pub fn new(targets: Vec<RouteTarget>) -> Self {
        Self { targets }
    }
}

/// Top-level configuration for constructing an [`crate::OracleRouter`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OracleConfig {
    /// Registered provider configurations keyed by provider ID (e.g. `"openai"`, `"deepseek"`).
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Logical route aliases mapping to ordered failover chains.
    #[serde(default)]
    pub routes: BTreeMap<String, RouteConfig>,
    /// TCP/TLS connect timeout.
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout: Duration,
    /// Per-attempt HTTP response/read idle timeout.
    #[serde(default = "default_request_timeout")]
    pub request_timeout: Duration,
    /// Maximum byte size of a single `Part::Blob` inlined as Base64 before graceful text fallback.
    #[serde(default = "default_max_inline_blob_bytes")]
    pub max_inline_blob_bytes: usize,
}

const fn default_connect_timeout() -> Duration {
    DEFAULT_CONNECT_TIMEOUT
}

const fn default_request_timeout() -> Duration {
    DEFAULT_REQUEST_TIMEOUT
}

const fn default_max_inline_blob_bytes() -> usize {
    DEFAULT_MAX_INLINE_BLOB_BYTES
}

impl Default for OracleConfig {
    fn default() -> Self {
        Self {
            providers: BTreeMap::new(),
            routes: BTreeMap::new(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_inline_blob_bytes: DEFAULT_MAX_INLINE_BLOB_BYTES,
        }
    }
}
