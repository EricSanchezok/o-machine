// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 10 (`oracle`) pure serializable contracts for live LLM provider configuration,
//! failover route aliases, `models.dev` catalog lookup, and connectivity probing.

use std::fmt;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Supported upstream LLM wire protocols matching `proto::oracle::WireProtocol`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OracleWireProtocol {
    /// `OpenAI` Chat Completions (`/chat/completions`) and compatible vendors.
    OpenAiChat,
    /// `OpenAI` Responses API (`/responses`).
    OpenAiResponses,
    /// Anthropic Messages API (`/messages`).
    Anthropic,
    /// Google Gemini Streaming API.
    Gemini,
}

/// Authoritative provenance of a provider or route entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OracleOrigin {
    /// Discovered from host environment variables.
    Env,
    /// Declared statically in server `config.toml`.
    Config,
    /// Created/managed via Control Plane (`oracle.*`) and encrypted `oracle.vault`.
    Managed,
}

/// Redacted summary of one configured LLM provider (`oracle.provider.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleProviderItem {
    /// Provider identifier (e.g. `"openai"`, `"anthropic"`, `"deepseek"`).
    pub id: String,
    /// Upstream wire protocol.
    pub protocol: OracleWireProtocol,
    /// Provider API base URL.
    pub base_url: String,
    /// Baseline origin (`env`, `config`, or `managed`).
    pub origin: OracleOrigin,
    /// Whether runtime managed state overrides a bootstrap entry.
    pub overridden: bool,
    /// Whether active in `OracleRouter`.
    pub enabled: bool,
    /// Whether an API key is configured (never exposes plaintext).
    pub has_api_key: bool,
    /// Explicit per-model override count.
    pub model_override_count: u32,
    /// Catalog model count known for this provider.
    pub catalog_model_count: u32,
}

/// Single `(provider, model)` target inside a failover route alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleRouteTarget {
    /// Registered provider identifier.
    pub provider: String,
    /// Upstream model identifier.
    pub model: String,
}

/// Summary of one logical failover route alias (`oracle.route.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleRouteItem {
    /// Logical alias (e.g. `"default"`, `"smart"`).
    pub alias: String,
    /// Ordered failover targets.
    pub targets: Vec<OracleRouteTarget>,
    /// Baseline origin.
    pub origin: OracleOrigin,
    /// Whether runtime state overrides a `config.toml` route.
    pub overridden: bool,
    /// Whether active in `OracleRouter`.
    pub enabled: bool,
}

/// Reasoning effort budget mirroring `proto::oracle::ReasoningEffort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OracleReasoningEffort {
    /// Explicitly disable extended reasoning.
    Off,
    /// Light reasoning budget (`"low"`).
    Low,
    /// Balanced reasoning budget (`"medium"`).
    Medium,
    /// Deep reasoning budget (`"high"`).
    High,
    /// Maximum supported reasoning tier (`"max"`).
    Max,
}

/// Hot-reloadable kernel 4-slot default models and independent per-slot reasoning effort
/// (`config.get` / `config.patch`; ADR 0031).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleModelDefaults {
    /// Primary model route/ID for Foreground chat & compaction (`default_model`).
    pub default_model: String,
    /// Optional independent reasoning effort for `default_model` (`None` = provider default).
    pub default_reasoning_effort: Option<OracleReasoningEffort>,
    /// Optional dedicated model route/ID for specialist Bots (`None` = inherits `default_model`).
    pub bot_model: Option<String>,
    /// Optional independent reasoning effort for `bot_model` (`None` = provider default).
    pub bot_reasoning_effort: Option<OracleReasoningEffort>,
    /// Optional auxiliary model route/ID for Bot status distillation & extension inference (`None` = inherits `default_model`).
    pub utility_model: Option<String>,
    /// Optional independent reasoning effort for `utility_model` (`None` = provider default).
    pub utility_reasoning_effort: Option<OracleReasoningEffort>,
    /// Optional Tier-2 semantic commutativity arbiter model (`None` = inherits `utility_model`, then `default_model`).
    pub arbiter_model: Option<String>,
    /// Optional independent reasoning effort for `arbiter_model` (`None` = provider default).
    pub arbiter_reasoning_effort: Option<OracleReasoningEffort>,
}

/// Concrete model currently exposed by a configured provider (`model.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleAvailableModel {
    /// Owning configured provider identifier (e.g. `"deepseek"`, `"openai"`).
    pub provider: String,
    /// Upstream model identifier (e.g. `"deepseek-chat"`, `"gpt-5"`).
    pub model: String,
    /// Maximum context window tokens.
    #[ts(type = "number")]
    pub max_context_tokens: u64,
    /// Maximum output tokens per turn.
    #[ts(type = "number")]
    pub max_output_tokens: u64,
    /// Tri-state reasoning support (`Some(true)` supported, `Some(false)` unsupported, `None` unknown/custom).
    pub supports_reasoning: Option<bool>,
}

/// Combined live snapshot of default model slots, configured providers, failover routes, and exposed models.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleSnapshot {
    /// Hot-reloadable kernel default model slots and reasoning effort settings.
    pub defaults: OracleModelDefaults,
    /// Configured providers (redacted, zero secrets).
    pub providers: Vec<OracleProviderItem>,
    /// Configured logical failover route aliases.
    pub routes: Vec<OracleRouteItem>,
    /// Models exposed by active providers (`model.list`).
    pub models: Vec<OracleAvailableModel>,
}

/// Explicit tri-state patch for a clearable model slot override (`bot_model` / `utility_model` / `arbiter_model`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "action", content = "value", rename_all = "snake_case")]
pub enum OracleModelOverridePatch {
    /// Leave the existing override unchanged.
    #[default]
    Unchanged,
    /// Clear the override so the slot inherits `default_model`.
    Clear,
    /// Pin the slot to a specific failover route alias or `<provider>/<model>`.
    Set(String),
}

/// Explicit tri-state patch for a clearable reasoning-effort setting.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "action", content = "value", rename_all = "snake_case")]
pub enum OracleEffortOverridePatch {
    /// Leave the existing reasoning-effort setting unchanged.
    #[default]
    Unchanged,
    /// Clear the reasoning-effort override back to provider default.
    Clear,
    /// Pin the slot to a specific reasoning-effort tier.
    Set(OracleReasoningEffort),
}

/// Partial hot-reload patch for kernel 4-slot default models and independent per-slot reasoning
/// effort (`config.patch`; ADR 0031).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleDefaultsPatchInput {
    /// Replaces `default_model` when `Some`.
    pub default_model: Option<String>,
    /// Updates or clears `default_reasoning_effort`.
    #[serde(default)]
    pub default_reasoning_effort: OracleEffortOverridePatch,
    /// Updates or clears `bot_model` (`Clear` inherits `default_model`).
    #[serde(default)]
    pub bot_model: OracleModelOverridePatch,
    /// Updates or clears `bot_reasoning_effort`.
    #[serde(default)]
    pub bot_reasoning_effort: OracleEffortOverridePatch,
    /// Updates or clears `utility_model` (`Clear` inherits `default_model`).
    #[serde(default)]
    pub utility_model: OracleModelOverridePatch,
    /// Updates or clears `utility_reasoning_effort`.
    #[serde(default)]
    pub utility_reasoning_effort: OracleEffortOverridePatch,
    /// Updates or clears `arbiter_model` (`Clear` inherits `utility_model` -> `default_model`).
    #[serde(default)]
    pub arbiter_model: OracleModelOverridePatch,
    /// Updates or clears `arbiter_reasoning_effort`.
    #[serde(default)]
    pub arbiter_reasoning_effort: OracleEffortOverridePatch,
}

/// Request payload for creating or updating a provider (`oracle.provider.put`).
///
/// Redacts `api_key` in [`fmt::Debug`] so credentials never leak into tracing logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleProviderPutInput {
    /// Provider identifier (`1..=64` `[a-zA-Z0-9._-]`).
    pub id: String,
    /// Upstream wire protocol.
    pub protocol: OracleWireProtocol,
    /// Provider base URL (`http://` or `https://`).
    pub base_url: String,
    /// Optional new API key (`None` leaves existing key unchanged).
    pub api_key: Option<String>,
    /// Explicitly clear any stored API key when `true`.
    #[serde(default)]
    pub clear_api_key: bool,
    /// Optional enabled state override.
    pub enabled: Option<bool>,
}

impl fmt::Debug for OracleProviderPutInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OracleProviderPutInput")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("clear_api_key", &self.clear_api_key)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Request payload for creating or updating a failover route (`oracle.route.put`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleRoutePutInput {
    /// Logical alias (e.g. `"default"`, `"smart"`).
    pub alias: String,
    /// Non-empty ordered failover targets.
    pub targets: Vec<OracleRouteTarget>,
}

/// Request payload for searching the live `models.dev` catalog.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleCatalogQueryInput {
    /// Optional provider filter query.
    pub query: Option<String>,
    /// Optional specific provider ID to also return its catalog models.
    pub provider_id: Option<String>,
}

/// One known vendor from `oracle.catalog.providers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleCatalogProvider {
    /// Canonical provider ID (e.g. `"openai"`, `"anthropic"`).
    pub id: String,
    /// Human-readable vendor name.
    pub name: String,
    /// Default wire protocol.
    pub protocol: OracleWireProtocol,
    /// Canonical API base URL.
    pub base_url: String,
    /// Known model count in catalog.
    pub model_count: u32,
    /// Whether currently configured on `oms`.
    pub configured: bool,
}

/// One known model from `oracle.catalog.models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleCatalogModel {
    /// Raw upstream model identifier.
    pub id: String,
    /// Canonical vendor ID.
    pub vendor: String,
    /// Maximum context window tokens.
    #[ts(type = "number")]
    pub max_context_tokens: u64,
    /// Maximum output tokens per step.
    #[ts(type = "number")]
    pub max_output_tokens: u64,
    /// Whether reasoning streams are supported.
    pub supports_reasoning: bool,
    /// Whether structured tool calls are supported.
    pub supports_tool_call: bool,
    /// Whether marked deprecated upstream.
    pub deprecated: bool,
}

/// Combined catalog response returned by [`super::CMD_ORACLE_CATALOG`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleCatalogSnapshot {
    /// Matching catalog providers.
    pub providers: Vec<OracleCatalogProvider>,
    /// Matching catalog models (populated when `provider_id` is supplied).
    pub models: Vec<OracleCatalogModel>,
}

/// Request payload for probing a saved route/model or unsaved draft provider (`oracle.probe`).
///
/// Redacts `draft_api_key` in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleProbeInput {
    /// Target route alias, `"provider/model"`, or raw model ID when probing a draft provider.
    pub model: String,
    /// Optional unsaved draft protocol.
    pub draft_protocol: Option<OracleWireProtocol>,
    /// Optional unsaved draft base URL.
    pub draft_base_url: Option<String>,
    /// Optional unsaved draft API key.
    pub draft_api_key: Option<String>,
    /// Optional existing provider ID whose stored encrypted secret should be reused for draft probing.
    pub reuse_secrets_from_provider: Option<String>,
}

impl fmt::Debug for OracleProbeInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OracleProbeInput")
            .field("model", &self.model)
            .field("draft_protocol", &self.draft_protocol)
            .field("draft_base_url", &self.draft_base_url)
            .field(
                "draft_api_key",
                &self.draft_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "reuse_secrets_from_provider",
                &self.reuse_secrets_from_provider,
            )
            .finish()
    }
}

/// Connectivity probe result returned by `oracle.probe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OracleProbeReport {
    /// Resolved upstream provider identifier.
    pub provider: String,
    /// Resolved upstream model identifier.
    pub model: String,
    /// Time to first streamed delta in milliseconds, if reported.
    #[ts(type = "number | null")]
    pub ttft_ms: Option<u64>,
    /// End-to-end latency in milliseconds.
    #[ts(type = "number")]
    pub latency_ms: u64,
    /// Compact trimmed visible reply preview.
    pub reply_preview: String,
}
