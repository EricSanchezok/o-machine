// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Permanent async [`Embedder`] and [`Reranker`] trait boundaries, model-calibrated cosine
//! thresholds, pure safe-Rust vector math & serialization, and lightweight disabled/unattached
//! fallback providers.
//!
//! Production local CPU ONNX implementations (`LocalOnnxEmbedder` and `LocalOnnxReranker`) live in
//! [`crate::model`] behind these exact traits without coupling retrieval, storage, or handlers.

use std::sync::RwLock;

use async_trait::async_trait;

use crate::config::MemoryRuntimeConfig;
use crate::contract::{EmbedderMode, ProviderStatus, RerankerMode, Result};

/// E5-calibrated minimum cosine similarity required for vector-arm candidate admission.
///
/// Empirically calibrated on `Xenova/multilingual-e5-small` INT8 (`InfoNCE` cosine compression
/// clusters unrelated CJK/EN pairs around `0.74..0.81` while true cross-lingual paraphrases score
/// `>= 0.86`).
pub const DEFAULT_E5_MIN_ADMIT_SIM: f32 = 0.82;
/// E5-calibrated minimum cosine similarity for automatic same-bank `semantic` graph bridges.
pub const DEFAULT_E5_SEMANTIC_EDGE_SIM: f32 = 0.84;
/// E5-calibrated cosine similarity threshold for write-time near-duplicate reinforcement.
///
/// Empirically calibrated on `Xenova/multilingual-e5-small` INT8: true cross-phrasing repeats
/// score `>= 0.965`, while preference updates / opposing statements on the same subject can
/// cluster at `0.90..0.96` and must reach the Cold Path conflict resolver rather than being
/// silently merged as reinforcements.
pub const DEFAULT_E5_NEAR_DUP_SIM: f32 = 0.965;
/// Default calibrated cross-encoder relevance probability floor for precision abstention.
///
/// Empirically calibrated against `cross-encoder/mmarco-mMiniLMv2-L12-H384-v1` INT8 on ORT 1.22
/// (`ort = "=2.0.0-rc.10"`): unrelated pairs score `0.0006..0.0040`, while true cross-lingual
/// CJK↔EN technical paraphrases score `0.34..0.95` (>85x separation).
pub const DEFAULT_RERANKER_MIN_SCORE: f32 = 0.25;

/// Model-specific cosine thresholds used across retrieval admission, graph weaving, and dedup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmbeddingCalibration {
    /// Minimum cosine similarity for admitting a vector-arm candidate into RRF.
    pub min_admit_sim: f32,
    /// Minimum cosine similarity for creating automatic Top-3 same-bank `semantic` edges.
    pub semantic_edge_sim: f32,
    /// Minimum cosine similarity for reinforcing an existing same-bank memory instead of cloning.
    pub near_dup_sim: f32,
}

impl Default for EmbeddingCalibration {
    fn default() -> Self {
        Self {
            min_admit_sim: DEFAULT_E5_MIN_ADMIT_SIM,
            semantic_edge_sim: DEFAULT_E5_SEMANTIC_EDGE_SIM,
            near_dup_sim: DEFAULT_E5_NEAR_DUP_SIM,
        }
    }
}

/// Pluggable dense text embedding provider.
///
/// Returning `Ok(None)` signals graceful fallback (disabled or weights downloading) so callers
/// continue serving lexical + graph + temporal recall without failing requests.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Stable model identifier persisted in `memory_meta` to detect incompatible vector spaces.
    fn model_id(&self) -> &str;

    /// Output vector dimensionality (`0` when disabled/uninitialized).
    fn dim(&self) -> usize;

    /// Live readiness status reported in `memory.status` and `memory.test_config`.
    fn status(&self) -> ProviderStatus;

    /// Model-calibrated cosine similarity thresholds.
    fn calibration(&self) -> EmbeddingCalibration {
        EmbeddingCalibration::default()
    }

    /// Reconciles live configuration updates triggered by `ExtensionHandler::on_config_changed`.
    fn apply_config(&self, _config: &MemoryRuntimeConfig) {}

    /// Embeds a search query (applying model-specific prefixes such as `"query: "` for E5).
    async fn embed_query(&self, text: &str) -> Result<Option<Vec<f32>>>;

    /// Embeds a batch of stored memory passages (applying `"passage: "` for E5).
    async fn embed_passages(&self, texts: &[String]) -> Result<Vec<Option<Vec<f32>>>>;
}

/// Pluggable cross-encoder reranker producing calibrated `[0.0, 1.0]` relevance probabilities.
///
/// Returning `Ok(None)` signals graceful fallback to calibrated multi-signal abstention.
#[async_trait]
pub trait Reranker: Send + Sync {
    /// Stable reranker model identifier.
    fn model_id(&self) -> &str;

    /// Live readiness status reported in `memory.status` and `memory.test_config`.
    fn status(&self) -> ProviderStatus;

    /// Minimum top probability required to avoid abstaining.
    fn min_score(&self) -> f32 {
        DEFAULT_RERANKER_MIN_SCORE
    }

    /// Reconciles live configuration updates triggered by `ExtensionHandler::on_config_changed`.
    fn apply_config(&self, _config: &MemoryRuntimeConfig) {}

    /// Scores `(query, passage)` pairs, returning one `[0.0, 1.0]` probability per passage.
    async fn score_pairs(&self, query: &str, passages: &[&str]) -> Result<Option<Vec<f32>>>;
}

/// Lightweight graceful-degradation [`Embedder`] used when no ONNX provider is attached or when
/// `embedder = "disabled"`.
#[derive(Debug)]
pub struct FallbackEmbedder {
    mode: RwLock<EmbedderMode>,
}

impl FallbackEmbedder {
    /// Constructs a [`FallbackEmbedder`] initialized to `mode`.
    #[must_use]
    pub const fn new(mode: EmbedderMode) -> Self {
        Self {
            mode: RwLock::new(mode),
        }
    }

    fn current_mode(&self) -> EmbedderMode {
        *self
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl Embedder for FallbackEmbedder {
    fn model_id(&self) -> &'static str {
        "none"
    }

    fn dim(&self) -> usize {
        0
    }

    fn status(&self) -> ProviderStatus {
        match self.current_mode() {
            EmbedderMode::Disabled => ProviderStatus::Disabled,
            EmbedderMode::LocalOnnx => ProviderStatus::Unavailable {
                reason:
                    "local_onnx embedder not attached; serving lexical + graph + temporal recall"
                        .to_owned(),
            },
        }
    }

    fn apply_config(&self, config: &MemoryRuntimeConfig) {
        let mut guard = self
            .mode
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = config.embedder;
    }

    async fn embed_query(&self, _text: &str) -> Result<Option<Vec<f32>>> {
        Ok(None)
    }

    async fn embed_passages(&self, texts: &[String]) -> Result<Vec<Option<Vec<f32>>>> {
        Ok(vec![None; texts.len()])
    }
}

/// Lightweight graceful-degradation [`Reranker`] used when no ONNX provider is attached or when
/// `reranker = "disabled"`.
#[derive(Debug)]
pub struct FallbackReranker {
    mode: RwLock<RerankerMode>,
}

impl FallbackReranker {
    /// Constructs a [`FallbackReranker`] initialized to `mode`.
    #[must_use]
    pub const fn new(mode: RerankerMode) -> Self {
        Self {
            mode: RwLock::new(mode),
        }
    }

    fn current_mode(&self) -> RerankerMode {
        *self
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl Reranker for FallbackReranker {
    fn model_id(&self) -> &'static str {
        "none"
    }

    fn status(&self) -> ProviderStatus {
        match self.current_mode() {
            RerankerMode::Disabled => ProviderStatus::Disabled,
            RerankerMode::LocalOnnx => ProviderStatus::Unavailable {
                reason:
                    "local_onnx reranker not attached; using calibrated multi-signal abstention"
                        .to_owned(),
            },
        }
    }

    fn apply_config(&self, config: &MemoryRuntimeConfig) {
        let mut guard = self
            .mode
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = config.reranker;
    }

    async fn score_pairs(&self, _query: &str, _passages: &[&str]) -> Result<Option<Vec<f32>>> {
        Ok(None)
    }
}

/// Normalizes `vec` in-place to unit L2 length. Returns `false` if empty or near-zero/non-finite.
pub fn l2_normalize(vec: &mut [f32]) -> bool {
    if vec.is_empty() {
        return false;
    }
    let norm_sq: f32 = vec.iter().map(|v| v * v).sum();
    if !norm_sq.is_finite() || norm_sq <= 1e-12 {
        return false;
    }
    let inv = 1.0_f32 / norm_sq.sqrt();
    for val in vec.iter_mut() {
        *val *= inv;
    }
    true
}

/// Pure safe-Rust dot product between two equal-length unit vectors (cosine similarity).
#[inline]
#[must_use]
pub fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Encodes an `f32` slice as compact little-endian bytes for SQLite `BLOB` storage (zero `unsafe`).
#[must_use]
pub fn encode_f32_le(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len().saturating_mul(4));
    for val in vec {
        bytes.extend_from_slice(&val.to_le_bytes());
    }
    bytes
}

/// Decodes little-endian `f32` bytes from a SQLite `BLOB`, rejecting misaligned or non-finite data.
#[must_use]
pub fn decode_f32_le(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() {
        return None;
    }
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let val = f32::from_le_bytes(*chunk);
        if !val.is_finite() {
            return None;
        }
        out.push(val);
    }
    Some(out)
}
