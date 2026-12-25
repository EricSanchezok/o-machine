// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cold Path sleep-time consolidation (`Dreamer`): idle-triggered, 24-hour periodic, and manual
//! (`memory.dream`) 4-stage pipeline performing reasoning-first bi-temporal conflict supersession,
//! reversible same-kind entity alias consolidation, observation clustering, diff-gated `StaticSlot`
//! compilation (`<= 16 KiB`), and `memory.dream.completed` broadcast.

pub mod conflict;
pub mod consolidate;
pub mod mental_model;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant as StdInstant};

use proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION;
use sdk::{CancelToken, OMachineClient};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::backend::MemoryBackend;
use crate::config::MemoryRuntimeConfig;
use crate::contract::{
    MemoryDreamReport, MemoryDreamRequest, MemoryError, MemoryMode, Result, SIGNAL_DREAM_COMPLETED,
};
use crate::embed::Embedder;
use crate::model::ModelRuntimeCoordinator;
use crate::observer::{TextGenerator, WarmObserver};
use crate::util::current_unix_ms;

pub use conflict::{
    ConflictRelation, ConflictStageStats, ConflictVerdict, build_conflict_request,
    parse_conflict_response, run_conflict_resolution,
};
pub use consolidate::{
    ConsolidateStageStats, EntityMergeVerdict, MAX_OBSERVATION_PROMPT_BYTES, ObservationSynthesis,
    build_entity_merge_request, build_observation_request, parse_entity_merge_response,
    parse_observation_response, run_entity_and_observation_consolidation,
};
pub use mental_model::{
    GatewaySlotPublisher, MentalModelCompileOptions, MentalModelStageStats, SlotPublisher,
    build_mental_model_request, clamp_markdown_bytes, run_mental_model_compilation,
};

pub(crate) async fn race_cancel<T>(
    cancel: &CancelToken,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    if cancel.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(MemoryError::Cancelled),
        res = fut => res,
    }
}

const DEFAULT_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(60);
const DAILY_DREAM_INTERVAL_MS: i64 = 24 * 3_600 * 1_000;
const META_KEY_LAST_DREAM_MS: &str = "dream_last_run_ms";
const DREAM_FAILURE_BACKOFF_SECS: [u64; 4] = [60, 300, 900, 3_600];

/// Construction parameters for [`Dreamer`].
pub struct DreamerInit {
    /// Optional authenticated kernel Syscall client used to broadcast `memory.dream.completed`.
    pub omachine: Option<OMachineClient>,
    /// Persistent bi-temporal storage backend (`SqliteBackend`).
    pub backend: Arc<dyn MemoryBackend>,
    /// Embedding provider for newly synthesized `Observation` records.
    pub embedder: Arc<dyn Embedder>,
    /// Structured text generator (`GatewayTextGenerator` in production, deterministic doubles in tests).
    pub generator: Arc<dyn TextGenerator>,
    /// Kernel `StaticSlot` publisher (`GatewaySlotPublisher` in production).
    pub slots: Arc<dyn SlotPublisher>,
    /// Optional Warm Path observer drained prior to consolidation under `auto` / `sleep_only`.
    pub observer: Option<Arc<WarmObserver>>,
    /// Optional ONNX backfill coordinator notified when synthesized observations lack embeddings.
    pub coordinator: Option<Arc<ModelRuntimeCoordinator>>,
    /// Optional shared live host per-extension `StaticSlot` byte quota updated on registration
    /// (`8_192` on legacy `oms <= v0.1.6` hosts, `16_384` when `SlotQuota16k` is negotiated;
    /// defaults to `16_384` when `None`).
    pub host_slot_quota: Option<Arc<AtomicUsize>>,
    /// Initial validated runtime configuration (`mode`, `dream_idle_mins`, `cluster_min_items`, `model`).
    pub initial_config: MemoryRuntimeConfig,
}

/// Non-blocking Cold Path sleep-time consolidation actor.
pub struct Dreamer {
    tx: mpsc::UnboundedSender<DreamCommand>,
    last_activity_ms: Arc<AtomicI64>,
    has_pending_bot_tape: Arc<AtomicBool>,
    host_slot_quota: Arc<AtomicUsize>,
    cancel: CancelToken,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for Dreamer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dreamer").finish_non_exhaustive()
    }
}

enum DreamCommand {
    ConfigUpdated(MemoryRuntimeConfig),
    DreamNow {
        req: MemoryDreamRequest,
        reply: oneshot::Sender<Result<MemoryDreamReport>>,
    },
    StepScheduledTick {
        now_ms: i64,
        reply: oneshot::Sender<bool>,
    },
}

impl Dreamer {
    /// Spawns the serialized background sleep-time `Dreamer` actor without blocking startup.
    #[must_use]
    pub fn spawn(init: DreamerInit) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = CancelToken::new();
        let last_activity_ms = Arc::new(AtomicI64::new(current_unix_ms()));
        let has_pending_bot_tape = Arc::new(AtomicBool::new(false));
        let host_slot_quota = init
            .host_slot_quota
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(MAX_SLOT_BYTES_PER_EXTENSION)));
        let worker = DreamerWorker {
            omachine: init.omachine,
            backend: init.backend,
            embedder: init.embedder,
            generator: init.generator,
            slots: init.slots,
            observer: init.observer,
            coordinator: init.coordinator,
            host_slot_quota: Arc::clone(&host_slot_quota),
            config: init.initial_config,
            last_activity_ms: Arc::clone(&last_activity_ms),
            has_pending_bot_tape: Arc::clone(&has_pending_bot_tape),
            consecutive_failures: 0,
            retry_not_before_ms: None,
            cancel: cancel.clone(),
        };
        let handle = tokio::spawn(worker.run(rx));
        Self {
            tx,
            last_activity_ms,
            has_pending_bot_tape,
            host_slot_quota,
            cancel,
            join_handle: Mutex::new(Some(handle)),
        }
    }

    /// Updates the live negotiated host per-extension `StaticSlot` byte quota.
    pub fn set_host_slot_quota(&self, quota_bytes: usize) {
        self.host_slot_quota.store(
            quota_bytes.min(MAX_SLOT_BYTES_PER_EXTENSION),
            Ordering::Release,
        );
    }

    /// Records live Foreground conversation or explicit-write activity so idle triggers wait for quiet periods.
    pub fn record_activity(&self) {
        self.record_activity_at(current_unix_ms());
    }

    fn record_activity_at(&self, epoch_ms: i64) {
        self.last_activity_ms.store(epoch_ms, Ordering::Relaxed);
    }

    /// Returns the bounded exponential failure backoff delay (`60s -> 300s -> 900s -> 3600s`)
    /// applied after `consecutive_failures` failed scheduled cycles (`0` = first failure -> `60s`).
    #[must_use]
    pub const fn failure_backoff(consecutive_failures: u32) -> Duration {
        let secs = match consecutive_failures {
            0 => DREAM_FAILURE_BACKOFF_SECS[0],
            1 => DREAM_FAILURE_BACKOFF_SECS[1],
            2 => DREAM_FAILURE_BACKOFF_SECS[2],
            _ => DREAM_FAILURE_BACKOFF_SECS[3],
        };
        Duration::from_secs(secs)
    }

    /// Marks Bot tape activity pending consolidation under `sleep_only` without resetting
    /// `last_activity_ms` so background Bot bursts never starve Foreground idle dreaming.
    pub fn record_bot_activity(&self) {
        self.has_pending_bot_tape.store(true, Ordering::Release);
    }

    /// Applies hot-reloaded [`MemoryRuntimeConfig`] (`mode`, `dream_idle_mins`, `cluster_min_items`, `model`).
    pub fn notify_config_changed(&self, config: MemoryRuntimeConfig) {
        let _ = self.tx.send(DreamCommand::ConfigUpdated(config));
    }

    /// Evaluates one scheduled idle/daily consolidation tick at an explicit Unix epoch millisecond
    /// timestamp `now_ms`, returning `true` if a cycle ran and succeeded.
    pub async fn step_scheduled_tick_at(&self, now_ms: i64) -> Result<bool> {
        let (reply, reply_rx) = oneshot::channel();
        self.tx
            .send(DreamCommand::StepScheduledTick { now_ms, reply })
            .map_err(|_| MemoryError::Transport("dreamer worker stopped".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| MemoryError::Transport("dreamer reply channel closed".to_owned()))
    }

    /// Executes an immediate serialized Cold Path consolidation cycle (`memory.dream`).
    pub async fn dream_now(&self, req: MemoryDreamRequest) -> Result<MemoryDreamReport> {
        let (reply, reply_rx) = oneshot::channel();
        self.tx
            .send(DreamCommand::DreamNow { req, reply })
            .map_err(|_| MemoryError::Transport("dreamer worker stopped".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| MemoryError::Transport("dreamer reply channel closed".to_owned()))?
    }

    /// Cooperatively cancels the background worker and awaits its clean exit.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let handle = self.join_handle.lock().await.take();
        if let Some(task) = handle {
            let _ = task.await;
        }
    }
}

struct DreamerWorker {
    omachine: Option<OMachineClient>,
    backend: Arc<dyn MemoryBackend>,
    embedder: Arc<dyn Embedder>,
    generator: Arc<dyn TextGenerator>,
    slots: Arc<dyn SlotPublisher>,
    observer: Option<Arc<WarmObserver>>,
    coordinator: Option<Arc<ModelRuntimeCoordinator>>,
    host_slot_quota: Arc<AtomicUsize>,
    config: MemoryRuntimeConfig,
    last_activity_ms: Arc<AtomicI64>,
    has_pending_bot_tape: Arc<AtomicBool>,
    consecutive_failures: u32,
    retry_not_before_ms: Option<i64>,
    cancel: CancelToken,
}

impl DreamerWorker {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<DreamCommand>) {
        let mut ticker = tokio::time::interval(DEFAULT_IDLE_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume immediate first tick so startup does not dream before registration completes.
        ticker.tick().await;

        loop {
            tokio::select! {
                () = self.cancel.cancelled() => break,
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else { break; };
                    self.handle_command(cmd).await;
                }
                _ = ticker.tick() => {
                    let _ = self
                        .maybe_run_scheduled_dream_at(current_unix_ms(), false)
                        .await;
                }
            }
        }
        debug!("cold path dreamer worker stopped");
    }

    async fn handle_command(&mut self, cmd: DreamCommand) {
        match cmd {
            DreamCommand::ConfigUpdated(next_cfg) => {
                self.config = next_cfg;
                self.reset_failure_backoff();
            }
            DreamCommand::DreamNow { req, reply } => {
                let res = self.execute_cycle(req, None).await;
                if res.is_ok() {
                    self.reset_failure_backoff();
                }
                let _ = reply.send(res);
            }
            DreamCommand::StepScheduledTick { now_ms, reply } => {
                let ran = self.maybe_run_scheduled_dream_at(now_ms, true).await;
                let _ = reply.send(ran);
            }
        }
    }

    fn reset_failure_backoff(&mut self) {
        self.consecutive_failures = 0;
        self.retry_not_before_ms = None;
    }

    fn record_failure_backoff(&mut self, now_ms: i64) -> Duration {
        let delay = Dreamer::failure_backoff(self.consecutive_failures);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay_ms = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
        self.retry_not_before_ms = Some(now_ms.saturating_add(delay_ms));
        delay
    }

    async fn maybe_run_scheduled_dream_at(
        &mut self,
        now_ms: i64,
        use_injected_clock: bool,
    ) -> bool {
        if self.config.mode == MemoryMode::ExplicitOnly {
            return false;
        }
        if self
            .retry_not_before_ms
            .is_some_and(|deadline_ms| now_ms < deadline_ms)
        {
            return false;
        }
        let last_activity_ms = self.last_activity_ms.load(Ordering::Relaxed);
        let idle_ms = now_ms.saturating_sub(last_activity_ms);
        let idle_threshold_ms = i64::try_from(self.config.dream_idle_mins)
            .unwrap_or(20)
            .saturating_mul(60_000);

        let last_dream_ms = self
            .backend
            .get_meta(META_KEY_LAST_DREAM_MS)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let daily_due =
            last_dream_ms > 0 && now_ms.saturating_sub(last_dream_ms) >= DAILY_DREAM_INTERVAL_MS;
        let idle_cooldown_elapsed =
            last_dream_ms == 0 || now_ms.saturating_sub(last_dream_ms) >= idle_threshold_ms;
        let idle_due = idle_ms >= idle_threshold_ms && idle_cooldown_elapsed;

        if !idle_due && !daily_due {
            return false;
        }
        let has_work = match self
            .has_pending_work(last_activity_ms, last_dream_ms, daily_due)
            .await
        {
            Ok(flag) => flag,
            Err(err) => {
                let delay = self.record_failure_backoff(now_ms);
                warn!(
                    error = %err,
                    consecutive_failures = self.consecutive_failures,
                    retry_in_secs = delay.as_secs(),
                    "dreamer pending work probe failed; backing off"
                );
                return false;
            }
        };
        if !has_work {
            return false;
        }

        match self
            .execute_cycle(
                MemoryDreamRequest::default(),
                use_injected_clock.then_some(now_ms),
            )
            .await
        {
            Ok(_) => {
                self.reset_failure_backoff();
                true
            }
            Err(MemoryError::Cancelled) => {
                debug!("scheduled sleep-time dreamer cycle cancelled during shutdown");
                false
            }
            Err(err) => {
                let delay = self.record_failure_backoff(now_ms);
                warn!(
                    error = %err,
                    consecutive_failures = self.consecutive_failures,
                    retry_in_secs = delay.as_secs(),
                    "scheduled sleep-time dreamer cycle failed; backing off and preserving state for retry"
                );
                false
            }
        }
    }

    async fn has_pending_work(
        &self,
        last_activity_ms: i64,
        last_dream_ms: i64,
        daily_due: bool,
    ) -> Result<bool> {
        if daily_due {
            return Ok(true);
        }
        let stats = self.backend.stats().await?;
        if stats.mental_models_dirty > 0 {
            return Ok(true);
        }
        let raw_cursor = self
            .backend
            .get_meta(conflict::META_KEY_LAST_CONFLICT_MS)
            .await?;
        let (since_ms, since_id) = conflict::parse_conflict_cursor(raw_cursor.as_deref());
        let recent = self
            .backend
            .list_recent_memories_since(since_ms, since_id, 1)
            .await?;
        if !recent.is_empty() {
            return Ok(true);
        }
        if self.config.mode == MemoryMode::SleepOnly {
            return Ok(last_activity_ms > last_dream_ms
                || self.has_pending_bot_tape.load(Ordering::Acquire));
        }
        Ok(false)
    }

    async fn execute_cycle(
        &self,
        req: MemoryDreamRequest,
        now_ms_override: Option<i64>,
    ) -> Result<MemoryDreamReport> {
        if self.cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        let started = StdInstant::now();
        let now_ms = now_ms_override.unwrap_or_else(current_unix_ms);
        let target = &self.config.inference_target;

        // Stage 0: Flush deferred Warm Path tape spans under `auto` / `sleep_only` (or explicit `--ingest`).
        let had_pending_bot_tape = self.has_pending_bot_tape.swap(false, Ordering::AcqRel);
        let ingested_warm = if let Some(ref observer) = self.observer {
            match race_cancel(&self.cancel, observer.flush_for_dream(req.ingest)).await {
                Ok(flushed) => {
                    if !flushed && had_pending_bot_tape {
                        self.has_pending_bot_tape.store(true, Ordering::Release);
                    }
                    flushed
                }
                Err(err) => {
                    if had_pending_bot_tape {
                        self.has_pending_bot_tape.store(true, Ordering::Release);
                    }
                    return Err(err);
                }
            }
        } else {
            false
        };

        // Stage 1: Reasoning-first bi-temporal conflict resolution.
        let conflict_stats = run_conflict_resolution(
            self.backend.as_ref(),
            self.generator.as_ref(),
            target,
            now_ms,
            &self.cancel,
        )
        .await?;

        // Stage 2: Reversible same-kind entity alias consolidation + observation clustering.
        let consol_stats = run_entity_and_observation_consolidation(
            self.backend.as_ref(),
            self.embedder.as_ref(),
            self.generator.as_ref(),
            self.config.cluster_min_items,
            target,
            now_ms,
            &self.cancel,
        )
        .await?;

        if consol_stats.needs_backfill
            && let Some(ref coordinator) = self.coordinator
        {
            coordinator.notify_backfill();
        }

        // Stage 3: Diff-gated Mental Model compilation & StaticSlot projection bounded to the live
        // negotiated host quota (`8 KiB` on legacy hosts, `16 KiB` with `SlotQuota16k`).
        let host_slot_quota = self.host_slot_quota.load(Ordering::Acquire);
        let model_stats = run_mental_model_compilation(
            self.backend.as_ref(),
            self.generator.as_ref(),
            self.slots.as_ref(),
            target,
            MentalModelCompileOptions::new(now_ms)
                .with_host_slot_quota(host_slot_quota)
                .with_force_compile(req.force_compile),
            &self.cancel,
        )
        .await?;

        // Persist completion watermark only after all stages succeed without transient error.
        let done_ms = now_ms_override.unwrap_or_else(current_unix_ms);
        self.backend
            .set_meta(META_KEY_LAST_DREAM_MS, &done_ms.to_string())
            .await?;

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let report = MemoryDreamReport {
            ingested_warm,
            conflicts_evaluated: conflict_stats.evaluated,
            memories_superseded: conflict_stats.superseded,
            entities_consolidated: consol_stats.entities_consolidated,
            observations_created: consol_stats.observations_created,
            models_recompiled: model_stats.models_recompiled,
            slots_updated: model_stats.slots_updated,
            slots_deleted: model_stats.slots_deleted,
            elapsed_ms,
        };

        // Stage 4: Broadcast `memory.dream.completed` onto live SignalBus.
        if let Some(ref omachine) = self.omachine
            && let Ok(payload) = serde_json::to_value(&report)
        {
            if let Err(err) = omachine
                .signals()
                .emit_simple(SIGNAL_DREAM_COMPLETED, payload)
                .await
            {
                debug!(error = %err, "non-fatal: failed to emit memory.dream.completed signal");
            } else {
                info!(
                    superseded = report.memories_superseded,
                    entities = report.entities_consolidated,
                    observations = report.observations_created,
                    slots_updated = report.slots_updated,
                    elapsed_ms = report.elapsed_ms,
                    "cold path dreamer cycle completed"
                );
            }
        }

        Ok(report)
    }
}
