// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed hot-reloadable runtime configuration for `om-ext-memory`.
//!
//! Single-track precedence:
//! 1. Host-managed declarative `[config]` snapshot ([`ExtensionConfigSnapshot`]) whenever
//!    `!snapshot.extension_id.is_empty()` (authoritative in `oms`-supervised mode).
//! 2. Standalone/sidecar fallback (`MemoryRuntimeConfig` parsed by [`crate::env`]) when running
//!    unmanaged without an `ExtensionHost` config snapshot (`snapshot.extension_id.is_empty()`).

use proto::{ExtensionConfigSnapshot, InferenceTarget, ModelSlot, ReasoningEffort};
use serde::{Deserialize, Serialize};

use crate::contract::{
    CONFIG_KEY_CLUSTER_MIN_ITEMS, CONFIG_KEY_DREAM_IDLE_MINS, CONFIG_KEY_EMBEDDER,
    CONFIG_KEY_HF_ENDPOINT, CONFIG_KEY_MAX_INJECT_BYTES, CONFIG_KEY_MODE, CONFIG_KEY_MODEL,
    CONFIG_KEY_MODEL_SLOT, CONFIG_KEY_REASONING_EFFORT, CONFIG_KEY_RECENCY_ALPHA,
    CONFIG_KEY_RERANKER, CONFIG_KEY_WARM_DEBOUNCE_SECS, EmbedderMode, MemoryError, MemoryMode,
    RerankerMode, Result,
};

/// Default `Zone 3A` UTF-8 injection byte budget (`4_096` bytes).
pub const DEFAULT_MAX_INJECT_BYTES: usize = 4_096;
/// Minimum permitted `Zone 3A` injection byte budget (`512` bytes).
pub const MIN_MAX_INJECT_BYTES: usize = 512;
/// Maximum permitted `Zone 3A` injection byte budget (`32_768` bytes).
pub const MAX_MAX_INJECT_BYTES: usize = 32_768;
/// Default gentle recency tie-break weight (`0.1`).
pub const DEFAULT_RECENCY_ALPHA: f64 = 0.1;
/// Minimum permitted gentle recency tie-break weight (`0.0`).
pub const MIN_RECENCY_ALPHA: f64 = 0.0;
/// Maximum permitted gentle recency tie-break weight (`1.0`).
pub const MAX_RECENCY_ALPHA: f64 = 1.0;
/// Default Warm Observer quiet debounce window (`20` seconds).
pub const DEFAULT_WARM_DEBOUNCE_SECS: u64 = 20;
/// Minimum permitted Warm Observer debounce window in seconds (`5`).
pub const MIN_WARM_DEBOUNCE_SECS: u64 = 5;
/// Maximum permitted Warm Observer debounce window in seconds (`3_600`).
pub const MAX_WARM_DEBOUNCE_SECS: u64 = 3_600;
/// Default Dreamer idle threshold (`20` minutes).
pub const DEFAULT_DREAM_IDLE_MINS: u64 = 20;
/// Minimum permitted Dreamer idle interval in minutes (`5`).
pub const MIN_DREAM_IDLE_MINS: u64 = 5;
/// Maximum permitted Dreamer idle interval in minutes (`1_440`).
pub const MAX_DREAM_IDLE_MINS: u64 = 1_440;
/// Default minimum active cluster size for observation synthesis (`5`).
pub const DEFAULT_CLUSTER_MIN_ITEMS: usize = 5;
/// Minimum permitted observation clustering threshold (`2`).
pub const MIN_CLUSTER_MIN_ITEMS: usize = 2;
/// Maximum permitted observation clustering threshold (`50`).
pub const MAX_CLUSTER_MIN_ITEMS: usize = 50;
/// Maximum UTF-8 byte length of `model` override declared in `extension.toml`.
pub const MAX_MODEL_NAME_BYTES: usize = 256;
/// Maximum UTF-8 byte length of `hf_endpoint` override declared in `extension.toml`.
pub const MAX_HF_ENDPOINT_BYTES: usize = 512;

/// Active validated configuration governing `oms-ext-memory` runtime behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryRuntimeConfig {
    /// Background extraction cadence (`auto`, `sleep_only`, `explicit_only`).
    pub mode: MemoryMode,
    /// Explicit inference target (`ModelSlot::Utility` by default, or explicit concrete Oracle model + effort).
    pub inference_target: InferenceTarget,
    /// Embedding provider mode (`local_onnx` or `disabled`).
    pub embedder: EmbedderMode,
    /// Cross-encoder reranker mode (`local_onnx` or `disabled`).
    pub reranker: RerankerMode,
    /// Optional explicit Hugging Face mirror base URL (`None` = automatic reachability probe).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_endpoint: Option<String>,
    /// Maximum UTF-8 bytes injected per `BeforeInfer` hook into `Zone 3A` (`512..=32_768`).
    pub max_inject_bytes: usize,
    /// Gentle recency tie-break weight applied strictly to admitted candidates (`0.0..=1.0`).
    pub recency_alpha: f64,
    /// Quiet window in seconds after Foreground turn completion before warm extraction (`5..=3_600`).
    pub warm_debounce_secs: u64,
    /// Idle minutes before automatic sleep-time consolidation (`5..=1_440`).
    pub dream_idle_mins: u64,
    /// Minimum active memories in a bank/entity cluster before synthesizing an observation (`2..=50`).
    pub cluster_min_items: usize,
}

impl Default for MemoryRuntimeConfig {
    fn default() -> Self {
        Self {
            mode: MemoryMode::Auto,
            inference_target: InferenceTarget::Slot(ModelSlot::Utility),
            embedder: EmbedderMode::LocalOnnx,
            reranker: RerankerMode::LocalOnnx,
            hf_endpoint: None,
            max_inject_bytes: DEFAULT_MAX_INJECT_BYTES,
            recency_alpha: DEFAULT_RECENCY_ALPHA,
            warm_debounce_secs: DEFAULT_WARM_DEBOUNCE_SECS,
            dream_idle_mins: DEFAULT_DREAM_IDLE_MINS,
            cluster_min_items: DEFAULT_CLUSTER_MIN_ITEMS,
        }
    }
}

impl MemoryRuntimeConfig {
    /// Validates every field against the declarative bounds declared in `extension.toml`.
    pub fn validate(&self) -> Result<()> {
        if let InferenceTarget::Model { ref model, .. } = self.inference_target {
            if model.trim().is_empty() {
                return Err(MemoryError::InvalidArgument(format!(
                    "{CONFIG_KEY_MODEL} must not be empty when {CONFIG_KEY_MODEL_SLOT} = 'custom'"
                )));
            }
            if model.len() > MAX_MODEL_NAME_BYTES {
                return Err(MemoryError::InvalidArgument(format!(
                    "{CONFIG_KEY_MODEL} length {} exceeds max {MAX_MODEL_NAME_BYTES} bytes",
                    model.len()
                )));
            }
        }
        if let Some(ref endpoint) = self.hf_endpoint
            && endpoint.len() > MAX_HF_ENDPOINT_BYTES
        {
            return Err(MemoryError::InvalidArgument(format!(
                "{CONFIG_KEY_HF_ENDPOINT} length {} exceeds max {MAX_HF_ENDPOINT_BYTES} bytes",
                endpoint.len()
            )));
        }
        if !(MIN_MAX_INJECT_BYTES..=MAX_MAX_INJECT_BYTES).contains(&self.max_inject_bytes) {
            return Err(MemoryError::InvalidArgument(format!(
                "{CONFIG_KEY_MAX_INJECT_BYTES} {} out of bounds ({MIN_MAX_INJECT_BYTES}..={MAX_MAX_INJECT_BYTES})",
                self.max_inject_bytes
            )));
        }
        if !self.recency_alpha.is_finite()
            || !(MIN_RECENCY_ALPHA..=MAX_RECENCY_ALPHA).contains(&self.recency_alpha)
        {
            return Err(MemoryError::InvalidArgument(format!(
                "{CONFIG_KEY_RECENCY_ALPHA} {} out of bounds ({MIN_RECENCY_ALPHA}..={MAX_RECENCY_ALPHA})",
                self.recency_alpha
            )));
        }
        if !(MIN_WARM_DEBOUNCE_SECS..=MAX_WARM_DEBOUNCE_SECS).contains(&self.warm_debounce_secs) {
            return Err(MemoryError::InvalidArgument(format!(
                "{CONFIG_KEY_WARM_DEBOUNCE_SECS} {} out of bounds ({MIN_WARM_DEBOUNCE_SECS}..={MAX_WARM_DEBOUNCE_SECS})",
                self.warm_debounce_secs
            )));
        }
        if !(MIN_DREAM_IDLE_MINS..=MAX_DREAM_IDLE_MINS).contains(&self.dream_idle_mins) {
            return Err(MemoryError::InvalidArgument(format!(
                "{CONFIG_KEY_DREAM_IDLE_MINS} {} out of bounds ({MIN_DREAM_IDLE_MINS}..={MAX_DREAM_IDLE_MINS})",
                self.dream_idle_mins
            )));
        }
        if !(MIN_CLUSTER_MIN_ITEMS..=MAX_CLUSTER_MIN_ITEMS).contains(&self.cluster_min_items) {
            return Err(MemoryError::InvalidArgument(format!(
                "{CONFIG_KEY_CLUSTER_MIN_ITEMS} {} out of bounds ({MIN_CLUSTER_MIN_ITEMS}..={MAX_CLUSTER_MIN_ITEMS})",
                self.cluster_min_items
            )));
        }
        Ok(())
    }

    /// Resolves the single-track effective configuration from a host [`ExtensionConfigSnapshot`]
    /// and a standalone `fallback`.
    ///
    /// When `snapshot.extension_id` is non-empty (managed by `oms` `ExtensionHost`), `snapshot` is
    /// the sole authoritative source (with manifest defaults filling any omitted hidden conditional
    /// fields). When `snapshot.extension_id` is empty (unmanaged standalone sidecar), `fallback` is
    /// returned verbatim.
    #[must_use]
    pub fn resolve(snapshot: &ExtensionConfigSnapshot, fallback: &Self) -> Self {
        if snapshot.extension_id.is_empty() {
            return fallback.clone();
        }
        let defaults = Self::default();

        let mode = snapshot
            .str(CONFIG_KEY_MODE)
            .and_then(|v| MemoryMode::parse(v).ok())
            .unwrap_or(defaults.mode);
        let inference_target = resolve_inference_target(snapshot);
        let embedder = snapshot
            .str(CONFIG_KEY_EMBEDDER)
            .and_then(|v| EmbedderMode::parse(v).ok())
            .unwrap_or(defaults.embedder);
        let reranker = if embedder == EmbedderMode::Disabled {
            RerankerMode::Disabled
        } else {
            snapshot
                .str(CONFIG_KEY_RERANKER)
                .and_then(|v| RerankerMode::parse(v).ok())
                .unwrap_or(defaults.reranker)
        };
        let hf_endpoint = if embedder == EmbedderMode::Disabled {
            None
        } else {
            snapshot
                .str(CONFIG_KEY_HF_ENDPOINT)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let max_inject_bytes = snapshot
            .i64(CONFIG_KEY_MAX_INJECT_BYTES)
            .and_then(|v| usize::try_from(v).ok())
            .map_or(defaults.max_inject_bytes, |v| {
                v.clamp(MIN_MAX_INJECT_BYTES, MAX_MAX_INJECT_BYTES)
            });
        let recency_alpha = snapshot
            .f64(CONFIG_KEY_RECENCY_ALPHA)
            .filter(|v| v.is_finite())
            .map_or(defaults.recency_alpha, |v| {
                v.clamp(MIN_RECENCY_ALPHA, MAX_RECENCY_ALPHA)
            });
        let warm_debounce_secs = snapshot
            .i64(CONFIG_KEY_WARM_DEBOUNCE_SECS)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(defaults.warm_debounce_secs, |v| {
                v.clamp(MIN_WARM_DEBOUNCE_SECS, MAX_WARM_DEBOUNCE_SECS)
            });
        let dream_idle_mins = snapshot
            .i64(CONFIG_KEY_DREAM_IDLE_MINS)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(defaults.dream_idle_mins, |v| {
                v.clamp(MIN_DREAM_IDLE_MINS, MAX_DREAM_IDLE_MINS)
            });
        let cluster_min_items = snapshot
            .i64(CONFIG_KEY_CLUSTER_MIN_ITEMS)
            .and_then(|v| usize::try_from(v).ok())
            .map_or(defaults.cluster_min_items, |v| {
                v.clamp(MIN_CLUSTER_MIN_ITEMS, MAX_CLUSTER_MIN_ITEMS)
            });

        Self {
            mode,
            inference_target,
            embedder,
            reranker,
            hf_endpoint,
            max_inject_bytes,
            recency_alpha,
            warm_debounce_secs,
            dream_idle_mins,
            cluster_min_items,
        }
    }
}

fn resolve_inference_target(snapshot: &ExtensionConfigSnapshot) -> InferenceTarget {
    let raw_slot = snapshot
        .str(CONFIG_KEY_MODEL_SLOT)
        .map_or("utility", str::trim);
    if raw_slot.eq_ignore_ascii_case("custom") {
        let model = snapshot
            .str(CONFIG_KEY_MODEL)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let reasoning_effort = snapshot
            .str(CONFIG_KEY_REASONING_EFFORT)
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("provider_default"))
            .and_then(|v| v.parse::<ReasoningEffort>().ok());
        if let Some(model) = model {
            return InferenceTarget::Model {
                model,
                reasoning_effort,
            };
        }
        return InferenceTarget::Slot(ModelSlot::Utility);
    }
    let slot = raw_slot.parse::<ModelSlot>().unwrap_or(ModelSlot::Utility);
    InferenceTarget::Slot(slot)
}
