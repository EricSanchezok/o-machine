// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level `KernelConfig` and `Kernel` assembly wiring `store`, `oracle`, `capability`,
//! `runtime`, `bot`, `gateway`, and `foreground`.

use std::sync::Arc;
use std::time::Duration;

use proto::event::Event;
use serde_json::json;

use crate::bot::{BotConfig, BotPool, BotPoolInit};
use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::{Clock, SystemClock};
use crate::error::{KernelError, Result};
use crate::foreground::{
    ForegroundCompactor, ForegroundCompactorInit, ForegroundDriver, ForegroundDriverInit,
    build_kernel_builtins,
};
use crate::gateway::{Gateway, GatewayInit};
use crate::oracle::{GenerateRequest, InferCaller, InferOutcome, Oracle};
use crate::runtime::{ContextHook, PriorityInbox, StaticSlot};
use crate::store::{BlobStore, BotRecord, BotStore, EventStore, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry};

/// Top-level runtime configuration and operational guardrails for [`Kernel`].
#[derive(Debug, Clone)]
pub struct KernelConfig {
    /// Primary model route/ID used by Foreground (and fallback when `bot_model` or `utility_model` is `None`).
    pub default_model: String,
    /// Optional dedicated model route/ID for specialist Bots (`None` falls back to `default_model`).
    pub bot_model: Option<String>,
    /// Optional low-cost, low-latency auxiliary model route/ID for lightweight kernel and extension
    /// chores (timeline compaction, Bot `status_note` distillation, title/tag extraction; `None`
    /// falls back to `default_model`).
    pub utility_model: Option<String>,
    /// Host-configured static `Zone 0` system-prompt slots (ordered deterministically by `slot_id`).
    pub static_slots: Vec<StaticSlot>,
    /// Maximum total UTF-8 bytes rendered from `static_slots` (`32 KiB` default).
    pub max_static_slot_bytes: usize,
    /// Maximum per-turn UTF-8 bytes accepted from dynamic `ContextHook`s (`16 KiB` default).
    pub max_dynamic_hook_bytes: usize,
    /// Maximum uncompressed `Timeline::Foreground` events scanned per turn (`128` default).
    pub foreground_history_limit: usize,
    /// Context window percentage triggering post-turn async Foreground compaction (`75` default; `0` disables).
    pub foreground_compaction_watermark_pct: u8,
    /// Minimum complete `User` turn groups retained uncompressed on `Timeline::Foreground` (`6` default).
    pub foreground_min_recent_groups: usize,
    /// Bounded depth of Foreground's `PriorityInbox` (`1024` default).
    pub foreground_inbox_capacity: usize,
    /// Bounded per-session transient `StreamFrame` buffer capacity in `Gateway` (`128` default).
    pub session_stream_capacity: usize,
    /// Maximum events returned per `ClientFrame::Sync` page (`256` default).
    pub max_sync_batch: usize,
    /// Interval between automatic `TelemetryEntry::Metrics` samples in [`Kernel::run`] (`30s` default).
    pub metrics_sample_interval: Duration,
    /// Retention horizon for unpinned ephemeral blobs (`72 hours` default).
    pub ephemeral_blob_ttl: Duration,
    /// Specialist `BotPool` configuration and guardrails.
    pub bot: BotConfig,
}

impl Default for KernelConfig {
    fn default() -> Self {
        Self {
            default_model: "default".to_owned(),
            bot_model: None,
            utility_model: None,
            static_slots: Vec::new(),
            max_static_slot_bytes: 32 * 1024,
            max_dynamic_hook_bytes: 16 * 1024,
            foreground_history_limit: 128,
            foreground_compaction_watermark_pct: 75,
            foreground_min_recent_groups: 6,
            foreground_inbox_capacity: 1024,
            session_stream_capacity: 128,
            max_sync_batch: 256,
            metrics_sample_interval: Duration::from_secs(30),
            ephemeral_blob_ttl: Duration::from_hours(72),
            bot: BotConfig::default(),
        }
    }
}

impl KernelConfig {
    /// Returns the resolved specialist `Bot` model route/ID (falling back to `default_model`).
    #[inline]
    pub fn resolved_bot_model(&self) -> &str {
        self.bot_model.as_deref().unwrap_or(&self.default_model)
    }

    /// Returns the resolved auxiliary utility model route/ID (falling back to `default_model`).
    #[inline]
    pub fn resolved_utility_model(&self) -> &str {
        self.utility_model.as_deref().unwrap_or(&self.default_model)
    }
}

/// Complete cloud-authoritative microkernel assembling `Gateway`, `PriorityInbox`, `BotPool`,
/// `ForegroundDriver`, and `CapabilityRegistry`.
pub struct Kernel {
    clock: Arc<dyn Clock>,
    blobs: Arc<dyn BlobStore>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    foreground_inbox: Arc<PriorityInbox>,
    bots: Arc<BotPool>,
    gateway: Arc<Gateway>,
    foreground: ForegroundDriver,
    infer: InferCaller,
    config: KernelConfig,
    shutdown: CancelToken,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("default_model", &self.config.default_model)
            .field("bot_model", &self.config.bot_model)
            .field("utility_model", &self.config.utility_model)
            .field("active_bots", &self.bots.active_count())
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Constructs a [`Kernel`] backed by [`SystemClock`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: KernelConfig,
        events: Arc<dyn EventStore>,
        bot_store: Arc<dyn BotStore>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        oracle: Arc<dyn Oracle>,
        telemetry: Arc<dyn Telemetry>,
        capabilities: Option<Arc<CapabilityRegistry>>,
        hooks: Vec<Arc<dyn ContextHook>>,
    ) -> Self {
        Self::with_clock(
            config,
            Arc::new(SystemClock::new()),
            events,
            bot_store,
            state,
            blobs,
            oracle,
            telemetry,
            capabilities,
            hooks,
        )
    }

    /// Constructs a [`Kernel`] with an explicit [`Clock`] (enabling deterministic `ManualClock` tests).
    #[allow(clippy::too_many_arguments)]
    pub fn with_clock(
        config: KernelConfig,
        clock: Arc<dyn Clock>,
        events: Arc<dyn EventStore>,
        bot_store: Arc<dyn BotStore>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        oracle: Arc<dyn Oracle>,
        telemetry: Arc<dyn Telemetry>,
        capabilities: Option<Arc<CapabilityRegistry>>,
        hooks: Vec<Arc<dyn ContextHook>>,
    ) -> Self {
        let metrics = Arc::new(RuntimeMetrics::new());
        let capabilities = capabilities
            .unwrap_or_else(|| Arc::new(CapabilityRegistry::with_metrics(Arc::clone(&metrics))));
        let foreground_inbox = Arc::new(PriorityInbox::with_metrics(
            config.foreground_inbox_capacity,
            Arc::clone(&metrics),
        ));
        let shutdown = CancelToken::new();

        let infer = InferCaller::new(
            Arc::clone(&clock),
            Arc::clone(&oracle),
            Arc::clone(&blobs),
            Arc::clone(&telemetry),
            Arc::clone(&metrics),
        );

        let mut sorted_slots = config.static_slots.clone();
        sorted_slots.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
        let static_slots: Arc<[StaticSlot]> = Arc::from(sorted_slots);
        let hooks: Arc<[Arc<dyn ContextHook>]> = Arc::from(hooks);

        let resolved_utility_model = config.resolved_utility_model().to_owned();

        let bots = Arc::new(BotPool::new(BotPoolInit {
            config: config.bot.clone(),
            model: config.resolved_bot_model().to_owned(),
            utility_model: resolved_utility_model.clone(),
            max_static_bytes: config.max_static_slot_bytes,
            max_dynamic_bytes: config.max_dynamic_hook_bytes,
            static_slots: Arc::clone(&static_slots),
            hooks: Arc::clone(&hooks),
            clock: Arc::clone(&clock),
            events: Arc::clone(&events),
            bots: bot_store,
            blobs: Arc::clone(&blobs),
            oracle: Arc::clone(&oracle),
            infer: infer.clone(),
            telemetry: Arc::clone(&telemetry),
            metrics: Arc::clone(&metrics),
            capabilities: Arc::clone(&capabilities),
            foreground_inbox: Arc::clone(&foreground_inbox),
            shutdown: shutdown.clone(),
        }));

        let gateway = Arc::new(Gateway::new(GatewayInit {
            clock: Arc::clone(&clock),
            events: Arc::clone(&events),
            state: Arc::clone(&state),
            blobs: Arc::clone(&blobs),
            oracle: Arc::clone(&oracle),
            telemetry: Arc::clone(&telemetry),
            metrics: Arc::clone(&metrics),
            capabilities: Arc::clone(&capabilities),
            bots: Arc::clone(&bots),
            foreground_inbox: Arc::clone(&foreground_inbox),
            session_stream_capacity: config.session_stream_capacity,
            max_sync_batch: config.max_sync_batch,
            ephemeral_blob_ttl: config.ephemeral_blob_ttl,
        }));

        let builtins = build_kernel_builtins(
            &bots,
            &foreground_inbox,
            &events,
            &gateway,
            config.bot.max_inline_result_bytes,
        );
        capabilities.register_kernel_builtins(builtins);

        let foreground = assemble_foreground_driver(AssembleForegroundParams {
            config: &config,
            utility_model: resolved_utility_model,
            static_slots,
            hooks,
            foreground_inbox: Arc::clone(&foreground_inbox),
            gateway: Arc::clone(&gateway),
            bots: Arc::clone(&bots),
            capabilities: Arc::clone(&capabilities),
            events,
            state,
            blobs: Arc::clone(&blobs),
            oracle,
            infer: infer.clone(),
            telemetry: Arc::clone(&telemetry),
            metrics: Arc::clone(&metrics),
            clock: Arc::clone(&clock),
            shutdown: shutdown.clone(),
        });

        Self {
            clock,
            blobs,
            telemetry,
            metrics,
            capabilities,
            foreground_inbox,
            bots,
            gateway,
            foreground,
            infer,
            config,
            shutdown,
        }
    }

    /// Returns the transport-agnostic three-plane [`Gateway`].
    #[inline]
    pub fn gateway(&self) -> &Arc<Gateway> {
        &self.gateway
    }

    /// Returns the specialist [`BotPool`].
    #[inline]
    pub fn bots(&self) -> &Arc<BotPool> {
        &self.bots
    }

    /// Returns the [`CapabilityRegistry`].
    #[inline]
    pub fn capabilities(&self) -> &Arc<CapabilityRegistry> {
        &self.capabilities
    }

    /// Returns Foreground's [`PriorityInbox`].
    #[inline]
    pub fn foreground_inbox(&self) -> &Arc<PriorityInbox> {
        &self.foreground_inbox
    }

    /// Returns the lock-free [`RuntimeMetrics`] register bank.
    #[inline]
    pub fn metrics(&self) -> &Arc<RuntimeMetrics> {
        &self.metrics
    }

    /// Returns the resolved primary Foreground model route/ID.
    #[inline]
    pub fn default_model(&self) -> &str {
        &self.config.default_model
    }

    /// Returns the resolved specialist `Bot` model route/ID (falling back to `default_model`).
    #[inline]
    pub fn bot_model(&self) -> &str {
        self.config.resolved_bot_model()
    }

    /// Returns the resolved auxiliary utility model route/ID (falling back to `default_model`).
    #[inline]
    pub fn utility_model(&self) -> &str {
        self.config.resolved_utility_model()
    }

    /// Executes a metered single-shot non-tool LLM generation request.
    pub async fn generate(
        &self,
        req: GenerateRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<InferOutcome> {
        self.infer.generate(req, cancel).await
    }

    /// Executes [`Kernel::generate`] and returns concatenated UTF-8 text.
    pub async fn generate_text(
        &self,
        req: GenerateRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<String> {
        self.infer.generate_text(req, cancel).await
    }

    /// Captures an immediate [`RuntimeMetrics`] snapshot into [`Telemetry`].
    pub fn sample_metrics(&self) {
        self.telemetry.record(TelemetryEntry::Metrics {
            snapshot: self.metrics.snapshot(),
            created_at: self.clock.now_ms(),
        });
    }

    /// Garbage-collects unpinned ephemeral blobs older than `config.ephemeral_blob_ttl`.
    pub async fn sweep_expired_blobs(&self) -> Result<u64> {
        let ttl_ms = i64::try_from(self.config.ephemeral_blob_ttl.as_millis()).unwrap_or(i64::MAX);
        let cutoff_ms = self.clock.now_ms().saturating_sub(ttl_ms);
        self.blobs.sweep_expired(cutoff_ms).await
    }

    /// Initiates cooperative shutdown of Foreground, `BotPool`, and background samplers.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Awaits completion of any in-flight background Foreground compaction task.
    pub async fn flush_compactor(&self) {
        self.foreground.drain_compactor().await;
    }

    /// Reloads persisted tokens, re-enqueues pending channel receipts, and converges stale `Running` Bots.
    pub async fn recover(&self) -> Result<Vec<BotRecord>> {
        self.gateway.reload_and_recover().await?;
        self.bots.recover().await
    }

    /// Waits for the next batch in Foreground's `PriorityInbox` and runs one Foreground turn.
    pub async fn step(&self) -> Result<Option<Event>> {
        self.foreground.step().await
    }

    /// Runs the Foreground loop and periodic metrics sampler until [`Kernel::shutdown`] triggers.
    pub async fn run(&self) -> Result<()> {
        let _shutdown_guard = self.shutdown.drop_guard();
        let fg_loop = async {
            loop {
                match self.step().await {
                    Ok(_) => {}
                    Err(KernelError::ShuttingDown) => return Ok(()),
                    Err(err) => {
                        self.telemetry.record(TelemetryEntry::Trace {
                            kind: "foreground.step_error".to_owned(),
                            payload: json!({
                                "code": err.code(),
                                "retryable": err.is_retryable(),
                                "message": err.to_string(),
                            }),
                            created_at: self.clock.now_ms(),
                        });
                    }
                }
            }
        };

        let (res, ()) = tokio::join!(fg_loop, self.run_metrics_sampler());
        self.shutdown.cancel();
        self.bots.drain().await;
        self.foreground.drain_compactor().await;
        let flush_res = self.telemetry.flush().await;
        res.and(flush_res)
    }

    async fn run_metrics_sampler(&self) {
        let interval = self.config.metrics_sample_interval;
        if interval.is_zero() {
            self.shutdown.cancelled().await;
            return;
        }

        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while self
            .shutdown
            .run_until_cancelled(ticker.tick())
            .await
            .is_some()
        {
            self.sample_metrics();
        }
    }
}

struct AssembleForegroundParams<'a> {
    config: &'a KernelConfig,
    utility_model: String,
    static_slots: Arc<[StaticSlot]>,
    hooks: Arc<[Arc<dyn ContextHook>]>,
    foreground_inbox: Arc<PriorityInbox>,
    gateway: Arc<Gateway>,
    bots: Arc<BotPool>,
    capabilities: Arc<CapabilityRegistry>,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    infer: InferCaller,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    clock: Arc<dyn Clock>,
    shutdown: CancelToken,
}

fn assemble_foreground_driver(params: AssembleForegroundParams<'_>) -> ForegroundDriver {
    let compactor = Arc::new(ForegroundCompactor::new(ForegroundCompactorInit {
        model: params.utility_model,
        watermark_pct: params.config.foreground_compaction_watermark_pct,
        min_recent_groups: params.config.foreground_min_recent_groups,
        history_scan_limit: params
            .config
            .foreground_history_limit
            .saturating_mul(2)
            .max(64),
        infer: params.infer.clone(),
        events: Arc::clone(&params.events),
        state: Arc::clone(&params.state),
        telemetry: Arc::clone(&params.telemetry),
        clock: Arc::clone(&params.clock),
        shutdown: params.shutdown.clone(),
    }));

    ForegroundDriver::new(ForegroundDriverInit {
        model: params.config.default_model.clone(),
        history_limit: params.config.foreground_history_limit,
        max_static_bytes: params.config.max_static_slot_bytes,
        max_dynamic_bytes: params.config.max_dynamic_hook_bytes,
        capability_idle_timeout: params.config.bot.capability_idle_timeout,
        stuck_warn_threshold: params.config.bot.stuck_warn_threshold,
        stuck_abort_threshold: params.config.bot.stuck_abort_threshold,
        max_inline_bytes: params.config.bot.max_inline_result_bytes,
        static_slots: params.static_slots,
        hooks: params.hooks,
        inbox: params.foreground_inbox,
        compactor,
        gateway: params.gateway,
        bots: params.bots,
        capabilities: params.capabilities,
        events: params.events,
        state: params.state,
        blobs: params.blobs,
        oracle: params.oracle,
        infer: params.infer,
        telemetry: params.telemetry,
        metrics: params.metrics,
        clock: params.clock,
        shutdown: params.shutdown,
    })
}
