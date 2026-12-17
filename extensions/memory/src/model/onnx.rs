// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure safe-Rust ONNX Runtime (`ort`) + Hugging Face `tokenizers` implementations of [`Embedder`]
//! and [`Reranker`]:
//! - [`LocalOnnxEmbedder`]: `Xenova/multilingual-e5-small` INT8 (`384`-dim, strict `"query: "` /
//!   `"passage: "` prefixes, attention-masked mean pooling, L2 unit normalization).
//! - [`LocalOnnxReranker`]: `cross-encoder/mmarco-mMiniLMv2-L12-H384-v1` INT8 (pair tokenization,
//!   logit extraction, numerically stable logistic sigmoid `[0.0, 1.0]`).

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use ort::execution_providers::CPUExecutionProvider;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use tokenizers::{
    EncodeInput, PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationParams,
};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tracing::info;

use crate::config::MemoryRuntimeConfig;
use crate::contract::{EmbedderMode, MemoryError, ProviderStatus, RerankerMode, Result};
use crate::embed::{Embedder, Reranker, l2_normalize};
use crate::model::hub::CachedModelPaths;
use crate::model::{
    E5_SMALL_DIM, E5_SMALL_INT8_BUNDLE, MMARCO_MINILM_INT8_BUNDLE, ModelBundleSpec,
};
use crate::util::truncate_utf8_bytes;

const MAX_SEQUENCE_LENGTH: usize = 512;
const MAX_QUERY_INPUT_BYTES: usize = 1_024;
const MAX_PASSAGE_INPUT_BYTES: usize = 4_096;
const PASSAGE_BATCH_SIZE: usize = 4;
const RERANK_BATCH_SIZE: usize = 8;
const MAX_HOT_YIELD_WAIT: Duration = Duration::from_secs(2);

static SHARED_ORT_INIT: OnceLock<()> = OnceLock::new();

#[derive(Debug)]
enum OnnxProviderState<T> {
    Disabled,
    PendingDownload,
    Loading,
    Ready(Arc<T>),
    Unavailable { reason: String },
}

impl<T> OnnxProviderState<T> {
    fn to_provider_status(&self) -> ProviderStatus {
        match self {
            Self::Disabled => ProviderStatus::Disabled,
            Self::PendingDownload => ProviderStatus::PendingDownload,
            Self::Loading => ProviderStatus::Loading,
            Self::Ready(_) => ProviderStatus::Ready,
            Self::Unavailable { reason } => ProviderStatus::Unavailable {
                reason: reason.clone(),
            },
        }
    }
}

fn offload_drop_state<T: Send + Sync + 'static>(prev: OnnxProviderState<T>) {
    if let OnnxProviderState::Ready(loaded) = prev {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || drop(loaded));
        } else {
            drop(loaded);
        }
    }
}

/// RAII guard marking a shared `AtomicBool` abandoned when dropped before [`Self::mark_completed`].
#[derive(Debug)]
pub struct AbandonOnDropGuard {
    abandoned: Arc<AtomicBool>,
    completed: bool,
}

impl Default for AbandonOnDropGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl AbandonOnDropGuard {
    /// Constructs a new [`AbandonOnDropGuard`] initialized with `abandoned = false`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            abandoned: Arc::new(AtomicBool::new(false)),
            completed: false,
        }
    }

    /// Returns a clone of the shared abandonment flag checked by blocking ONNX workers.
    #[must_use]
    pub fn abandoned_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abandoned)
    }

    /// Marks the guarded operation complete so dropping this guard does not set `abandoned`.
    pub fn mark_completed(&mut self) {
        self.completed = true;
    }

    fn abandon_if_incomplete(&self) {
        if !self.completed {
            self.abandoned.store(true, Ordering::Release);
        }
    }
}

impl Drop for AbandonOnDropGuard {
    fn drop(&mut self) {
        self.abandon_if_incomplete();
    }
}

/// Cooperative hot-path preemption gate letting latency-sensitive `BeforeInfer` queries preempt
/// background passage embedding chunks without lost wakeups.
#[derive(Debug)]
pub struct HotYieldGate {
    hot_waiters: AtomicUsize,
    hot_idle: Notify,
}

impl Default for HotYieldGate {
    fn default() -> Self {
        Self::new()
    }
}

impl HotYieldGate {
    /// Creates an idle [`HotYieldGate`] with zero active hot queries.
    #[must_use]
    pub fn new() -> Self {
        Self {
            hot_waiters: AtomicUsize::new(0),
            hot_idle: Notify::new(),
        }
    }

    /// Registers an active hot query and returns an RAII guard releasing it on drop.
    #[must_use]
    pub fn enter_hot(&self) -> HotWaiterGuard<'_> {
        self.hot_waiters.fetch_add(1, Ordering::AcqRel);
        HotWaiterGuard {
            gate: self,
            abandon: AbandonOnDropGuard::new(),
        }
    }

    /// Waits (bounded by `MAX_HOT_YIELD_WAIT`) until all active hot queries finish.
    pub async fn wait_for_hot_idle(&self) {
        if self.hot_waiters.load(Ordering::Acquire) == 0 {
            return;
        }
        let _ = tokio::time::timeout(MAX_HOT_YIELD_WAIT, async {
            loop {
                let notified = self.hot_idle.notified();
                tokio::pin!(notified);
                let _ = notified.as_mut().enable();
                if self.hot_waiters.load(Ordering::Acquire) == 0 {
                    break;
                }
                notified.await;
            }
        })
        .await;
    }
}

/// RAII guard tracking an in-flight `BeforeInfer` query on [`HotYieldGate`].
#[derive(Debug)]
pub struct HotWaiterGuard<'a> {
    gate: &'a HotYieldGate,
    abandon: AbandonOnDropGuard,
}

impl HotWaiterGuard<'_> {
    /// Returns the shared abandonment flag checked by blocking ONNX workers.
    #[must_use]
    pub fn abandoned_flag(&self) -> Arc<AtomicBool> {
        self.abandon.abandoned_flag()
    }

    /// Marks the hot query complete so dropping this guard does not set `abandoned`.
    pub fn mark_completed(&mut self) {
        self.abandon.mark_completed();
    }
}

impl Drop for HotWaiterGuard<'_> {
    fn drop(&mut self) {
        self.abandon.abandon_if_incomplete();
        if self.gate.hot_waiters.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.gate.hot_idle.notify_waiters();
        }
    }
}

struct LoadedEmbedder {
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    has_token_type_ids: bool,
    dim: usize,
    hot_gate: HotYieldGate,
}

impl LoadedEmbedder {
    fn enter_hot_query(&self) -> HotWaiterGuard<'_> {
        self.hot_gate.enter_hot()
    }

    async fn wait_for_hot_idle(&self) {
        self.hot_gate.wait_for_hot_idle().await;
    }
}

impl std::fmt::Debug for LoadedEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedEmbedder")
            .field("dim", &self.dim)
            .field("has_token_type_ids", &self.has_token_type_ids)
            .finish_non_exhaustive()
    }
}

struct LoadedReranker {
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    has_token_type_ids: bool,
}

impl std::fmt::Debug for LoadedReranker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedReranker")
            .field("has_token_type_ids", &self.has_token_type_ids)
            .finish_non_exhaustive()
    }
}

/// Local CPU INT8 ONNX dense text embedder (`intfloat/multilingual-e5-small`).
#[derive(Debug)]
pub struct LocalOnnxEmbedder {
    bundle: &'static ModelBundleSpec,
    dim: usize,
    state: Arc<RwLock<OnnxProviderState<LoadedEmbedder>>>,
    generation: AtomicU64,
    load_lock: AsyncMutex<()>,
}

impl LocalOnnxEmbedder {
    /// Constructs a [`LocalOnnxEmbedder`] bound to [`E5_SMALL_INT8_BUNDLE`] (`384`-dim).
    #[must_use]
    pub fn new(mode: EmbedderMode) -> Self {
        Self::with_bundle(&E5_SMALL_INT8_BUNDLE, E5_SMALL_DIM, mode)
    }

    /// Constructs a [`LocalOnnxEmbedder`] bound to an explicit [`ModelBundleSpec`] and `dim`.
    #[must_use]
    pub fn with_bundle(bundle: &'static ModelBundleSpec, dim: usize, mode: EmbedderMode) -> Self {
        let initial = match mode {
            EmbedderMode::Disabled => OnnxProviderState::Disabled,
            EmbedderMode::LocalOnnx => OnnxProviderState::PendingDownload,
        };
        Self {
            bundle,
            dim,
            state: Arc::new(RwLock::new(initial)),
            generation: AtomicU64::new(0),
            load_lock: AsyncMutex::new(()),
        }
    }

    /// Returns the pinned [`ModelBundleSpec`] backing this embedder.
    #[inline]
    #[must_use]
    pub const fn bundle(&self) -> &'static ModelBundleSpec {
        self.bundle
    }

    /// Transitions to [`ProviderStatus::PendingDownload`] unless currently [`ProviderStatus::Disabled`].
    #[must_use]
    pub fn try_set_pending_download(&self) -> bool {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return false;
            }
            std::mem::replace(&mut *guard, OnnxProviderState::PendingDownload)
        };
        offload_drop_state(prev);
        true
    }

    /// Transitions to [`ProviderStatus::Loading`] unless currently [`ProviderStatus::Disabled`].
    #[must_use]
    pub fn try_set_loading(&self) -> bool {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return false;
            }
            std::mem::replace(&mut *guard, OnnxProviderState::Loading)
        };
        offload_drop_state(prev);
        true
    }

    /// Records a non-fatal load/download failure unless currently [`ProviderStatus::Disabled`].
    pub fn try_set_unavailable(&self, reason: impl Into<String>) -> bool {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return false;
            }
            std::mem::replace(
                &mut *guard,
                OnnxProviderState::Unavailable {
                    reason: reason.into(),
                },
            )
        };
        offload_drop_state(prev);
        true
    }

    /// Disables the embedder and drops any loaded ONNX session off-thread to reclaim memory.
    pub fn unload_disabled(&self) {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.generation.fetch_add(1, Ordering::AcqRel);
            std::mem::replace(&mut *guard, OnnxProviderState::Disabled)
        };
        offload_drop_state(prev);
    }

    /// Loads tokenizer and ONNX session from verified `paths` on a blocking thread and transitions
    /// to [`ProviderStatus::Ready`] (unless concurrently disabled or superseded via hot config).
    pub async fn load_from_paths(&self, paths: CachedModelPaths) -> Result<()> {
        let _load_guard = self.load_lock.lock().await;
        let load_gen = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return Ok(());
            }
            let next_gen = self
                .generation
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            let prev = std::mem::replace(&mut *guard, OnnxProviderState::Loading);
            drop(guard);
            offload_drop_state(prev);
            next_gen
        };
        let expected_dim = self.dim;
        let model_id = self.bundle.model_id;

        let loaded = tokio::task::spawn_blocking(move || {
            let tokenizer = load_configured_tokenizer(&paths.tokenizer_path, MAX_SEQUENCE_LENGTH)?;
            let session = build_cpu_session(&paths.model_path)?;
            let has_token_type_ids = session.inputs.iter().any(|o| o.name == "token_type_ids");
            Ok::<LoadedEmbedder, MemoryError>(LoadedEmbedder {
                session: Mutex::new(session),
                tokenizer,
                has_token_type_ids,
                dim: expected_dim,
                hot_gate: HotYieldGate::new(),
            })
        })
        .await
        .map_err(|err| MemoryError::Embedder(format!("embedder load task panicked: {err}")))??;

        let (committed, to_drop) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.generation.load(Ordering::Acquire) != load_gen
                || matches!(*guard, OnnxProviderState::Disabled)
            {
                (false, OnnxProviderState::Ready(Arc::new(loaded)))
            } else {
                let prev =
                    std::mem::replace(&mut *guard, OnnxProviderState::Ready(Arc::new(loaded)));
                (true, prev)
            }
        };
        offload_drop_state(to_drop);
        if committed {
            info!(
                model = model_id,
                dim = expected_dim,
                "local ONNX embedder ready"
            );
        }
        Ok(())
    }

    fn loaded(&self) -> Option<Arc<LoadedEmbedder>> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*guard {
            OnnxProviderState::Ready(inner) => Some(Arc::clone(inner)),
            _ => None,
        }
    }
}

#[async_trait]
impl Embedder for LocalOnnxEmbedder {
    fn model_id(&self) -> &str {
        self.bundle.model_id
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn status(&self) -> ProviderStatus {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_provider_status()
    }

    fn apply_config(&self, config: &MemoryRuntimeConfig) {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match config.embedder {
                EmbedderMode::Disabled => {
                    self.generation.fetch_add(1, Ordering::AcqRel);
                    Some(std::mem::replace(&mut *guard, OnnxProviderState::Disabled))
                }
                EmbedderMode::LocalOnnx => {
                    if matches!(*guard, OnnxProviderState::Disabled) {
                        self.generation.fetch_add(1, Ordering::AcqRel);
                        Some(std::mem::replace(
                            &mut *guard,
                            OnnxProviderState::PendingDownload,
                        ))
                    } else {
                        None
                    }
                }
            }
        };
        if let Some(prev) = prev {
            offload_drop_state(prev);
        }
    }

    async fn embed_query(&self, text: &str) -> Result<Option<Vec<f32>>> {
        let Some(loaded) = self.loaded() else {
            return Ok(None);
        };
        let mut hot_guard = loaded.enter_hot_query();
        let abandoned = hot_guard.abandoned_flag();
        let bounded = truncate_utf8_bytes(text.trim(), MAX_QUERY_INPUT_BYTES);
        let prefixed = format!("query: {bounded}");
        let loaded_ref = Arc::clone(&loaded);
        let vectors = tokio::task::spawn_blocking(move || {
            embed_batch_sync(&loaded_ref, &[prefixed], Some(abandoned.as_ref()))
        })
        .await
        .map_err(|err| MemoryError::Embedder(format!("embed_query task failed: {err}")))??;
        hot_guard.mark_completed();
        Ok(vectors.into_iter().next())
    }

    async fn embed_passages(&self, texts: &[String]) -> Result<Vec<Option<Vec<f32>>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let Some(loaded) = self.loaded() else {
            return Ok(vec![None; texts.len()]);
        };

        let mut results: Vec<Option<Vec<f32>>> = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(PASSAGE_BATCH_SIZE) {
            // Cooperatively yield between short passage chunks so hot `BeforeInfer` queries
            // preempt background WarmObserver/backfill batches instead of queuing behind them.
            loaded.wait_for_hot_idle().await;
            let prefixed: Vec<String> = chunk
                .iter()
                .map(|t| {
                    format!(
                        "passage: {}",
                        truncate_utf8_bytes(t.trim(), MAX_PASSAGE_INPUT_BYTES)
                    )
                })
                .collect();
            let loaded_chunk = Arc::clone(&loaded);
            let batch_vecs = tokio::task::spawn_blocking(move || {
                embed_batch_sync(&loaded_chunk, &prefixed, None)
            })
            .await
            .map_err(|err| MemoryError::Embedder(format!("embed_passages task failed: {err}")))??;
            results.extend(batch_vecs.into_iter().map(Some));
        }
        Ok(results)
    }
}

/// Local CPU INT8 ONNX multilingual cross-encoder reranker (`mmarco-mMiniLMv2-L12-H384-v1`).
#[derive(Debug)]
pub struct LocalOnnxReranker {
    bundle: &'static ModelBundleSpec,
    state: Arc<RwLock<OnnxProviderState<LoadedReranker>>>,
    generation: AtomicU64,
    load_lock: AsyncMutex<()>,
}

impl LocalOnnxReranker {
    /// Constructs a [`LocalOnnxReranker`] bound to [`MMARCO_MINILM_INT8_BUNDLE`].
    #[must_use]
    pub fn new(mode: RerankerMode) -> Self {
        Self::with_bundle(&MMARCO_MINILM_INT8_BUNDLE, mode)
    }

    /// Constructs a [`LocalOnnxReranker`] bound to an explicit [`ModelBundleSpec`].
    #[must_use]
    pub fn with_bundle(bundle: &'static ModelBundleSpec, mode: RerankerMode) -> Self {
        let initial = match mode {
            RerankerMode::Disabled => OnnxProviderState::Disabled,
            RerankerMode::LocalOnnx => OnnxProviderState::PendingDownload,
        };
        Self {
            bundle,
            state: Arc::new(RwLock::new(initial)),
            generation: AtomicU64::new(0),
            load_lock: AsyncMutex::new(()),
        }
    }

    /// Returns the pinned [`ModelBundleSpec`] backing this reranker.
    #[inline]
    #[must_use]
    pub const fn bundle(&self) -> &'static ModelBundleSpec {
        self.bundle
    }

    /// Transitions to [`ProviderStatus::PendingDownload`] unless currently [`ProviderStatus::Disabled`].
    #[must_use]
    pub fn try_set_pending_download(&self) -> bool {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return false;
            }
            std::mem::replace(&mut *guard, OnnxProviderState::PendingDownload)
        };
        offload_drop_state(prev);
        true
    }

    /// Transitions to [`ProviderStatus::Loading`] unless currently [`ProviderStatus::Disabled`].
    #[must_use]
    pub fn try_set_loading(&self) -> bool {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return false;
            }
            std::mem::replace(&mut *guard, OnnxProviderState::Loading)
        };
        offload_drop_state(prev);
        true
    }

    /// Records a non-fatal load/download failure unless currently [`ProviderStatus::Disabled`].
    pub fn try_set_unavailable(&self, reason: impl Into<String>) -> bool {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return false;
            }
            std::mem::replace(
                &mut *guard,
                OnnxProviderState::Unavailable {
                    reason: reason.into(),
                },
            )
        };
        offload_drop_state(prev);
        true
    }

    /// Disables the reranker and drops any loaded ONNX session off-thread to reclaim memory.
    pub fn unload_disabled(&self) {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.generation.fetch_add(1, Ordering::AcqRel);
            std::mem::replace(&mut *guard, OnnxProviderState::Disabled)
        };
        offload_drop_state(prev);
    }

    /// Loads tokenizer and ONNX session from verified `paths` on a blocking thread and transitions
    /// to [`ProviderStatus::Ready`] (unless concurrently disabled or superseded via hot config).
    pub async fn load_from_paths(&self, paths: CachedModelPaths) -> Result<()> {
        let _load_guard = self.load_lock.lock().await;
        let load_gen = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*guard, OnnxProviderState::Disabled) {
                return Ok(());
            }
            let next_gen = self
                .generation
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            let prev = std::mem::replace(&mut *guard, OnnxProviderState::Loading);
            drop(guard);
            offload_drop_state(prev);
            next_gen
        };
        let model_id = self.bundle.model_id;

        let loaded = tokio::task::spawn_blocking(move || {
            let tokenizer = load_configured_tokenizer(&paths.tokenizer_path, MAX_SEQUENCE_LENGTH)?;
            let session = build_cpu_session(&paths.model_path)?;
            let has_token_type_ids = session.inputs.iter().any(|o| o.name == "token_type_ids");
            Ok::<LoadedReranker, MemoryError>(LoadedReranker {
                session: Mutex::new(session),
                tokenizer,
                has_token_type_ids,
            })
        })
        .await
        .map_err(|err| MemoryError::Embedder(format!("reranker load task panicked: {err}")))??;

        let (committed, to_drop) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.generation.load(Ordering::Acquire) != load_gen
                || matches!(*guard, OnnxProviderState::Disabled)
            {
                (false, OnnxProviderState::Ready(Arc::new(loaded)))
            } else {
                let prev =
                    std::mem::replace(&mut *guard, OnnxProviderState::Ready(Arc::new(loaded)));
                (true, prev)
            }
        };
        offload_drop_state(to_drop);
        if committed {
            info!(model = model_id, "local ONNX reranker ready");
        }
        Ok(())
    }

    fn loaded(&self) -> Option<Arc<LoadedReranker>> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*guard {
            OnnxProviderState::Ready(inner) => Some(Arc::clone(inner)),
            _ => None,
        }
    }
}

#[async_trait]
impl Reranker for LocalOnnxReranker {
    fn model_id(&self) -> &str {
        self.bundle.model_id
    }

    fn status(&self) -> ProviderStatus {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_provider_status()
    }

    fn apply_config(&self, config: &MemoryRuntimeConfig) {
        let prev = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if config.embedder == EmbedderMode::Disabled
                || config.reranker == RerankerMode::Disabled
            {
                self.generation.fetch_add(1, Ordering::AcqRel);
                Some(std::mem::replace(&mut *guard, OnnxProviderState::Disabled))
            } else if matches!(*guard, OnnxProviderState::Disabled) {
                self.generation.fetch_add(1, Ordering::AcqRel);
                Some(std::mem::replace(
                    &mut *guard,
                    OnnxProviderState::PendingDownload,
                ))
            } else {
                None
            }
        };
        if let Some(prev) = prev {
            offload_drop_state(prev);
        }
    }

    async fn score_pairs(&self, query: &str, passages: &[&str]) -> Result<Option<Vec<f32>>> {
        let Some(loaded) = self.loaded() else {
            return Ok(None);
        };
        if passages.is_empty() {
            return Ok(Some(Vec::new()));
        }

        let mut abandon_guard = AbandonOnDropGuard::new();
        let query_owned = truncate_utf8_bytes(query.trim(), MAX_QUERY_INPUT_BYTES).to_owned();
        let mut scores = Vec::with_capacity(passages.len());
        for chunk in passages.chunks(RERANK_BATCH_SIZE) {
            let pairs: Vec<(String, String)> = chunk
                .iter()
                .map(|p| {
                    (
                        query_owned.clone(),
                        truncate_utf8_bytes(p.trim(), MAX_PASSAGE_INPUT_BYTES).to_owned(),
                    )
                })
                .collect();
            let loaded_chunk = Arc::clone(&loaded);
            let abandoned = abandon_guard.abandoned_flag();
            let chunk_scores = tokio::task::spawn_blocking(move || {
                score_pairs_batch_sync(&loaded_chunk, &pairs, Some(abandoned.as_ref()))
            })
            .await
            .map_err(|err| MemoryError::Embedder(format!("score_pairs task failed: {err}")))??;
            scores.extend(chunk_scores);
        }
        abandon_guard.mark_completed();
        Ok(Some(scores))
    }
}

/// Applies attention-masked mean pooling followed by L2 unit normalization over a flattened
/// `[batch, seq_len, dim]` transformer `last_hidden_state` buffer.
#[allow(clippy::cast_precision_loss)]
pub fn mean_pool_and_normalize(
    hidden: &[f32],
    attention_mask: &[i64],
    batch: usize,
    seq_len: usize,
    dim: usize,
) -> Result<Vec<Vec<f32>>> {
    if batch == 0 || seq_len == 0 || dim == 0 {
        return Err(MemoryError::Embedder(
            "mean_pool_and_normalize requires non-zero batch, seq_len, and dim".to_owned(),
        ));
    }
    let expected_hidden = batch
        .checked_mul(seq_len)
        .and_then(|v| v.checked_mul(dim))
        .ok_or_else(|| MemoryError::Embedder("hidden tensor shape overflow".to_owned()))?;
    let expected_mask = batch
        .checked_mul(seq_len)
        .ok_or_else(|| MemoryError::Embedder("attention mask shape overflow".to_owned()))?;
    if hidden.len() != expected_hidden || attention_mask.len() != expected_mask {
        return Err(MemoryError::Embedder(format!(
            "tensor length mismatch: hidden={} (expected {expected_hidden}), mask={} (expected {expected_mask})",
            hidden.len(),
            attention_mask.len()
        )));
    }

    let mut out = Vec::with_capacity(batch);
    for b in 0..batch {
        let mut pooled = vec![0.0_f32; dim];
        let mut mask_sum: f32 = 0.0;
        let mask_row = b * seq_len;
        for t in 0..seq_len {
            if attention_mask[mask_row + t] <= 0 {
                continue;
            }
            mask_sum += 1.0;
            let base = (mask_row + t) * dim;
            for d in 0..dim {
                pooled[d] += hidden[base + d];
            }
        }
        let denom = mask_sum.max(1.0);
        for v in &mut pooled {
            *v /= denom;
        }
        if !l2_normalize(&mut pooled) {
            return Err(MemoryError::Embedder(
                "pooled embedding vector collapsed to zero norm".to_owned(),
            ));
        }
        out.push(pooled);
    }
    Ok(out)
}

/// Converts a raw cross-encoder logit into a calibrated `[0.0, 1.0]` relevance probability using a
/// numerically stable logistic sigmoid.
#[inline]
#[must_use]
pub fn sigmoid_score(logit: f32) -> f32 {
    if !logit.is_finite() {
        return 0.0;
    }
    let prob = if logit >= 0.0 {
        1.0 / (1.0 + (-logit).exp())
    } else {
        let exp = logit.exp();
        exp / (1.0 + exp)
    };
    prob.clamp(0.0, 1.0)
}

/// Extracts one scalar relevance logit per pair from a cross-encoder output tensor of shape
/// `[batch]`, `[batch, 1]`, or `[batch, 2]` (positive class index `1`).
pub fn extract_reranker_logits(shape: &[i64], data: &[f32], batch: usize) -> Result<Vec<f32>> {
    if batch == 0 {
        return Ok(Vec::new());
    }
    match shape {
        [b] if usize::try_from(*b).ok() == Some(batch) && data.len() == batch => Ok(data.to_vec()),
        [b, cols] if usize::try_from(*b).ok() == Some(batch) => {
            let num_cols = usize::try_from(*cols).unwrap_or(0);
            if num_cols == 0 || data.len() != batch.saturating_mul(num_cols) {
                return Err(MemoryError::Embedder(format!(
                    "unexpected reranker output shape {shape:?} for batch {batch}"
                )));
            }
            let col_idx = usize::from(num_cols != 1);
            Ok((0..batch).map(|i| data[i * num_cols + col_idx]).collect())
        }
        _ => Err(MemoryError::Embedder(format!(
            "unsupported reranker output shape {shape:?} (expected [{batch}] or [{batch}, 1|2])"
        ))),
    }
}

fn ensure_ort_initialized() {
    SHARED_ORT_INIT.get_or_init(|| {
        let _ = ort::init()
            .with_name("om-ext-memory")
            .with_telemetry(false)
            .commit();
    });
}

fn build_cpu_session(model_path: &Path) -> Result<Session> {
    ensure_ort_initialized();
    let intra_threads = default_intra_threads();
    // Use `Level1` on already-quantized INT8 graphs (avoiding `Level3` layout rewrites that bloat
    // session RSS) and disable ORT's sticky CPU arena, memory pattern planner (unsuitable for
    // variable sequence lengths), and busy-spin worker loops so peak scratch tensors return to the
    // OS instead of bloating resident RSS and contending with co-located services.
    let builder = Session::builder()
        .map_err(|err| MemoryError::Embedder(format!("create ORT session builder: {err}")))?
        .with_optimization_level(GraphOptimizationLevel::Level1)
        .map_err(|err| MemoryError::Embedder(format!("set ORT optimization level: {err}")))?
        .with_memory_pattern(false)
        .map_err(|err| MemoryError::Embedder(format!("disable ORT memory pattern: {err}")))?
        .with_intra_threads(intra_threads)
        .map_err(|err| MemoryError::Embedder(format!("set ORT intra threads: {err}")))?
        .with_inter_threads(1)
        .map_err(|err| MemoryError::Embedder(format!("set ORT inter threads: {err}")))?
        .with_intra_op_spinning(false)
        .map_err(|err| MemoryError::Embedder(format!("disable ORT intra-op spinning: {err}")))?
        .with_inter_op_spinning(false)
        .map_err(|err| MemoryError::Embedder(format!("disable ORT inter-op spinning: {err}")))?
        .with_execution_providers([CPUExecutionProvider::default()
            .with_arena_allocator(false)
            .build()])
        .map_err(|err| MemoryError::Embedder(format!("configure ORT CPU provider: {err}")))?;
    builder.commit_from_file(model_path).map_err(|err| {
        MemoryError::Embedder(format!("load ONNX model '{}': {err}", model_path.display()))
    })
}

fn load_configured_tokenizer(path: &Path, max_length: usize) -> Result<Tokenizer> {
    let mut tokenizer = Tokenizer::from_file(path).map_err(|err| {
        MemoryError::Embedder(format!("load tokenizer '{}': {err}", path.display()))
    })?;
    tokenizer
        .with_truncation(Some(TruncationParams {
            max_length,
            ..TruncationParams::default()
        }))
        .map_err(|err| MemoryError::Embedder(format!("configure tokenizer truncation: {err}")))?;

    let (pad_id, pad_token) = if let Some(id) = tokenizer.token_to_id("<pad>") {
        (id, "<pad>".to_owned())
    } else if let Some(id) = tokenizer.token_to_id("[PAD]") {
        (id, "[PAD]".to_owned())
    } else {
        (1, "<pad>".to_owned())
    };
    tokenizer.with_padding(Some(PaddingParams {
        strategy: PaddingStrategy::BatchLongest,
        direction: PaddingDirection::Right,
        pad_to_multiple_of: None,
        pad_id,
        pad_type_id: 0,
        pad_token,
    }));
    Ok(tokenizer)
}

fn default_intra_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, NonZeroUsize::get);
    (cores / 2).clamp(1, 2)
}

struct EncodedBatchTensors {
    batch: usize,
    seq_len: usize,
    input_ids: Vec<i64>,
    attention_mask: Vec<i64>,
    token_type_ids: Option<Vec<i64>>,
}

fn encode_tensors_from_encodings(
    encodings: &[tokenizers::Encoding],
    include_token_type_ids: bool,
) -> Result<EncodedBatchTensors> {
    let batch = encodings.len();
    let seq_len = encodings.first().map_or(0, |e| e.get_ids().len());
    if batch == 0 || seq_len == 0 {
        return Err(MemoryError::Embedder(
            "tokenizer produced empty token sequence".to_owned(),
        ));
    }

    let total = batch * seq_len;
    let mut input_ids = Vec::with_capacity(total);
    let mut attention_mask = Vec::with_capacity(total);
    let mut token_type_ids = include_token_type_ids.then(|| Vec::with_capacity(total));

    for enc in encodings {
        if enc.get_ids().len() != seq_len {
            return Err(MemoryError::Embedder(
                "padded tokenizer batch produced mismatched sequence lengths".to_owned(),
            ));
        }
        input_ids.extend(enc.get_ids().iter().map(|&id| i64::from(id)));
        attention_mask.extend(enc.get_attention_mask().iter().map(|&m| i64::from(m)));
        if let Some(ref mut tt) = token_type_ids {
            tt.extend(enc.get_type_ids().iter().map(|&t| i64::from(t)));
        }
    }

    Ok(EncodedBatchTensors {
        batch,
        seq_len,
        input_ids,
        attention_mask,
        token_type_ids,
    })
}

fn embed_batch_sync(
    loaded: &LoadedEmbedder,
    texts: &[String],
    abandoned: Option<&AtomicBool>,
) -> Result<Vec<Vec<f32>>> {
    if abandoned.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Ok(Vec::new());
    }
    let inputs: Vec<EncodeInput<'_>> = texts
        .iter()
        .map(|t| EncodeInput::from(t.as_str()))
        .collect();
    let encodings = loaded
        .tokenizer
        .encode_batch(inputs, true)
        .map_err(|err| MemoryError::Embedder(format!("tokenize embed batch: {err}")))?;

    let EncodedBatchTensors {
        batch,
        seq_len,
        input_ids,
        attention_mask,
        token_type_ids,
    } = encode_tensors_from_encodings(&encodings, loaded.has_token_type_ids)?;

    let ids_tensor = Tensor::from_array(([batch, seq_len], input_ids))
        .map_err(|err| MemoryError::Embedder(format!("create input_ids tensor: {err}")))?;
    let mask_tensor = Tensor::from_array(([batch, seq_len], attention_mask.clone()))
        .map_err(|err| MemoryError::Embedder(format!("create attention_mask tensor: {err}")))?;

    let mut ort_inputs = ort::inputs![
        "input_ids" => ids_tensor,
        "attention_mask" => mask_tensor,
    ];
    if let Some(tt_vec) = token_type_ids {
        let tt_tensor = Tensor::from_array(([batch, seq_len], tt_vec))
            .map_err(|err| MemoryError::Embedder(format!("create token_type_ids tensor: {err}")))?;
        ort_inputs.push(("token_type_ids".into(), tt_tensor.into()));
    }

    let mut session = loaded
        .session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if abandoned.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Ok(Vec::new());
    }
    let outputs = session
        .run(ort_inputs)
        .map_err(|err| MemoryError::Embedder(format!("run ONNX embedder session: {err}")))?;

    let primary = outputs
        .get("last_hidden_state")
        .or_else(|| (outputs.len() > 0).then(|| &outputs[0]))
        .ok_or_else(|| {
            MemoryError::Embedder("ONNX embedder produced no output tensor".to_owned())
        })?;
    let (shape, data) = primary
        .try_extract_tensor::<f32>()
        .map_err(|err| MemoryError::Embedder(format!("extract embedder output tensor: {err}")))?;

    let shape_slice: &[i64] = shape;
    if shape_slice.len() != 3 {
        return Err(MemoryError::Embedder(format!(
            "unexpected embedder output rank {} (expected 3D [batch, seq, dim])",
            shape_slice.len()
        )));
    }
    let out_dim = usize::try_from(shape_slice[2]).unwrap_or(0);
    if out_dim != loaded.dim {
        return Err(MemoryError::Embedder(format!(
            "embedder output dim {out_dim} does not match expected {}",
            loaded.dim
        )));
    }

    mean_pool_and_normalize(data, &attention_mask, batch, seq_len, out_dim)
}

fn score_pairs_batch_sync(
    loaded: &LoadedReranker,
    pairs: &[(String, String)],
    abandoned: Option<&AtomicBool>,
) -> Result<Vec<f32>> {
    if abandoned.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Ok(Vec::new());
    }
    let inputs: Vec<EncodeInput<'_>> = pairs
        .iter()
        .map(|(q, p)| EncodeInput::from((q.as_str(), p.as_str())))
        .collect();
    let encodings = loaded
        .tokenizer
        .encode_batch(inputs, true)
        .map_err(|err| MemoryError::Embedder(format!("tokenize reranker batch: {err}")))?;

    let EncodedBatchTensors {
        batch,
        seq_len,
        input_ids,
        attention_mask,
        token_type_ids,
    } = encode_tensors_from_encodings(&encodings, loaded.has_token_type_ids)?;

    let ids_tensor = Tensor::from_array(([batch, seq_len], input_ids))
        .map_err(|err| MemoryError::Embedder(format!("create reranker input_ids tensor: {err}")))?;
    let mask_tensor = Tensor::from_array(([batch, seq_len], attention_mask)).map_err(|err| {
        MemoryError::Embedder(format!("create reranker attention_mask tensor: {err}"))
    })?;

    let mut ort_inputs = ort::inputs![
        "input_ids" => ids_tensor,
        "attention_mask" => mask_tensor,
    ];
    if let Some(tt_vec) = token_type_ids {
        let tt_tensor = Tensor::from_array(([batch, seq_len], tt_vec)).map_err(|err| {
            MemoryError::Embedder(format!("create reranker token_type_ids tensor: {err}"))
        })?;
        ort_inputs.push(("token_type_ids".into(), tt_tensor.into()));
    }

    let mut session = loaded
        .session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if abandoned.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Ok(Vec::new());
    }
    let outputs = session
        .run(ort_inputs)
        .map_err(|err| MemoryError::Embedder(format!("run ONNX reranker session: {err}")))?;

    let primary = outputs
        .get("logits")
        .or_else(|| (outputs.len() > 0).then(|| &outputs[0]))
        .ok_or_else(|| {
            MemoryError::Embedder("ONNX reranker produced no output tensor".to_owned())
        })?;
    let (shape, data) = primary
        .try_extract_tensor::<f32>()
        .map_err(|err| MemoryError::Embedder(format!("extract reranker output tensor: {err}")))?;

    let logits = extract_reranker_logits(shape, data, batch)?;
    Ok(logits.into_iter().map(sigmoid_score).collect())
}
