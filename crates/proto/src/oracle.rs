// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable model metadata, wire protocols, pricing, `inference.generate` Syscall,
//! and host `oracle.*` Control Plane management contracts.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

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

/// Normalized reasoning/thinking effort level shared across `Kernel`, `Oracle`, `Bot`, and Control Plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// Explicitly disable extended reasoning / thinking.
    Off,
    /// Light reasoning budget (`"low"` / ~2K tokens).
    Low,
    /// Balanced reasoning budget (`"medium"` / ~8K tokens).
    Medium,
    /// Deep reasoning budget (`"high"` / ~16K tokens).
    High,
    /// Maximum reasoning budget (`"max"` / ~32K tokens or highest supported tier).
    Max,
}

impl ReasoningEffort {
    /// All canonical reasoning effort variants ordered from lowest to highest.
    pub const ALL: &'static [Self] = &[Self::Off, Self::Low, Self::Medium, Self::High, Self::Max];

    /// Canonical `snake_case` wire string (`"off" | "low" | "medium" | "high" | "max"`).
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "max" => Ok(Self::Max),
            other => Err(format!(
                "invalid reasoning_effort '{other}' (expected one of: off, low, medium, high, max)"
            )),
        }
    }
}

/// Canonical kernel LLM compute-tier slot defining the single authoritative model fallback DAG
/// (`arbiter -> utility -> default`, `bot -> default`, `utility -> default`) paired with strictly
/// independent per-slot [`ReasoningEffort`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSlot {
    /// Primary interactive Foreground timeline (`default_model`, `default_reasoning_effort`).
    Default,
    /// Specialist background `Bot` execution (`bot_model -> default_model`, `bot_reasoning_effort`).
    Bot,
    /// Lightweight auxiliary & extension tasks (`utility_model -> default_model`, `utility_reasoning_effort`).
    Utility,
    /// Tier-2 Foreground commutativity arbitration (`arbiter_model -> utility_model -> default_model`, `arbiter_reasoning_effort`).
    Arbiter,
}

impl ModelSlot {
    /// All four canonical kernel model slots in architectural precedence order.
    pub const ALL: &'static [Self] = &[Self::Default, Self::Bot, Self::Utility, Self::Arbiter];

    /// Canonical `snake_case` wire identifier (`"default" | "bot" | "utility" | "arbiter"`).
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Bot => "bot",
            Self::Utility => "utility",
            Self::Arbiter => "arbiter",
        }
    }

    /// Canonical runtime config key for this slot's model route/ID (`"default_model"`, etc.).
    #[inline]
    #[must_use]
    pub const fn model_config_key(self) -> &'static str {
        match self {
            Self::Default => "default_model",
            Self::Bot => "bot_model",
            Self::Utility => "utility_model",
            Self::Arbiter => "arbiter_model",
        }
    }

    /// Immediate fallback slot when this slot's explicit model override is unset (`None`).
    ///
    /// Single source of truth for the entire model fallback DAG:
    /// - `Arbiter -> Utility -> Default`
    /// - `Bot -> Default`
    /// - `Utility -> Default`
    /// - `Default -> None` (root)
    #[inline]
    #[must_use]
    pub const fn fallback_slot(self) -> Option<Self> {
        match self {
            Self::Default => None,
            Self::Bot | Self::Utility => Some(Self::Default),
            Self::Arbiter => Some(Self::Utility),
        }
    }

    /// Resolves the effective concrete model/route string for `self` by walking
    /// [`ModelSlot::fallback_slot`] until an explicit override or `default_model` is reached.
    #[inline]
    #[must_use]
    pub fn resolve_model<'a>(
        self,
        default_model: &'a str,
        override_of: impl Fn(Self) -> Option<&'a str>,
    ) -> &'a str {
        let mut current = self;
        loop {
            if let Some(model) = override_of(current) {
                return model;
            }
            match current.fallback_slot() {
                Some(parent) => current = parent,
                None => return default_model,
            }
        }
    }
}

impl fmt::Display for ModelSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ModelSlot {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "bot" => Ok(Self::Bot),
            "utility" => Ok(Self::Utility),
            "arbiter" => Ok(Self::Arbiter),
            other => Err(format!(
                "invalid model slot '{other}' (expected one of: default, bot, utility, arbiter)"
            )),
        }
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
    /// Optional explicit override for whether this model supports extended reasoning/thinking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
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

/// Default additional retry attempts per candidate target after its initial attempt (`2` retries = `3` tries).
pub const DEFAULT_ORACLE_MAX_RETRIES_PER_TARGET: u32 = 2;

/// Default base delay for Full-Jitter exponential backoff in milliseconds (`500ms`).
pub const DEFAULT_ORACLE_RETRY_INITIAL_DELAY_MS: u64 = 500;

/// Default maximum exponential backoff ceiling in milliseconds (`10s`).
pub const DEFAULT_ORACLE_RETRY_MAX_DELAY_MS: u64 = 10_000;

/// Default upper bound on honored upstream `Retry-After` hints in milliseconds (`30s`).
pub const DEFAULT_ORACLE_MAX_RETRY_AFTER_MS: u64 = 30_000;

/// Hard upper bound for [`RetryPolicy::max_retries_per_target`] (`10`).
pub const MAX_ORACLE_RETRIES_PER_TARGET: u32 = 10;

/// Hard upper bound for [`RetryPolicy::max_delay_ms`] (`120s`).
pub const MAX_ORACLE_RETRY_DELAY_MS: u64 = 120_000;

/// Hard upper bound for [`RetryPolicy::max_retry_after_ms`] (`300s`).
pub const MAX_ORACLE_RETRY_AFTER_MS: u64 = 300_000;

/// Bounded pre-first-delta transient retry policy shared by `OracleRouter` and `[oracle.retry]`.
// Source: AWS Architecture Blog, "Exponential Backoff And Jitter" —
// https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
// Derived: Full Jitter `random_between(0, min(max_delay, initial_delay * 2^attempt))` prevents
// synchronized multi-Bot retry storms while honoring bounded upstream `Retry-After` floors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    /// Maximum additional attempts per candidate target after its initial attempt (`0` disables same-target retries).
    #[serde(default = "default_oracle_max_retries_per_target")]
    pub max_retries_per_target: u32,
    /// Exponential backoff base delay for retry attempt `0`, in milliseconds.
    #[serde(default = "default_oracle_retry_initial_delay_ms")]
    pub initial_delay_ms: u64,
    /// Upper ceiling for exponential backoff before jitter, in milliseconds.
    #[serde(default = "default_oracle_retry_max_delay_ms")]
    pub max_delay_ms: u64,
    /// Maximum upstream `Retry-After` hint honored in milliseconds; larger hints disqualify that target.
    #[serde(default = "default_oracle_max_retry_after_ms")]
    pub max_retry_after_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries_per_target: DEFAULT_ORACLE_MAX_RETRIES_PER_TARGET,
            initial_delay_ms: DEFAULT_ORACLE_RETRY_INITIAL_DELAY_MS,
            max_delay_ms: DEFAULT_ORACLE_RETRY_MAX_DELAY_MS,
            max_retry_after_ms: DEFAULT_ORACLE_MAX_RETRY_AFTER_MS,
        }
    }
}

impl RetryPolicy {
    /// Returns a policy that disables same-target retries while still allowing single-pass failover.
    #[inline]
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            max_retries_per_target: 0,
            initial_delay_ms: DEFAULT_ORACLE_RETRY_INITIAL_DELAY_MS,
            max_delay_ms: DEFAULT_ORACLE_RETRY_MAX_DELAY_MS,
            max_retry_after_ms: DEFAULT_ORACLE_MAX_RETRY_AFTER_MS,
        }
    }

    /// Validates all configured retry bounds, returning a descriptive error message on violations.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_retries_per_target > MAX_ORACLE_RETRIES_PER_TARGET {
            return Err(format!(
                "max_retries_per_target ({}) exceeds maximum ({MAX_ORACLE_RETRIES_PER_TARGET})",
                self.max_retries_per_target
            ));
        }
        if self.max_delay_ms > MAX_ORACLE_RETRY_DELAY_MS {
            return Err(format!(
                "max_delay_ms ({}) exceeds maximum ({MAX_ORACLE_RETRY_DELAY_MS})",
                self.max_delay_ms
            ));
        }
        if self.initial_delay_ms > self.max_delay_ms {
            return Err(format!(
                "initial_delay_ms ({}) must be <= max_delay_ms ({})",
                self.initial_delay_ms, self.max_delay_ms
            ));
        }
        if self.max_retry_after_ms > MAX_ORACLE_RETRY_AFTER_MS {
            return Err(format!(
                "max_retry_after_ms ({}) exceeds maximum ({MAX_ORACLE_RETRY_AFTER_MS})",
                self.max_retry_after_ms
            ));
        }
        Ok(())
    }

    /// Computes the Full-Jitter cooldown delay in milliseconds for 0-based `retry_attempt`
    /// given `jitter_unit` in `[0.0, 1.0]` and an optional upstream `retry_after_ms` floor.
    ///
    /// Returns `None` when `retry_attempt >= max_retries_per_target` or when `retry_after_ms`
    /// exceeds `max_retry_after_ms` (signaling immediate disqualification of the rate-limited target).
    #[must_use]
    pub fn compute_delay_ms(
        &self,
        retry_attempt: u32,
        retry_after_ms: Option<u64>,
        jitter_unit: f64,
    ) -> Option<u64> {
        if retry_attempt >= self.max_retries_per_target {
            return None;
        }
        if let Some(hint_ms) = retry_after_ms
            && hint_ms > self.max_retry_after_ms
        {
            return None;
        }

        let exp = 1_u64.checked_shl(retry_attempt.min(30)).unwrap_or(u64::MAX);
        let ceiling = self
            .initial_delay_ms
            .saturating_mul(exp)
            .min(self.max_delay_ms);
        let scale = quantize_unit_ten_thousandths(jitter_unit);
        let scaled = u128::from(ceiling)
            .saturating_mul(u128::from(scale))
            .saturating_add(5_000)
            / 10_000;
        let jittered = u64::try_from(scaled).unwrap_or(ceiling).min(ceiling);
        Some(jittered.max(retry_after_ms.unwrap_or(0)))
    }
}

const fn default_oracle_max_retries_per_target() -> u32 {
    DEFAULT_ORACLE_MAX_RETRIES_PER_TARGET
}

const fn default_oracle_retry_initial_delay_ms() -> u64 {
    DEFAULT_ORACLE_RETRY_INITIAL_DELAY_MS
}

const fn default_oracle_retry_max_delay_ms() -> u64 {
    DEFAULT_ORACLE_RETRY_MAX_DELAY_MS
}

const fn default_oracle_max_retry_after_ms() -> u64 {
    DEFAULT_ORACLE_MAX_RETRY_AFTER_MS
}

/// Default target raw byte size when compressing/normalizing images (`1 MiB`).
pub const DEFAULT_ORACLE_TARGET_IMAGE_BYTES: usize = 1024 * 1024;

/// Default hard raw byte ceiling for a single inlined image (`3 MiB`, <= `4 MiB` Base64).
///
/// Matches the weakest-link cross-provider inline image ceiling (Groq `4 MiB` Base64 / AWS Bedrock
/// `5 MiB` Base64) so compiled images succeed uniformly across every upstream vendor.
pub const DEFAULT_ORACLE_MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;

/// Default hard raw byte ceiling for a single inlined PDF (`10 MiB`).
pub const DEFAULT_ORACLE_MAX_PDF_BYTES: usize = 10 * 1024 * 1024;

/// Default maximum page count for an inlined PDF (`100` pages — matches Anthropic & `OpenAI` ceilings).
pub const DEFAULT_ORACLE_MAX_PDF_PAGES: usize = 100;

/// Default hard raw byte ceiling for other inlined media such as audio/video (`10 MiB`).
pub const DEFAULT_ORACLE_MAX_OTHER_MEDIA_BYTES: usize = 10 * 1024 * 1024;

/// Default maximum number of inline binary attachments per single inference request (`10`).
pub const DEFAULT_ORACLE_MAX_INLINE_BLOBS_PER_REQUEST: usize = 10;

/// Default aggregate raw binary byte budget across all inline attachments in one request (`12 MiB`).
pub const DEFAULT_ORACLE_MAX_INLINE_TOTAL_BYTES: usize = 12 * 1024 * 1024;

/// Minimum allowed explicit override for [`MediaPolicy::max_image_edge_px`] (`64` px).
pub const MIN_ORACLE_IMAGE_EDGE_PX: u32 = 64;

/// Maximum allowed explicit override for [`MediaPolicy::max_image_edge_px`] (`8_192` px).
pub const MAX_ORACLE_IMAGE_EDGE_PX: u32 = 8_192;

/// Hard upper bound for [`MediaPolicy::max_image_bytes`] (`20 MiB`).
pub const MAX_ORACLE_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// Hard upper bound for [`MediaPolicy::max_pdf_bytes`] (`50 MiB`).
pub const MAX_ORACLE_PDF_BYTES: usize = 50 * 1024 * 1024;

/// Hard upper bound for [`MediaPolicy::max_pdf_pages`] (`1_000` pages).
pub const MAX_ORACLE_PDF_PAGES: usize = 1_000;

/// Hard upper bound for [`MediaPolicy::max_other_media_bytes`] (`50 MiB`).
pub const MAX_ORACLE_OTHER_MEDIA_BYTES: usize = 50 * 1024 * 1024;

/// Hard upper bound for [`MediaPolicy::max_inline_blobs_per_request`] (`100`).
pub const MAX_ORACLE_INLINE_BLOBS_PER_REQUEST: usize = 100;

/// Hard upper bound for [`MediaPolicy::max_inline_total_bytes`] (`64 MiB`).
pub const MAX_ORACLE_INLINE_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Cross-provider multimodal compilation, compression, and request-budget policy shared by
/// `OracleRouter` and `[oracle.media]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaPolicy {
    /// Target raw byte size when compressing/normalizing images (`1 MiB` default).
    #[serde(default = "default_oracle_target_image_bytes")]
    pub target_image_bytes: usize,
    /// Hard raw byte ceiling for any single inlined image (`3 MiB` default).
    #[serde(default = "default_oracle_max_image_bytes")]
    pub max_image_bytes: usize,
    /// Optional explicit long-edge pixel cap overriding per-protocol sweet spots
    /// (`None` default: Anthropic `1568px`, `OpenAI` / Gemini `2048px`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_image_edge_px: Option<u32>,
    /// Hard raw byte ceiling for any single inlined PDF (`10 MiB` default).
    #[serde(default = "default_oracle_max_pdf_bytes")]
    pub max_pdf_bytes: usize,
    /// Maximum page count for an inlined PDF (`100` default).
    #[serde(default = "default_oracle_max_pdf_pages")]
    pub max_pdf_pages: usize,
    /// Hard raw byte ceiling for non-image, non-PDF inline media such as audio/video (`10 MiB` default).
    #[serde(default = "default_oracle_max_other_media_bytes")]
    pub max_other_media_bytes: usize,
    /// Maximum inline binary attachments per single inference request (`10` default; `0` disables inline media).
    #[serde(default = "default_oracle_max_inline_blobs_per_request")]
    pub max_inline_blobs_per_request: usize,
    /// Aggregate raw binary byte budget across all inline attachments in one request (`12 MiB` default).
    #[serde(default = "default_oracle_max_inline_total_bytes")]
    pub max_inline_total_bytes: usize,
}

impl Default for MediaPolicy {
    fn default() -> Self {
        Self {
            target_image_bytes: DEFAULT_ORACLE_TARGET_IMAGE_BYTES,
            max_image_bytes: DEFAULT_ORACLE_MAX_IMAGE_BYTES,
            max_image_edge_px: None,
            max_pdf_bytes: DEFAULT_ORACLE_MAX_PDF_BYTES,
            max_pdf_pages: DEFAULT_ORACLE_MAX_PDF_PAGES,
            max_other_media_bytes: DEFAULT_ORACLE_MAX_OTHER_MEDIA_BYTES,
            max_inline_blobs_per_request: DEFAULT_ORACLE_MAX_INLINE_BLOBS_PER_REQUEST,
            max_inline_total_bytes: DEFAULT_ORACLE_MAX_INLINE_TOTAL_BYTES,
        }
    }
}

impl MediaPolicy {
    /// Validates all configured media compression and request-budget bounds.
    pub fn validate(&self) -> Result<(), String> {
        if self.target_image_bytes == 0 {
            return Err("target_image_bytes must be >= 1".to_owned());
        }
        if self.max_image_bytes == 0 || self.max_image_bytes > MAX_ORACLE_IMAGE_BYTES {
            return Err(format!(
                "max_image_bytes ({}) must be within 1..={MAX_ORACLE_IMAGE_BYTES}",
                self.max_image_bytes
            ));
        }
        if self.target_image_bytes > self.max_image_bytes {
            return Err(format!(
                "target_image_bytes ({}) must be <= max_image_bytes ({})",
                self.target_image_bytes, self.max_image_bytes
            ));
        }
        if let Some(edge) = self.max_image_edge_px
            && !(MIN_ORACLE_IMAGE_EDGE_PX..=MAX_ORACLE_IMAGE_EDGE_PX).contains(&edge)
        {
            return Err(format!(
                "max_image_edge_px ({edge}) must be within {MIN_ORACLE_IMAGE_EDGE_PX}..={MAX_ORACLE_IMAGE_EDGE_PX}"
            ));
        }
        if self.max_pdf_bytes == 0 || self.max_pdf_bytes > MAX_ORACLE_PDF_BYTES {
            return Err(format!(
                "max_pdf_bytes ({}) must be within 1..={MAX_ORACLE_PDF_BYTES}",
                self.max_pdf_bytes
            ));
        }
        if self.max_pdf_pages == 0 || self.max_pdf_pages > MAX_ORACLE_PDF_PAGES {
            return Err(format!(
                "max_pdf_pages ({}) must be within 1..={MAX_ORACLE_PDF_PAGES}",
                self.max_pdf_pages
            ));
        }
        if self.max_other_media_bytes == 0
            || self.max_other_media_bytes > MAX_ORACLE_OTHER_MEDIA_BYTES
        {
            return Err(format!(
                "max_other_media_bytes ({}) must be within 1..={MAX_ORACLE_OTHER_MEDIA_BYTES}",
                self.max_other_media_bytes
            ));
        }
        if self.max_inline_blobs_per_request > MAX_ORACLE_INLINE_BLOBS_PER_REQUEST {
            return Err(format!(
                "max_inline_blobs_per_request ({}) exceeds maximum ({MAX_ORACLE_INLINE_BLOBS_PER_REQUEST})",
                self.max_inline_blobs_per_request
            ));
        }
        if self.max_inline_total_bytes > MAX_ORACLE_INLINE_TOTAL_BYTES {
            return Err(format!(
                "max_inline_total_bytes ({}) exceeds maximum ({MAX_ORACLE_INLINE_TOTAL_BYTES})",
                self.max_inline_total_bytes
            ));
        }
        Ok(())
    }
}

const fn default_oracle_target_image_bytes() -> usize {
    DEFAULT_ORACLE_TARGET_IMAGE_BYTES
}

const fn default_oracle_max_image_bytes() -> usize {
    DEFAULT_ORACLE_MAX_IMAGE_BYTES
}

const fn default_oracle_max_pdf_bytes() -> usize {
    DEFAULT_ORACLE_MAX_PDF_BYTES
}

const fn default_oracle_max_pdf_pages() -> usize {
    DEFAULT_ORACLE_MAX_PDF_PAGES
}

const fn default_oracle_max_other_media_bytes() -> usize {
    DEFAULT_ORACLE_MAX_OTHER_MEDIA_BYTES
}

const fn default_oracle_max_inline_blobs_per_request() -> usize {
    DEFAULT_ORACLE_MAX_INLINE_BLOBS_PER_REQUEST
}

const fn default_oracle_max_inline_total_bytes() -> usize {
    DEFAULT_ORACLE_MAX_INLINE_TOTAL_BYTES
}

fn quantize_unit_ten_thousandths(unit: f64) -> u16 {
    if !unit.is_finite() || unit <= 0.0 {
        return 0;
    }
    if unit >= 1.0 {
        return 10_000;
    }
    let mut lo = 0_u16;
    let mut hi = 10_000_u16;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if f64::from(mid) / 10_000.0 <= unit {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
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
    /// Tri-state reasoning capability metadata: `Some(true)` = supports extended reasoning,
    /// `Some(false)` = non-reasoning model (rejects non-`Off` effort), `None` = unknown/custom passthrough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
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
            supports_reasoning: None,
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

/// Mutually exclusive target selection for Syscall `"inference.generate"`.
///
/// Makes illegal target combinations unrepresentable in Rust and fail-closed on the wire:
/// - [`InferenceTarget::Slot`] inherits the host slot's configured `(resolved_model, slot_reasoning_effort)`
///   atomically and **forbids** passing a separate `reasoning_effort` override.
/// - [`InferenceTarget::Model`] targets an explicit non-empty Oracle model or route alias with
///   optional `reasoning_effort` (`None` = provider default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InferenceTarget {
    /// Route through one of the four kernel compute slots (`default | bot | utility | arbiter`).
    Slot(ModelSlot),
    /// Route directly to a concrete Oracle model or route alias with optional `reasoning_effort`.
    Model {
        /// Concrete non-empty Oracle model ID or route alias.
        model: String,
        /// Optional reasoning effort (`None` = provider default).
        reasoning_effort: Option<ReasoningEffort>,
    },
}

impl InferenceTarget {
    /// Constructs a logical kernel [`ModelSlot`] target.
    #[inline]
    #[must_use]
    pub const fn slot(slot: ModelSlot) -> Self {
        Self::Slot(slot)
    }

    /// Constructs an explicit concrete Oracle model/route target with optional `reasoning_effort`.
    #[inline]
    #[must_use]
    pub fn model(model: impl Into<String>, reasoning_effort: Option<ReasoningEffort>) -> Self {
        Self::Model {
            model: model.into(),
            reasoning_effort,
        }
    }

    /// Validates and constructs an [`InferenceTarget`] from flat wire fields (`slot`, `model`,
    /// `reasoning_effort`).
    ///
    /// Single source of truth shared by [`InferenceTarget`] / [`InferenceGenerateRequest`]
    /// deserialization and kernel `"inference.generate"` dispatch.
    pub fn from_wire_fields(
        slot: Option<ModelSlot>,
        model: Option<String>,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Result<Self, String> {
        let model = match model {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err("inference.generate 'model' must not be empty".to_owned());
                }
                Some(trimmed.to_owned())
            }
            None => None,
        };
        match (slot, model) {
            (Some(_), Some(_)) => {
                Err("inference.generate cannot specify both 'slot' and 'model'".to_owned())
            }
            (None, None) => Err(
                "inference.generate requires either 'slot' (default|bot|utility|arbiter) or explicit 'model'"
                    .to_owned(),
            ),
            (Some(slot), None) => {
                if reasoning_effort.is_some() {
                    return Err(
                        "inference.generate cannot specify 'reasoning_effort' when using 'slot' (the slot's configured reasoning effort applies automatically)"
                            .to_owned(),
                    );
                }
                Ok(Self::Slot(slot))
            }
            (None, Some(model)) => Ok(Self::Model {
                model,
                reasoning_effort,
            }),
        }
    }

    fn as_wire_fields(&self) -> (Option<ModelSlot>, Option<&str>, Option<ReasoningEffort>) {
        match self {
            Self::Slot(slot) => (Some(*slot), None, None),
            Self::Model {
                model,
                reasoning_effort,
            } => (None, Some(model.as_str()), *reasoning_effort),
        }
    }
}

impl fmt::Display for InferenceTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Slot(slot) => write!(f, "slot:{slot}"),
            Self::Model {
                model,
                reasoning_effort: Some(effort),
            } => write!(f, "{model} (reasoning: {effort})"),
            Self::Model {
                model,
                reasoning_effort: None,
            } => f.write_str(model),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireInferenceTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot: Option<ModelSlot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<ReasoningEffort>,
}

impl Serialize for InferenceTarget {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (slot, model, reasoning_effort) = self.as_wire_fields();
        WireInferenceTarget {
            slot,
            model: model.map(str::to_owned),
            reasoning_effort,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for InferenceTarget {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = WireInferenceTarget::deserialize(deserializer)?;
        Self::from_wire_fields(raw.slot, raw.model, raw.reasoning_effort)
            .map_err(serde::de::Error::custom)
    }
}

/// Request payload for Syscall `"inference.generate"`.
#[derive(Debug, Clone, PartialEq)]
pub struct InferenceGenerateRequest {
    /// Required explicit target: either a kernel [`ModelSlot`] or an explicit concrete model
    /// (+ optional `reasoning_effort`). Never defaults implicitly.
    pub target: InferenceTarget,
    /// Optional system instructions parts.
    pub system: Vec<Part>,
    /// Non-empty user prompt parts.
    pub parts: Vec<Part>,
    /// Optional sampling temperature.
    pub temperature: Option<f32>,
    /// Optional completion token cap.
    pub max_tokens: Option<u32>,
    /// Optional provider-specific extra parameters.
    pub extra: Option<Map<String, Value>>,
}

impl InferenceGenerateRequest {
    /// Constructs a minimal [`InferenceGenerateRequest`] with an explicit [`InferenceTarget`].
    #[must_use]
    pub const fn new(target: InferenceTarget, parts: Vec<Part>) -> Self {
        Self {
            target,
            system: Vec::new(),
            parts,
            temperature: None,
            max_tokens: None,
            extra: None,
        }
    }

    /// Constructs a minimal [`InferenceGenerateRequest`] targeting a logical kernel [`ModelSlot`].
    #[must_use]
    pub const fn for_slot(slot: ModelSlot, parts: Vec<Part>) -> Self {
        Self::new(InferenceTarget::Slot(slot), parts)
    }

    /// Constructs a minimal [`InferenceGenerateRequest`] targeting a concrete Oracle model/route
    /// with provider-default reasoning effort (`None`).
    #[must_use]
    pub fn for_model(model: impl Into<String>, parts: Vec<Part>) -> Self {
        Self::new(InferenceTarget::model(model, None), parts)
    }
}

#[derive(Serialize, Deserialize)]
struct WireInferenceGenerateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot: Option<ModelSlot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    system: Vec<Part>,
    parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra: Option<Map<String, Value>>,
}

impl Serialize for InferenceGenerateRequest {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (slot, model, reasoning_effort) = self.target.as_wire_fields();
        WireInferenceGenerateRequest {
            slot,
            model: model.map(str::to_owned),
            reasoning_effort,
            system: self.system.clone(),
            parts: self.parts.clone(),
            temperature: self.temperature,
            max_tokens: self.max_tokens,
            extra: self.extra.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for InferenceGenerateRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = WireInferenceGenerateRequest::deserialize(deserializer)?;
        let target = InferenceTarget::from_wire_fields(raw.slot, raw.model, raw.reasoning_effort)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            target,
            system: raw.system,
            parts: raw.parts,
            temperature: raw.temperature,
            max_tokens: raw.max_tokens,
            extra: raw.extra,
        })
    }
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
