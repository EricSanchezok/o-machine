// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `models.dev` v2-compatible provider/model catalog, compiled-in offline baseline, optional
//! `ETag`-aware remote refresh, and explicit opt-in environment-variable provider discovery.

use std::collections::BTreeMap;
use std::io::Read as _;

use flate2::read::GzDecoder;
use kernel::oracle::ModelSpec;
use kernel::{KernelError, OracleErrorKind};
use reqwest::header::{ETAG, IF_NONE_MATCH};
use serde::Deserialize;

use crate::config::{ModelPricing, ProviderConfig, WireProtocol};

/// Canonical public endpoint serving the community-maintained `models.dev` provider/model catalog.
pub const MODELS_DEV_API_URL: &str = "https://models.dev/api.json";

const BUILTIN_CATALOG_GZ: &[u8] = include_bytes!("../data/builtin_catalog.json.gz");

/// Normalized catalog metadata for a single upstream model under a provider.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogModel {
    /// Core kernel model capability & window specification.
    pub spec: ModelSpec,
    /// Optional per-million-token USD pricing.
    pub pricing: Option<ModelPricing>,
    /// Whether this model emits reasoning/thinking streams.
    pub supports_reasoning: bool,
    /// Whether this model supports structured tool/function calling.
    pub supports_tool_call: bool,
    /// `true` when marked `status: "deprecated"` upstream in `models.dev`.
    pub deprecated: bool,
    /// Optional interleaved reasoning replay field on OpenAI-compatible endpoints (e.g. `"reasoning_content"`).
    pub interleaved_reasoning_field: Option<String>,
}

/// Normalized catalog entry describing a provider's default wire protocol, endpoint, env keys, and models.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogProvider {
    /// Canonical provider identifier (e.g. `"openai"`, `"anthropic"`, `"deepseek"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Wire protocol family spoken by this provider.
    pub protocol: WireProtocol,
    /// Canonical base URL.
    pub base_url: String,
    /// Ordered environment variable names checked by [`discover_providers_from_env`].
    pub env: Vec<String>,
    /// Models published under this provider keyed by raw model ID.
    pub models: BTreeMap<String, CatalogModel>,
}

impl CatalogProvider {
    /// Returns the canonical primary API key environment variable name for this provider, if any.
    #[inline]
    #[must_use]
    pub fn primary_env_var(&self) -> Option<&str> {
        self.env.first().map(String::as_str)
    }
}

/// Outcome of an `ETag`-aware [`ModelCatalog::fetch_models_dev`] refresh request.
#[derive(Debug, Clone, PartialEq)]
pub enum CatalogFetchOutcome {
    /// Remote endpoint returned `304 Not Modified`; existing catalog remains current.
    NotModified,
    /// Fresh catalog downloaded and parsed successfully (includes raw JSON for host persistence).
    Updated {
        /// Parsed catalog ready for [`crate::OracleRouter::replace_catalog`].
        catalog: ModelCatalog,
        /// Optional `ETag` response header for subsequent conditional fetches.
        etag: Option<String>,
        /// Raw `models.dev` JSON body suitable for caching in `StateStore` or disk.
        raw_json: String,
    },
}

/// Immutable provider & model metadata catalog parsed from `models.dev` v2 JSON.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelCatalog {
    providers: BTreeMap<String, CatalogProvider>,
}

impl ModelCatalog {
    /// Loads the compiled-in compressed `models.dev` checkpoint (`data/builtin_catalog.json.gz`).
    pub fn builtin() -> Self {
        Self::from_models_dev_gzip(BUILTIN_CATALOG_GZ).unwrap_or_default()
    }

    /// Decompresses a gzip-compressed `models.dev` v2 catalog payload and parses it.
    pub fn from_models_dev_gzip(compressed: &[u8]) -> kernel::Result<Self> {
        let mut decoder = GzDecoder::new(compressed);
        let mut json = String::new();
        decoder.read_to_string(&mut json).map_err(|err| {
            KernelError::InvalidArgument(format!(
                "decompress models.dev gzip catalog failed: {err}"
            ))
        })?;
        Self::from_models_dev_json(&json)
    }

    /// Parses a `models.dev/api.json` v2 document into a normalized [`ModelCatalog`].
    ///
    /// Providers backed by unsupported proprietary cloud SDKs without an OpenAI/Anthropic/Gemini
    /// compatible endpoint are skipped gracefully rather than failing the entire catalog.
    // Source: models.dev open-source model registry schema — https://models.dev/api.json
    // Derived: mapping Vercel AI SDK `npm` package hints, `env` lists, `limit`, `cost`, `modalities`,
    // and `interleaved.field` into O-Machine's four canonical `WireProtocol` drivers.
    pub fn from_models_dev_json(raw_json: &str) -> kernel::Result<Self> {
        let raw: BTreeMap<String, RawProvider> = serde_json::from_str(raw_json).map_err(|err| {
            KernelError::InvalidArgument(format!("invalid models.dev catalog JSON: {err}"))
        })?;

        let mut providers = BTreeMap::new();
        for (key, entry) in raw {
            let provider_id = entry.id.unwrap_or(key);
            let Some((protocol, base_url)) =
                resolve_protocol_and_url(entry.npm.as_deref(), entry.api.as_deref())
            else {
                continue;
            };

            let mut models = BTreeMap::new();
            for (model_key, mut raw_model) in entry.models {
                let model_id = raw_model.id.take().unwrap_or(model_key);
                let normalized = normalize_model(&provider_id, &model_id, raw_model);
                models.insert(model_id, normalized);
            }

            providers.insert(
                provider_id.clone(),
                CatalogProvider {
                    name: entry.name.unwrap_or_else(|| provider_id.clone()),
                    id: provider_id,
                    protocol,
                    base_url,
                    env: entry.env,
                    models,
                },
            );
        }

        Ok(Self { providers })
    }

    /// Fetches and parses a fresh `models.dev` catalog using optional `If-None-Match` (`ETag`).
    pub async fn fetch_models_dev(
        client: &reqwest::Client,
        url: &str,
        etag: Option<&str>,
    ) -> kernel::Result<CatalogFetchOutcome> {
        const CATALOG_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
        const MAX_CATALOG_BYTES: usize = 16 * 1024 * 1024;

        let mut req = client.get(url).timeout(CATALOG_FETCH_TIMEOUT);
        if let Some(tag) = etag.filter(|val| !val.trim().is_empty()) {
            req = req.header(IF_NONE_MATCH, tag);
        }
        let mut resp = req.send().await.map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("fetch models.dev catalog failed: {err}"),
            )
        })?;

        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(CatalogFetchOutcome::NotModified);
        }
        if !resp.status().is_success() {
            return Err(KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!(
                    "models.dev catalog returned HTTP {}",
                    resp.status().as_u16()
                ),
            ));
        }

        let new_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|val| val.to_str().ok())
            .map(str::to_owned);
        let mut raw_bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("read models.dev catalog body failed: {err}"),
            )
        })? {
            if raw_bytes.len().saturating_add(chunk.len()) > MAX_CATALOG_BYTES {
                return Err(KernelError::oracle(
                    OracleErrorKind::Unavailable,
                    format!("models.dev catalog exceeded {MAX_CATALOG_BYTES}-byte safety limit"),
                ));
            }
            raw_bytes.extend_from_slice(&chunk);
        }
        let raw_json = String::from_utf8(raw_bytes).map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("models.dev catalog body is not valid UTF-8: {err}"),
            )
        })?;
        let catalog = Self::from_models_dev_json(&raw_json)?;
        Ok(CatalogFetchOutcome::Updated {
            catalog,
            etag: new_etag,
            raw_json,
        })
    }

    /// Looks up a provider entry by canonical ID.
    #[inline]
    pub fn provider(&self, provider_id: &str) -> Option<&CatalogProvider> {
        self.providers.get(provider_id)
    }

    /// Iterates over all normalized providers in deterministic ID order.
    #[inline]
    pub fn providers(&self) -> impl Iterator<Item = &CatalogProvider> {
        self.providers.values()
    }

    /// Returns total number of normalized providers in the catalog.
    #[inline]
    pub fn provider_count(&self) -> usize {
        self.providers.len()
    }

    /// Looks up a concrete model entry under `provider_id`.
    #[inline]
    pub fn model(&self, provider_id: &str, model_id: &str) -> Option<&CatalogModel> {
        self.providers
            .get(provider_id)
            .and_then(|provider| provider.models.get(model_id))
    }
}

/// Explicitly discovers [`ProviderConfig`] entries from a caller-supplied environment lookup closure.
///
/// For each provider in `catalog`, checks `provider.env` in declared order and picks the first
/// non-empty secret value.
pub fn discover_providers_from_env<F>(
    catalog: &ModelCatalog,
    mut lookup: F,
) -> BTreeMap<String, ProviderConfig>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut discovered = BTreeMap::new();
    for provider in catalog.providers() {
        let secret = provider.env.iter().find_map(|var| {
            lookup(var)
                .map(|val| val.trim().to_owned())
                .filter(|val| !val.is_empty())
        });
        if let Some(api_key) = secret {
            discovered.insert(
                provider.id.clone(),
                ProviderConfig::new(provider.protocol, provider.base_url.clone(), Some(api_key)),
            );
        }
    }
    discovered
}

/// Convenience wrapper reading OS process environment variables via [`discover_providers_from_env`].
pub fn discover_providers_from_process_env(
    catalog: &ModelCatalog,
) -> BTreeMap<String, ProviderConfig> {
    discover_providers_from_env(catalog, |key| std::env::var(key).ok())
}

fn resolve_protocol_and_url(
    npm: Option<&str>,
    explicit_api: Option<&str>,
) -> Option<(WireProtocol, String)> {
    let api = explicit_api
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(|val| val.trim_end_matches('/').to_owned());

    match npm.unwrap_or("") {
        "@ai-sdk/openai" => Some((
            WireProtocol::OpenAiResponses,
            api.unwrap_or_else(|| "https://api.openai.com/v1".to_owned()),
        )),
        "@ai-sdk/anthropic" => Some((
            WireProtocol::Anthropic,
            api.unwrap_or_else(|| "https://api.anthropic.com/v1".to_owned()),
        )),
        "@ai-sdk/google" => Some((
            WireProtocol::Gemini,
            api.unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".to_owned()),
        )),
        "@openrouter/ai-sdk-provider" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://openrouter.ai/api/v1".to_owned()),
        )),
        "@ai-sdk/xai" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.x.ai/v1".to_owned()),
        )),
        "@ai-sdk/groq" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.groq.com/openai/v1".to_owned()),
        )),
        "@ai-sdk/mistral" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.mistral.ai/v1".to_owned()),
        )),
        "@ai-sdk/togetherai" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.together.xyz/v1".to_owned()),
        )),
        "@ai-sdk/deepinfra" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.deepinfra.com/v1/openai".to_owned()),
        )),
        "@ai-sdk/cerebras" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.cerebras.ai/v1".to_owned()),
        )),
        "@ai-sdk/perplexity" => Some((
            WireProtocol::OpenAiChat,
            api.unwrap_or_else(|| "https://api.perplexity.ai".to_owned()),
        )),
        "@ai-sdk/openai-compatible" | "" => api.map(|url| (WireProtocol::OpenAiChat, url)),
        _ => None,
    }
}

fn normalize_model(provider_id: &str, model_id: &str, raw: RawModel) -> CatalogModel {
    let supported_mimes = normalize_modalities(raw.modalities.as_ref().map(|m| m.input.as_slice()));
    let max_context_tokens = raw
        .limit
        .as_ref()
        .and_then(|l| l.context)
        .filter(|&n| n > 0)
        .unwrap_or(128_000);
    let max_output_tokens = raw.limit.as_ref().and_then(|l| l.output).unwrap_or(8_192);

    let pricing = raw.cost.and_then(|cost| {
        Some(ModelPricing {
            input: cost.input?,
            output: cost.output?,
            reasoning: cost.reasoning,
            cache_read: cost.cache_read,
            cache_write: cost.cache_write,
        })
    });

    let interleaved_reasoning_field = match raw.interleaved {
        Some(RawInterleaved::Object { field }) if !field.trim().is_empty() => Some(field),
        Some(RawInterleaved::Other(_) | RawInterleaved::Object { .. }) | None => None,
    };

    let supports_reasoning = raw.reasoning.unwrap_or(false);
    CatalogModel {
        spec: ModelSpec {
            id: model_id.to_owned(),
            vendor: provider_id.to_owned(),
            supported_mimes,
            max_context_tokens,
            max_output_tokens,
            supports_reasoning: Some(supports_reasoning),
        },
        pricing,
        supports_reasoning,
        supports_tool_call: raw.tool_call.unwrap_or(true),
        deprecated: raw
            .status
            .as_deref()
            .is_some_and(|st| st.eq_ignore_ascii_case("deprecated")),
        interleaved_reasoning_field,
    }
}

fn normalize_modalities(input: Option<&[String]>) -> Vec<String> {
    let Some(list) = input else {
        return vec!["text/*".to_owned()];
    };
    let mut mimes = Vec::with_capacity(list.len().max(1));
    for item in list {
        let normalized = match item.trim().to_ascii_lowercase().as_str() {
            "text" => "text/*".to_owned(),
            "image" => "image/*".to_owned(),
            "pdf" => "application/pdf".to_owned(),
            "audio" => "audio/*".to_owned(),
            "video" => "video/*".to_owned(),
            other if other.contains('/') => other.to_owned(),
            _ => continue,
        };
        if !mimes.contains(&normalized) {
            mimes.push(normalized);
        }
    }
    if mimes.is_empty() {
        mimes.push("text/*".to_owned());
    }
    mimes
}

#[derive(Deserialize)]
struct RawProvider {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    npm: Option<String>,
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    models: BTreeMap<String, RawModel>,
}

#[derive(Deserialize)]
struct RawModel {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    reasoning: Option<bool>,
    #[serde(default)]
    tool_call: Option<bool>,
    #[serde(default)]
    interleaved: Option<RawInterleaved>,
    #[serde(default)]
    modalities: Option<RawModalities>,
    #[serde(default)]
    limit: Option<RawLimit>,
    #[serde(default)]
    cost: Option<RawCost>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawInterleaved {
    Object { field: String },
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct RawModalities {
    #[serde(default)]
    input: Vec<String>,
}

#[derive(Deserialize)]
struct RawLimit {
    #[serde(default)]
    context: Option<usize>,
    #[serde(default)]
    output: Option<usize>,
}

#[derive(Deserialize)]
struct RawCost {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    output: Option<f64>,
    #[serde(default)]
    reasoning: Option<f64>,
    #[serde(default)]
    cache_read: Option<f64>,
    #[serde(default)]
    cache_write: Option<f64>,
}
