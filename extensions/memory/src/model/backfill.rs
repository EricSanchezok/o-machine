// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-blocking background lifecycle coordinator ([`ModelRuntimeCoordinator`]) for local CPU ONNX
//! weight downloads, session loading, hot-config reconciliation, model-upgrade re-embedding, and
//! bounded-batch async vector backfill.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use sdk::CancelToken;
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::backend::{EmbeddingBackfillItem, MemoryBackend};
use crate::config::MemoryRuntimeConfig;
use crate::contract::{EmbedderMode, MemoryError, ProviderStatus, RerankerMode, Result};
use crate::embed::{Embedder, Reranker};
use crate::model::hub::{ensure_model_bundle, normalize_hf_endpoint, resolve_hf_endpoint};
use crate::model::onnx::{LocalOnnxEmbedder, LocalOnnxReranker};
use crate::util::current_unix_ms;

/// Default number of unembedded memories processed per async backfill transaction.
pub const DEFAULT_BACKFILL_BATCH_SIZE: usize = 8;
/// Cooperative yield between backfill batches so live recall and SQLite writes stay low-latency.
pub const DEFAULT_BACKFILL_YIELD: Duration = Duration::from_millis(50);

const INITIAL_CONFIG_GRACE_WINDOW: Duration = Duration::from_secs(5);
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(15);
const SECOND_RETRY_BACKOFF: Duration = Duration::from_secs(60);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(300);

/// Summary returned by [`run_embedding_backfill`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackfillRunSummary {
    /// Number of previously stored incompatible embeddings cleared by a model/dim upgrade.
    pub invalidated_rows: u64,
    /// Number of active memories whose dense vectors were computed and persisted.
    pub embeddings_stored: usize,
    /// Number of new same-bank `EdgeKind::Semantic` edges woven during backfill.
    pub semantic_edges_created: usize,
    /// Number of bounded batches executed.
    pub batches_processed: usize,
}

/// Reconciles `backend`'s persisted `(embedding_model, embedding_dim)` metadata against `embedder`
/// and backfills every active unembedded memory in bounded batches, weaving Top-3 same-bank
/// `EdgeKind::Semantic` edges and hydrating `VectorCache` incrementally.
pub async fn run_embedding_backfill(
    backend: &dyn MemoryBackend,
    embedder: &dyn Embedder,
    batch_size: usize,
    batch_yield: Duration,
    cancel: &CancelToken,
) -> Result<BackfillRunSummary> {
    if embedder.status() != ProviderStatus::Ready || embedder.dim() == 0 {
        return Ok(BackfillRunSummary::default());
    }

    let invalidated_rows = backend
        .reconcile_embedding_space(embedder.model_id(), embedder.dim())
        .await?;
    if invalidated_rows > 0 {
        info!(
            model = embedder.model_id(),
            dim = embedder.dim(),
            invalidated_rows,
            "embedding vector space changed; re-embedding active memories in background"
        );
    }

    let mut summary = BackfillRunSummary {
        invalidated_rows,
        ..BackfillRunSummary::default()
    };
    let effective_batch = batch_size.max(1);
    let calibration = embedder.calibration();

    let mut last_zero_progress_ids: Option<Vec<String>> = None;
    loop {
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        if embedder.status() != ProviderStatus::Ready {
            break;
        }

        let pending = backend.list_unembedded_memories(effective_batch).await?;
        if pending.is_empty() {
            break;
        }
        let batch_ids: Vec<String> = pending.iter().map(|m| m.id.clone()).collect();
        if last_zero_progress_ids.as_ref() == Some(&batch_ids) {
            warn!(
                batch_size = batch_ids.len(),
                "embedding backfill made zero progress on identical batch; stopping pass"
            );
            break;
        }

        let texts: Vec<String> = pending.iter().map(|m| m.content.clone()).collect();
        let vectors = embedder.embed_passages(&texts).await?;
        let now_ms = current_unix_ms();

        let mut items = Vec::with_capacity(pending.len());
        for (mem, maybe_vec) in pending.into_iter().zip(vectors) {
            if let Some(embedding) = maybe_vec {
                items.push(EmbeddingBackfillItem {
                    memory_id: mem.id,
                    bank: mem.bank,
                    embedding,
                    now_ms,
                });
            }
        }
        if items.is_empty() {
            break;
        }

        let report = backend.store_memory_embeddings(items, calibration).await?;
        summary.embeddings_stored = summary
            .embeddings_stored
            .saturating_add(report.embeddings_stored);
        summary.semantic_edges_created = summary
            .semantic_edges_created
            .saturating_add(report.semantic_edges_created);
        summary.batches_processed = summary.batches_processed.saturating_add(1);

        if report.embeddings_stored == 0 {
            last_zero_progress_ids = Some(batch_ids);
        } else {
            last_zero_progress_ids = None;
        }

        if !batch_yield.is_zero() {
            tokio::select! {
                () = cancel.cancelled() => return Err(MemoryError::Cancelled),
                () = tokio::time::sleep(batch_yield) => {}
            }
        }
    }

    if summary.embeddings_stored > 0 {
        info!(
            model = embedder.model_id(),
            embeddings_stored = summary.embeddings_stored,
            semantic_edges_created = summary.semantic_edges_created,
            batches = summary.batches_processed,
            "completed local embedding backfill pass"
        );
    }
    Ok(summary)
}

/// Non-blocking background coordinator owning ONNX weight downloads, session initialization,
/// live hot-config reconciliation, exponential failure backoff, and async embedding backfill.
pub struct ModelRuntimeCoordinator {
    config_tx: watch::Sender<MemoryRuntimeConfig>,
    backfill_notify: Arc<Notify>,
    resolved_hf_endpoint: Arc<RwLock<Option<String>>>,
    cancel: CancelToken,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for ModelRuntimeCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelRuntimeCoordinator")
            .field("resolved_hf_endpoint", &self.resolved_hf_endpoint())
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl ModelRuntimeCoordinator {
    /// Spawns the non-blocking background coordinator task managing `embedder` and `reranker`.
    ///
    /// When `await_initial_config` is `true` (supervised `oms` mode), the worker waits up to 5 s
    /// or until the first host `on_config_changed` snapshot arrives before firing external
    /// Hugging Face probes/downloads so hosts configured with `embedder = "disabled"` or a private
    /// mirror never issue unintended outbound startup requests.
    #[must_use]
    pub fn spawn(
        models_dir: PathBuf,
        backend: Arc<dyn MemoryBackend>,
        embedder: Arc<LocalOnnxEmbedder>,
        reranker: Arc<LocalOnnxReranker>,
        initial_config: MemoryRuntimeConfig,
        await_initial_config: bool,
    ) -> Self {
        let (config_tx, config_rx) = watch::channel(initial_config);
        let backfill_notify = Arc::new(Notify::new());
        let resolved_hf_endpoint = Arc::new(RwLock::new(None));
        let cancel = CancelToken::new();

        let worker = CoordinatorWorker {
            models_dir,
            backend,
            embedder,
            reranker,
            config_rx,
            backfill_notify: Arc::clone(&backfill_notify),
            resolved_hf_endpoint: Arc::clone(&resolved_hf_endpoint),
            cancel: cancel.clone(),
            await_initial_config,
            cached_explicit_endpoint: None,
            cached_resolved_endpoint: None,
            embedder_retry: RetryBackoff::new(),
            reranker_retry: RetryBackoff::new(),
            backfill_retry: RetryBackoff::new(),
        };
        let handle = tokio::spawn(worker.run());

        Self {
            config_tx,
            backfill_notify,
            resolved_hf_endpoint,
            cancel,
            task: Mutex::new(Some(handle)),
        }
    }

    /// Returns the most recently probed or explicitly applied Hugging Face endpoint URL.
    #[must_use]
    pub fn resolved_hf_endpoint(&self) -> Option<String> {
        self.resolved_hf_endpoint
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Pushes an updated [`MemoryRuntimeConfig`] snapshot to the background worker immediately.
    pub fn notify_config_changed(&self, config: MemoryRuntimeConfig) {
        let _ = self.config_tx.send(config);
    }

    /// Wakes the background worker to backfill newly inserted memories missing dense vectors.
    pub fn notify_backfill(&self) {
        self.backfill_notify.notify_one();
    }

    /// Cooperatively cancels the background worker and awaits its clean termination.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        self.backfill_notify.notify_waiters();
        let handle = self.task.lock().await.take();
        if let Some(join) = handle {
            let _ = join.await;
        }
    }
}

struct RetryBackoff {
    delay: Duration,
    next_retry_at: Option<Instant>,
}

impl RetryBackoff {
    const fn new() -> Self {
        Self {
            delay: INITIAL_RETRY_BACKOFF,
            next_retry_at: None,
        }
    }

    fn is_ready(&self, now: Instant) -> bool {
        self.next_retry_at.is_none_or(|ts| now >= ts)
    }

    fn reset(&mut self) {
        self.delay = INITIAL_RETRY_BACKOFF;
        self.next_retry_at = None;
    }

    fn schedule(&mut self) {
        let delay = self.delay;
        self.next_retry_at = Some(Instant::now() + delay);
        self.delay = if delay < SECOND_RETRY_BACKOFF {
            SECOND_RETRY_BACKOFF
        } else {
            MAX_RETRY_BACKOFF
        };
    }

    fn clear_if_elapsed(&mut self, now: Instant) {
        if self.next_retry_at.is_some_and(|ts| now >= ts) {
            self.next_retry_at = None;
        }
    }
}

struct CoordinatorWorker {
    models_dir: PathBuf,
    backend: Arc<dyn MemoryBackend>,
    embedder: Arc<LocalOnnxEmbedder>,
    reranker: Arc<LocalOnnxReranker>,
    config_rx: watch::Receiver<MemoryRuntimeConfig>,
    backfill_notify: Arc<Notify>,
    resolved_hf_endpoint: Arc<RwLock<Option<String>>>,
    cancel: CancelToken,
    await_initial_config: bool,
    cached_explicit_endpoint: Option<String>,
    cached_resolved_endpoint: Option<String>,
    embedder_retry: RetryBackoff,
    reranker_retry: RetryBackoff,
    backfill_retry: RetryBackoff,
}

struct StepCancelGuard {
    token: CancelToken,
    watcher: tokio::task::JoinHandle<()>,
}

impl StepCancelGuard {
    fn start(
        parent_cancel: &CancelToken,
        config_rx: &watch::Receiver<MemoryRuntimeConfig>,
    ) -> Self {
        let token = CancelToken::new();
        if parent_cancel.is_cancelled() || config_rx.has_changed().unwrap_or(false) {
            token.cancel();
        }
        let child = token.clone();
        let parent = parent_cancel.clone();
        let mut rx = config_rx.clone();
        let watcher = tokio::spawn(async move {
            tokio::select! {
                () = parent.cancelled() => child.cancel(),
                _ = rx.changed() => child.cancel(),
                () = child.cancelled() => {}
            }
        });
        Self { token, watcher }
    }
}

impl Drop for StepCancelGuard {
    fn drop(&mut self) {
        self.token.cancel();
        self.watcher.abort();
    }
}

impl CoordinatorWorker {
    async fn run(mut self) {
        if self.await_initial_config {
            tokio::select! {
                () = self.cancel.cancelled() => {
                    debug!("ModelRuntimeCoordinator worker stopped during initial config grace window");
                    return;
                }
                res = self.config_rx.changed() => {
                    if res.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(INITIAL_CONFIG_GRACE_WINDOW) => {}
            }
        }

        let mut last_embedder_mode: Option<EmbedderMode> = None;
        let mut last_reranker_mode: Option<RerankerMode> = None;

        loop {
            if self.cancel.is_cancelled() {
                break;
            }
            let cfg = self.config_rx.borrow_and_update().clone();
            self.reconcile_config_transitions(
                &cfg,
                &mut last_embedder_mode,
                &mut last_reranker_mode,
            );

            if cfg.embedder == EmbedderMode::LocalOnnx
                && !self.reconcile_active_providers(&cfg).await
            {
                break;
            }

            if self.config_rx.has_changed().unwrap_or(false) {
                continue;
            }
            if !self.wait_for_next_event().await {
                break;
            }
        }
        debug!("ModelRuntimeCoordinator worker stopped cleanly");
    }

    fn reconcile_config_transitions(
        &mut self,
        cfg: &MemoryRuntimeConfig,
        last_embedder_mode: &mut Option<EmbedderMode>,
        last_reranker_mode: &mut Option<RerankerMode>,
    ) {
        let endpoint_changed = self.cached_explicit_endpoint != cfg.hf_endpoint;
        let embedder_changed = *last_embedder_mode != Some(cfg.embedder);
        let reranker_changed = *last_reranker_mode != Some(cfg.reranker);

        if endpoint_changed || embedder_changed {
            self.embedder_retry.reset();
            self.backfill_retry.reset();
        }
        if endpoint_changed || embedder_changed || reranker_changed {
            self.reranker_retry.reset();
        }
        if endpoint_changed {
            self.cached_explicit_endpoint.clone_from(&cfg.hf_endpoint);
            self.cached_resolved_endpoint = None;
            self.set_resolved_endpoint(cfg.hf_endpoint.as_deref());
        }
        *last_embedder_mode = Some(cfg.embedder);
        *last_reranker_mode = Some(cfg.reranker);

        if cfg.embedder == EmbedderMode::Disabled {
            self.embedder.unload_disabled();
            self.reranker.unload_disabled();
            self.embedder_retry.reset();
            self.reranker_retry.reset();
            self.backfill_retry.reset();
            self.cached_resolved_endpoint = None;
            self.set_resolved_endpoint(None);
        } else if cfg.reranker == RerankerMode::Disabled {
            self.reranker.unload_disabled();
            self.reranker_retry.reset();
        }
    }

    async fn reconcile_active_providers(&mut self, cfg: &MemoryRuntimeConfig) -> bool {
        let step = StepCancelGuard::start(&self.cancel, &self.config_rx);

        if self.embedder.status() != ProviderStatus::Ready
            && self.embedder_retry.is_ready(Instant::now())
            && matches!(
                self.ensure_embedder_loaded(cfg, &step.token).await,
                Err(MemoryError::Cancelled)
            )
        {
            return !self.cancel.is_cancelled();
        }

        if self.embedder.status() == ProviderStatus::Ready
            && self.backfill_retry.is_ready(Instant::now())
        {
            match run_embedding_backfill(
                self.backend.as_ref(),
                self.embedder.as_ref(),
                DEFAULT_BACKFILL_BATCH_SIZE,
                DEFAULT_BACKFILL_YIELD,
                &step.token,
            )
            .await
            {
                Ok(_) => self.backfill_retry.reset(),
                Err(MemoryError::Cancelled) => return !self.cancel.is_cancelled(),
                Err(err) => {
                    warn!(error = %err, "background embedding backfill failed; will retry");
                    self.backfill_retry.schedule();
                }
            }
        }

        if cfg.reranker == RerankerMode::LocalOnnx
            && self.reranker.status() != ProviderStatus::Ready
            && self.reranker_retry.is_ready(Instant::now())
            && matches!(
                self.ensure_reranker_loaded(cfg, &step.token).await,
                Err(MemoryError::Cancelled)
            )
        {
            return !self.cancel.is_cancelled();
        }

        true
    }

    async fn ensure_embedder_loaded(
        &mut self,
        cfg: &MemoryRuntimeConfig,
        step_cancel: &CancelToken,
    ) -> Result<()> {
        let endpoint = self.resolve_or_reuse_endpoint(cfg, step_cancel).await?;
        if !self.embedder.try_set_pending_download() {
            return Ok(());
        }
        match ensure_model_bundle(
            &self.models_dir,
            self.embedder.bundle(),
            &endpoint,
            step_cancel,
        )
        .await
        {
            Ok(paths) => match self.embedder.load_from_paths(paths).await {
                Ok(()) => {
                    self.embedder_retry.reset();
                    Ok(())
                }
                Err(err) => {
                    warn!(error = %err, "failed to initialize local ONNX embedder session");
                    let _ = self.embedder.try_set_unavailable(err.to_string());
                    self.embedder_retry.schedule();
                    Ok(())
                }
            },
            Err(MemoryError::Cancelled) => Err(MemoryError::Cancelled),
            Err(err) => {
                warn!(error = %err, endpoint = %endpoint, "failed to download local ONNX embedder");
                self.invalidate_auto_probe_endpoint(cfg);
                let _ = self.embedder.try_set_unavailable(err.to_string());
                self.embedder_retry.schedule();
                Ok(())
            }
        }
    }

    async fn ensure_reranker_loaded(
        &mut self,
        cfg: &MemoryRuntimeConfig,
        step_cancel: &CancelToken,
    ) -> Result<()> {
        let endpoint = self.resolve_or_reuse_endpoint(cfg, step_cancel).await?;
        if !self.reranker.try_set_pending_download() {
            return Ok(());
        }
        match ensure_model_bundle(
            &self.models_dir,
            self.reranker.bundle(),
            &endpoint,
            step_cancel,
        )
        .await
        {
            Ok(paths) => match self.reranker.load_from_paths(paths).await {
                Ok(()) => {
                    self.reranker_retry.reset();
                    Ok(())
                }
                Err(err) => {
                    warn!(error = %err, "failed to initialize local ONNX reranker session");
                    let _ = self.reranker.try_set_unavailable(err.to_string());
                    self.reranker_retry.schedule();
                    Ok(())
                }
            },
            Err(MemoryError::Cancelled) => Err(MemoryError::Cancelled),
            Err(err) => {
                warn!(error = %err, endpoint = %endpoint, "failed to download local ONNX reranker");
                self.invalidate_auto_probe_endpoint(cfg);
                let _ = self.reranker.try_set_unavailable(err.to_string());
                self.reranker_retry.schedule();
                Ok(())
            }
        }
    }

    fn invalidate_auto_probe_endpoint(&mut self, cfg: &MemoryRuntimeConfig) {
        if cfg.hf_endpoint.is_none() {
            self.cached_resolved_endpoint = None;
            self.set_resolved_endpoint(None);
        }
    }

    async fn resolve_or_reuse_endpoint(
        &mut self,
        cfg: &MemoryRuntimeConfig,
        step_cancel: &CancelToken,
    ) -> Result<String> {
        if step_cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        if let Some(ref endpoint) = self.cached_resolved_endpoint {
            return Ok(endpoint.clone());
        }
        let resolved = tokio::select! {
            biased;
            () = step_cancel.cancelled() => return Err(MemoryError::Cancelled),
            url = resolve_hf_endpoint(cfg.hf_endpoint.as_deref()) => url,
        };
        info!(hf_endpoint = %resolved, "resolved Hugging Face model endpoint");
        self.cached_resolved_endpoint = Some(resolved.clone());
        self.set_resolved_endpoint(Some(&resolved));
        Ok(resolved)
    }

    fn set_resolved_endpoint(&self, value: Option<&str>) {
        let normalized = value.and_then(normalize_hf_endpoint);
        let mut guard = self
            .resolved_hf_endpoint
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = normalized;
    }

    fn earliest_retry_deadline(&self) -> Option<Instant> {
        [
            self.embedder_retry.next_retry_at,
            self.reranker_retry.next_retry_at,
            self.backfill_retry.next_retry_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    async fn wait_for_next_event(&mut self) -> bool {
        if let Some(deadline) = self.earliest_retry_deadline() {
            tokio::select! {
                () = self.cancel.cancelled() => false,
                res = self.config_rx.changed() => res.is_ok(),
                () = self.backfill_notify.notified() => true,
                () = tokio::time::sleep_until(deadline) => {
                    let now = Instant::now();
                    self.embedder_retry.clear_if_elapsed(now);
                    self.reranker_retry.clear_if_elapsed(now);
                    self.backfill_retry.clear_if_elapsed(now);
                    true
                }
            }
        } else {
            tokio::select! {
                () = self.cancel.cancelled() => false,
                res = self.config_rx.changed() => res.is_ok(),
                () = self.backfill_notify.notified() => true,
            }
        }
    }
}
