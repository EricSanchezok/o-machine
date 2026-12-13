// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Built-in Cerebellum protocol catalog presets (`<ns>.cerebellum.catalog`) and live multi-model
//! gateway discovery (`<ns>.cerebellum.discover_models`, e.g. `OpenRouter` Decisions).

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use sdk::CancelToken;
use serde::Deserialize;

use crate::cerebellum::driver::{run_bounded, truncate_diag};
use crate::contract::{
    CerebellumCatalogPresetModel, CerebellumCatalogProtocol, CerebellumCatalogResponse,
    CerebellumDiscoverModelsRequest, CerebellumDiscoverModelsResponse, CerebellumProtocol,
    DiscoveredCerebellumModel, EmbodiedError, Result,
};

/// Canonical public `OpenRouter` endpoint listing all live decision-modality models.
pub(crate) const OPENROUTER_DECISION_MODELS_URL: &str =
    "https://openrouter.ai/api/v1/models?output_modalities=decisions";

const DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(300);
const DISCOVERY_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Returns the compiled-in protocol catalog and curated recommended models for multi-client forms.
#[must_use]
pub(crate) fn builtin_cerebellum_catalog() -> CerebellumCatalogResponse {
    let protocols = CerebellumProtocol::ALL
        .iter()
        .copied()
        .map(|protocol| CerebellumCatalogProtocol {
            protocol,
            display_name: protocol.display_name().to_owned(),
            category: protocol.category(),
            description: protocol.description().to_owned(),
            default_endpoint: protocol.default_endpoint().map(str::to_owned),
            default_model: protocol.default_model().map(str::to_owned),
            default_auth_header: protocol.default_auth_header().map(str::to_owned),
            default_env_vars: protocol
                .default_env_vars()
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            default_action_modes: protocol.default_action_modes(),
            requires_endpoint: protocol.requires_endpoint(),
            requires_model: protocol.requires_model(),
            supports_vision_by_default: protocol.supports_vision_by_default(),
            supports_live_model_discovery: protocol.supports_live_model_discovery(),
            recommended_models: curated_models_for_protocol(protocol),
        })
        .collect();
    CerebellumCatalogResponse { protocols }
}

fn curated_models_for_protocol(protocol: CerebellumProtocol) -> Vec<CerebellumCatalogPresetModel> {
    match protocol {
        CerebellumProtocol::OpenRouterDecisions => vec![
            preset(
                "liquid/d1.3-ultra",
                "LiquidAI: d1.3-ultra",
                true,
                Some(65_536),
                Some(0.042),
                "Top-ranked multimodal decision model balancing accuracy, calibration, and low cost.",
            ),
            preset(
                "cloudflare/clef-2",
                "Cloudflare: Clef 2",
                true,
                Some(65_536),
                Some(0.24),
                "High-accuracy flagship vision decision model for complex visual grounding.",
            ),
            preset(
                "google/gemini-decision-1",
                "Google: Gemini Decision 1",
                true,
                Some(262_144),
                Some(0.10),
                "Well-calibrated multimodal decision model supporting text, image, audio, video, and files.",
            ),
            preset(
                "openai/gpt-6-luna-decisions",
                "OpenAI: GPT-6 Luna Decisions",
                true,
                Some(1_050_000),
                Some(0.10),
                "1M-context multimodal decision model with strong complex rule adherence.",
            ),
            preset(
                "typesafe/jev-1.14",
                "TypeSafe: Jev 1.14",
                true,
                Some(262_144),
                Some(0.042),
                "Ultra-low-latency System-1 decision model optimized for rapid action routing.",
            ),
            preset(
                "perplexity/pplx-decider-v1.3:free",
                "Perplexity: Decider V1.3 (free)",
                true,
                Some(262_144),
                Some(0.0),
                "Zero-cost multimodal decision model suitable for experimentation and testing.",
            ),
        ],
        CerebellumProtocol::TypeSafeSystemOne => vec![preset(
            "jev-latest",
            "TypeSafe Jev Latest",
            true,
            Some(262_144),
            Some(0.042),
            "Official TypeSafe AI SystemOne flagship alias with low-latency parallel evaluation.",
        )],
        CerebellumProtocol::GeminiDecisions => vec![preset(
            "gemini-decision-1",
            "Google Gemini Decision 1",
            true,
            Some(262_144),
            Some(0.10),
            "Direct Google Gemini Decisions endpoint using x-goog-api-key and native multimodal input.",
        )],
        CerebellumProtocol::OpenAiDecisions => vec![preset(
            "gpt-6-luna",
            "OpenAI GPT-6 Luna",
            true,
            Some(1_050_000),
            Some(0.10),
            "Direct OpenAI Decisions endpoint with prompt caching and multimodal image input.",
        )],
        CerebellumProtocol::DecisionEvaluate
        | CerebellumProtocol::OpenAiChat
        | CerebellumProtocol::ActionChunk
        | CerebellumProtocol::HttpCustom => Vec::new(),
    }
}

fn preset(
    id: &str,
    name: &str,
    supports_vision: bool,
    context_length: Option<u64>,
    prompt_price_per_million_usd: Option<f64>,
    summary: &str,
) -> CerebellumCatalogPresetModel {
    CerebellumCatalogPresetModel {
        id: id.to_owned(),
        name: name.to_owned(),
        supports_vision,
        context_length,
        prompt_price_per_million_usd,
        summary: summary.to_owned(),
    }
}

struct CachedDiscoveryEntry {
    fetched_at: Instant,
    fetched_at_ms: i64,
    models: Vec<DiscoveredCerebellumModel>,
}

/// In-memory TTL cache for live remote decision-model discovery keyed by resolved catalog URL.
#[derive(Default)]
pub(crate) struct ModelDiscoveryCache {
    entries: RwLock<BTreeMap<String, CachedDiscoveryEntry>>,
}

impl ModelDiscoveryCache {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Queries and filters live decision models for `req.protocol`.
    pub(crate) async fn discover(
        &self,
        http: &reqwest::Client,
        req: &CerebellumDiscoverModelsRequest,
        now_ms: i64,
        cancel: &CancelToken,
    ) -> Result<CerebellumDiscoverModelsResponse> {
        if !req.protocol.supports_live_model_discovery() {
            return Err(EmbodiedError::InvalidArgument(format!(
                "protocol '{}' does not support live model discovery (use 'openrouter_decisions' or inspect cerebellum.catalog)",
                req.protocol.as_str()
            )));
        }

        let source_url = resolve_openrouter_models_url(req.endpoint.as_deref())?;
        if !req.refresh
            && let Some((fetched_at_ms, models)) = self.get_fresh(&source_url)
        {
            return Ok(CerebellumDiscoverModelsResponse {
                protocol: req.protocol,
                source_url,
                cached: true,
                fetched_at_ms,
                models: filter_discovered_models(&models, req),
            });
        }

        let models = fetch_openrouter_models(http, &source_url, cancel).await?;
        {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(
                source_url.clone(),
                CachedDiscoveryEntry {
                    fetched_at: Instant::now(),
                    fetched_at_ms: now_ms,
                    models: models.clone(),
                },
            );
        }

        Ok(CerebellumDiscoverModelsResponse {
            protocol: req.protocol,
            source_url,
            cached: false,
            fetched_at_ms: now_ms,
            models: filter_discovered_models(&models, req),
        })
    }

    fn get_fresh(&self, source_url: &str) -> Option<(i64, Vec<DiscoveredCerebellumModel>)> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.get(source_url)?;
        if entry.fetched_at.elapsed() <= DISCOVERY_CACHE_TTL {
            Some((entry.fetched_at_ms, entry.models.clone()))
        } else {
            None
        }
    }
}

fn resolve_openrouter_models_url(endpoint: Option<&str>) -> Result<String> {
    let Some(raw) = endpoint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(OPENROUTER_DECISION_MODELS_URL.to_owned());
    };
    if !(raw.starts_with("http://") || raw.starts_with("https://")) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "discover_models endpoint '{raw}' must start with http:// or https://"
        )));
    }
    let parsed = url::Url::parse(raw).map_err(|err| {
        EmbodiedError::InvalidArgument(format!("invalid discover_models endpoint '{raw}': {err}"))
    })?;
    let path = parsed.path().trim_end_matches('/').to_ascii_lowercase();
    if path.ends_with("/models") {
        if parsed.query().is_some() {
            return Ok(raw.to_owned());
        }
        return Ok(format!("{raw}?output_modalities=decisions"));
    }
    let origin = parsed.origin().ascii_serialization();
    Ok(format!(
        "{origin}/api/v1/models?output_modalities=decisions"
    ))
}

fn filter_discovered_models(
    models: &[DiscoveredCerebellumModel],
    req: &CerebellumDiscoverModelsRequest,
) -> Vec<DiscoveredCerebellumModel> {
    let needle = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_ascii_lowercase);
    models
        .iter()
        .filter(|m| !req.vision_only || m.supports_vision)
        .filter(|m| !req.free_only || m.is_free)
        .filter(|m| {
            needle.as_ref().is_none_or(|q| {
                m.id.to_ascii_lowercase().contains(q) || m.name.to_ascii_lowercase().contains(q)
            })
        })
        .cloned()
        .collect()
}

#[derive(Debug, Deserialize)]
struct OpenRouterModelsEnvelope {
    #[serde(default)]
    data: Vec<RawOpenRouterModel>,
}

#[derive(Debug, Deserialize)]
struct RawOpenRouterModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    created: Option<i64>,
    #[serde(default)]
    architecture: Option<RawOpenRouterArchitecture>,
    #[serde(default)]
    pricing: Option<RawOpenRouterPricing>,
}

#[derive(Debug, Deserialize)]
struct RawOpenRouterArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawOpenRouterPricing {
    #[serde(default)]
    prompt: Option<String>,
}

async fn fetch_openrouter_models(
    http: &reqwest::Client,
    url: &str,
    cancel: &CancelToken,
) -> Result<Vec<DiscoveredCerebellumModel>> {
    let resp = run_bounded(
        http.get(url).send(),
        DISCOVERY_HTTP_TIMEOUT,
        cancel,
        "openrouter discover_models",
    )
    .await?;
    let status = resp.status();
    let body = run_bounded(
        resp.text(),
        DISCOVERY_HTTP_TIMEOUT,
        cancel,
        "openrouter discover_models body",
    )
    .await?;
    if !status.is_success() {
        return Err(EmbodiedError::Transport(format!(
            "openrouter discover_models HTTP {status}: {}",
            truncate_diag(&body)
        )));
    }
    let parsed: OpenRouterModelsEnvelope = serde_json::from_str(&body).map_err(|err| {
        EmbodiedError::Transport(format!("invalid openrouter models JSON response: {err}"))
    })?;

    Ok(parsed
        .data
        .into_iter()
        .map(|raw| {
            let input_modalities = raw
                .architecture
                .map_or_else(Vec::new, |a| a.input_modalities);
            let supports_vision = input_modalities
                .iter()
                .any(|m| m.eq_ignore_ascii_case("image"));
            let per_token = raw
                .pricing
                .and_then(|p| p.prompt)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            let prompt_price_per_million_usd =
                (per_token * 1_000_000.0 * 10_000.0).round() / 10_000.0;
            let is_free = prompt_price_per_million_usd <= f64::EPSILON;
            DiscoveredCerebellumModel {
                name: raw.name.unwrap_or_else(|| raw.id.clone()),
                id: raw.id,
                context_length: raw.context_length.unwrap_or(0),
                input_modalities,
                supports_vision,
                prompt_price_per_million_usd,
                is_free,
                created_at_secs: raw.created,
            }
        })
        .collect())
}
