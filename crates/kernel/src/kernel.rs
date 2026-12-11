// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level `KernelConfig`, `KernelDeps`, and `Kernel` assembly wiring `store`, `oracle`,
//! `capability`, `runtime`, `bot`, `gateway`, `foreground`, and `builtins`.

use std::sync::Arc;
use std::time::Duration;

use proto::ReasoningEffort;
use proto::event::Event;
use proto::runtime::{ExtensionInferenceGuardrails, ForegroundConcurrencyConfig};
use serde_json::json;

use crate::bot::{BotConfig, BotPool, BotPoolInit};
use crate::builtins::build_kernel_builtins;
use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::{Clock, SystemClock};
use crate::error::{KernelError, Result};
use crate::foreground::{
    ForegroundCompactor, ForegroundCompactorInit, ForegroundDataPlane, ForegroundDriver,
    ForegroundDriverInit,
};
use crate::gateway::{Gateway, GatewayInit};
use crate::hook::HookRegistry;
use crate::oracle::{GenerateRequest, InferCaller, InferOutcome, Oracle};
use crate::runtime::{
    LiveConfig, LiveConfigSnapshot, PriorityInbox, RuntimeConfigPatch, RuntimeConfigView,
    StaticSlot,
};
use crate::signal::SignalBus;
use crate::skill::SkillRegistry;
use crate::store::{BlobStore, BotRecord, BotStore, EventStore, SecretStore, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, TelemetryPruneReport};

/// Top-level runtime configuration and operational guardrails for [`Kernel`].
#[derive(Debug, Clone)]
pub struct KernelConfig {
    /// Primary model route/ID used by Foreground inference and Foreground compaction
    /// (also fallback when `bot_model` or `utility_model` is `None`).
    pub default_model: String,
    /// Optional default reasoning effort for Foreground inference (`None` = provider default;
    /// never inherited by Bots or background compaction).
    pub default_reasoning_effort: Option<ReasoningEffort>,
    /// Optional dedicated model route/ID for specialist Bot execution and Bot compaction
    /// (`None` falls back to `default_model`).
    pub bot_model: Option<String>,
    /// Optional default reasoning effort for specialist Bot inference (`None` = provider default;
    /// never applied to Bot compaction or `status_note` distillation).
    pub bot_reasoning_effort: Option<ReasoningEffort>,
    /// Optional low-cost, low-latency auxiliary model route/ID for lightweight non-reasoning chores
    /// (Bot `status_note` distillation and extension chores such as title/tag generation; `None`
    /// falls back to `default_model`).
    pub utility_model: Option<String>,
    /// Optional dedicated lightweight model route/ID for Tier-2 semantic commutativity arbitration
    /// (`None` falls back to `utility_model`, then `default_model`).
    pub arbiter_model: Option<String>,
    /// Host-configured static `Zone 0C` / `Zone B0D` system-prompt slots (ordered by `slot_id`;
    /// hot-updatable live via [`Kernel::upsert_static_slot`] or Control Plane `"slot.*"`).
    pub static_slots: Vec<StaticSlot>,
    /// Maximum total UTF-8 bytes rendered from `static_slots` (`32 KiB` default).
    pub max_static_slot_bytes: usize,
    /// Maximum per-turn UTF-8 bytes accepted from dynamic `BeforeInfer` hooks (`16 KiB` default).
    pub max_dynamic_hook_bytes: usize,
    /// Sliding liveness timeout shared by Foreground and `Bot` capability calls without `Heartbeat`
    /// progress (`3 mins` default; `Duration::ZERO` disables).
    pub capability_idle_timeout: Duration,
    /// Repetitive capability calls before injecting a corrective warning across Foreground and `Bot`s (`3` default).
    pub stuck_warn_threshold: usize,
    /// Repetitive capability calls before aborting the active run across Foreground and `Bot`s (`5` default).
    pub stuck_abort_threshold: usize,
    /// Maximum inline output bytes before offloading to `BlobStore`, also capping `read_blob` slices (`32 KiB` default).
    pub max_inline_result_bytes: usize,
    /// Context window percentage triggering post-turn async Foreground compaction (`75` default; `0` disables).
    pub foreground_compaction_watermark_pct: u8,
    /// Minimum complete `User` turn groups retained uncompressed on `Timeline::Foreground` (`6` default).
    pub foreground_min_recent_groups: usize,
    /// Concurrent speculative Foreground trajectory limits and asymmetric Tier-2 conflict thresholds.
    pub foreground_concurrency: ForegroundConcurrencyConfig,
    /// Bounded depth of Foreground's `PriorityInbox` (`1024` default; startup-fixed).
    pub foreground_inbox_capacity: usize,
    /// Bounded per-session transient `StreamFrame` buffer capacity in `Gateway` (`128` default; startup-fixed).
    pub session_stream_capacity: usize,
    /// Maximum events returned per `DataClientFrame::Sync` page (`256` default; startup-fixed).
    pub max_sync_batch: usize,
    /// Interval between automatic `TelemetryEntry::Metrics` samples in [`Kernel::run`] (`30s` default; `Duration::ZERO` disables).
    pub metrics_sample_interval: Duration,
    /// Interval between automatic [`Kernel::sweep_expired_blobs`] runs in [`Kernel::run`] (`1 hour` default; `Duration::ZERO` disables).
    pub blob_sweep_interval: Duration,
    /// Interval between automatic expired bearer-token & pairing-ticket purges in [`Kernel::run`]
    /// (`15s` default; `Duration::ZERO` disables). Runs independently of `blob_sweep_interval`.
    pub auth_maintenance_interval: Duration,
    /// Retention horizon for unpinned ephemeral blobs (`72 hours` default).
    pub ephemeral_blob_ttl: Duration,
    /// Prompt-cache TTL horizon before cold-cache historical media pruning activates (`5 mins` default; `Duration::ZERO` disables).
    pub media_cache_ttl: Duration,
    /// Number of recent completed turns whose media stay inline during cold-cache pruning (`2` default).
    pub media_keep_recent_turns: usize,
    /// Retention horizon in days for persisted telemetry (`metrics`, `usage`, `traces`);
    /// defaults to `90` days (`0` disables automatic pruning).
    pub telemetry_retention_days: u32,
    /// Specialist `BotPool` parameters.
    pub bot: BotConfig,
    /// Maximum cross-extension Control Plane RPC relay hops (`4` default; clamped `1..=32`).
    pub control_max_hops: u8,
    /// Maximum causal relay hops across custom `signal.emit` chains (`4` default; clamped `1..=32`).
    pub signal_max_hops: u8,
    /// Maximum custom `signal.emit` calls per sliding 60-second window per extension (`600` default; `0` disables).
    pub signal_max_emits_per_minute: u32,
    /// Host-enforced guardrails for extension `inference.generate` Syscalls.
    pub extension_inference: ExtensionInferenceGuardrails,
}

impl Default for KernelConfig {
    fn default() -> Self {
        Self {
            default_model: "default".to_owned(),
            default_reasoning_effort: None,
            bot_model: None,
            bot_reasoning_effort: None,
            utility_model: None,
            arbiter_model: None,
            static_slots: Vec::new(),
            max_static_slot_bytes: 32 * 1024,
            max_dynamic_hook_bytes: 16 * 1024,
            capability_idle_timeout: Duration::from_mins(3),
            stuck_warn_threshold: 3,
            stuck_abort_threshold: 5,
            max_inline_result_bytes: 32 * 1024,
            foreground_compaction_watermark_pct: 75,
            foreground_min_recent_groups: 6,
            foreground_concurrency: ForegroundConcurrencyConfig::default(),
            foreground_inbox_capacity: 1024,
            session_stream_capacity: 128,
            max_sync_batch: 256,
            metrics_sample_interval: Duration::from_secs(30),
            blob_sweep_interval: Duration::from_hours(1),
            auth_maintenance_interval: Duration::from_secs(15),
            ephemeral_blob_ttl: Duration::from_hours(72),
            media_cache_ttl: Duration::from_millis(proto::runtime::DEFAULT_MEDIA_CACHE_TTL_MS),
            media_keep_recent_turns: proto::runtime::DEFAULT_MEDIA_KEEP_RECENT_TURNS,
            telemetry_retention_days: 90,
            bot: BotConfig::default(),
            control_max_hops: proto::runtime::DEFAULT_CONTROL_MAX_HOPS,
            signal_max_hops: proto::runtime::DEFAULT_SIGNAL_MAX_HOPS,
            signal_max_emits_per_minute: proto::runtime::DEFAULT_SIGNAL_MAX_EMITS_PER_MINUTE,
            extension_inference: ExtensionInferenceGuardrails::default(),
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

    /// Returns the resolved Tier-2 semantic arbiter model route/ID
    /// (falling back to `utility_model`, then `default_model`).
    #[inline]
    pub fn resolved_arbiter_model(&self) -> &str {
        self.arbiter_model
            .as_deref()
            .unwrap_or_else(|| self.resolved_utility_model())
    }

    fn into_live_snapshot(self) -> LiveConfigSnapshot {
        LiveConfigSnapshot {
            default_model: self.default_model,
            default_reasoning_effort: self.default_reasoning_effort,
            bot_model: self.bot_model,
            bot_reasoning_effort: self.bot_reasoning_effort,
            utility_model: self.utility_model,
            arbiter_model: self.arbiter_model,
            static_slots: Arc::from(self.static_slots),
            max_static_slot_bytes: self.max_static_slot_bytes,
            max_dynamic_hook_bytes: self.max_dynamic_hook_bytes,
            capability_idle_timeout: self.capability_idle_timeout,
            stuck_warn_threshold: self.stuck_warn_threshold,
            stuck_abort_threshold: self.stuck_abort_threshold,
            max_inline_result_bytes: self.max_inline_result_bytes,
            foreground_compaction_watermark_pct: self.foreground_compaction_watermark_pct,
            foreground_min_recent_groups: self.foreground_min_recent_groups,
            foreground_concurrency: self.foreground_concurrency,
            ephemeral_blob_ttl: self.ephemeral_blob_ttl,
            media_cache_ttl: self.media_cache_ttl,
            media_keep_recent_turns: self.media_keep_recent_turns,
            bot_roster_size: self.bot.roster_size,
            bot_inbox_capacity: self.bot.inbox_capacity,
            bot_max_hops: self.bot.max_bot_hops,
            control_max_hops: self.control_max_hops.clamp(1, 32),
            signal_max_hops: self.signal_max_hops.clamp(1, 32),
            signal_max_emits_per_minute: self.signal_max_emits_per_minute,
            bot_default_budget: self.bot.default_budget,
            bot_compaction_watermark_pct: self.bot.compaction_watermark_pct,
            bot_min_recent_steps: self.bot.min_recent_steps,
            bot_max_status_note_bytes: self.bot.max_status_note_bytes,
            extension_inference: self.extension_inference,
        }
    }
}

/// Pluggable persistence, oracle, and telemetry boundaries injected into [`Kernel`].
pub struct KernelDeps {
    /// Authoritative three-timeline append-only event tape.
    pub events: Arc<dyn EventStore>,
    /// Persistent specialist `Bot` registry.
    pub bots: Arc<dyn BotStore>,
    /// Atomic key-value store for tokens, compaction cursors, and pending channel markers.
    pub state: Arc<dyn StateStore>,
    /// Content-addressed binary asset store.
    pub blobs: Arc<dyn BlobStore>,
    /// Optional host-managed isolated credential vault backing `secret.*` Syscalls.
    pub secrets: Option<Arc<dyn SecretStore>>,
    /// Multi-vendor streaming LLM inference boundary.
    pub oracle: Arc<dyn Oracle>,
    /// Asynchronous usage, metrics, and trace sink.
    pub telemetry: Arc<dyn Telemetry>,
}

/// Complete cloud-authoritative microkernel assembling `Gateway`, `PriorityInbox`, `BotPool`,
/// `ForegroundDriver`, `CapabilityRegistry`, `HookRegistry`, `SignalBus`, and `SkillRegistry`.
pub struct Kernel {
    clock: Arc<dyn Clock>,
    blobs: Arc<dyn BlobStore>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    hooks: Arc<HookRegistry>,
    signals: Arc<SignalBus>,
    skills: Arc<SkillRegistry>,
    foreground_inbox: Arc<PriorityInbox>,
    bots: Arc<BotPool>,
    gateway: Arc<Gateway>,
    foreground: ForegroundDriver,
    infer: InferCaller,
    live_config: Arc<LiveConfig>,
    metrics_sample_interval: Duration,
    blob_sweep_interval: Duration,
    auth_maintenance_interval: Duration,
    telemetry_retention_days: u32,
    shutdown: CancelToken,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cfg = self.live_config.snapshot();
        f.debug_struct("Kernel")
            .field("default_model", &cfg.default_model)
            .field("bot_model", &cfg.bot_model)
            .field("utility_model", &cfg.utility_model)
            .field("arbiter_model", &cfg.arbiter_model)
            .field("active_bots", &self.bots.active_count())
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Constructs a [`Kernel`] backed by [`SystemClock`].
    pub fn new(config: KernelConfig, deps: KernelDeps) -> Self {
        Self::with_clock(config, Arc::new(SystemClock::new()), deps)
    }

    /// Constructs a [`Kernel`] with an explicit [`Clock`] (enabling deterministic `ManualClock` tests).
    pub fn with_clock(config: KernelConfig, clock: Arc<dyn Clock>, deps: KernelDeps) -> Self {
        let max_concurrent_bots = config.bot.max_concurrent_bots;
        let session_stream_capacity = config.session_stream_capacity;
        let max_sync_batch = config.max_sync_batch;
        let metrics_sample_interval = config.metrics_sample_interval;
        let blob_sweep_interval = config.blob_sweep_interval;
        let auth_maintenance_interval = config.auth_maintenance_interval;
        let telemetry_retention_days = config.telemetry_retention_days;

        let core = CoreRegistries::new(&config, &deps, &clock);
        let live_config = Arc::new(LiveConfig::new(config.into_live_snapshot()));
        let shutdown = CancelToken::new();
        let foreground_compactor = Arc::new(ForegroundCompactor::new(ForegroundCompactorInit {
            live_config: Arc::clone(&live_config),
            infer: core.infer.clone(),
            events: Arc::clone(&deps.events),
            state: Arc::clone(&deps.state),
            telemetry: Arc::clone(&deps.telemetry),
            clock: Arc::clone(&clock),
            shutdown: shutdown.clone(),
        }));

        let (bots, gateway) = assemble_bots_and_gateway(BotsGatewayAssembly {
            max_concurrent_bots,
            session_stream_capacity,
            max_sync_batch,
            live_config: &live_config,
            core: &core,
            foreground_compactor: &foreground_compactor,
            clock: &clock,
            events: &deps.events,
            state: &deps.state,
            bots_store: deps.bots,
            blobs: &deps.blobs,
            secrets: deps.secrets,
            oracle: &deps.oracle,
            telemetry: &deps.telemetry,
            shutdown: &shutdown,
        });
        core.capabilities
            .register_kernel_builtins(build_kernel_builtins(
                &bots,
                &core.skills,
                &core.foreground_inbox,
                &deps.events,
                &gateway,
                live_config.max_inline_atomic(),
            ));

        let foreground = assemble_foreground_driver(ForegroundAssembly {
            live_config: &live_config,
            core: &core,
            compactor: foreground_compactor,
            gateway: &gateway,
            bots: &bots,
            events: deps.events,
            state: deps.state,
            blobs: Arc::clone(&deps.blobs),
            oracle: deps.oracle,
            telemetry: &deps.telemetry,
            clock: &clock,
            shutdown: &shutdown,
        });

        Self {
            clock,
            blobs: deps.blobs,
            telemetry: deps.telemetry,
            metrics: core.metrics,
            capabilities: core.capabilities,
            hooks: core.hooks,
            signals: core.signals,
            skills: core.skills,
            foreground_inbox: core.foreground_inbox,
            bots,
            gateway,
            foreground,
            infer: core.infer,
            live_config,
            metrics_sample_interval,
            blob_sweep_interval,
            auth_maintenance_interval,
            telemetry_retention_days,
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

    /// Returns the hot-pluggable synchronous boundary [`HookRegistry`].
    #[inline]
    pub fn hooks(&self) -> &Arc<HookRegistry> {
        &self.hooks
    }

    /// Returns the unified asynchronous [`SignalBus`].
    #[inline]
    pub fn signals(&self) -> &Arc<SignalBus> {
        &self.signals
    }

    /// Returns the cloud-authoritative [`SkillRegistry`].
    #[inline]
    pub fn skills(&self) -> &Arc<SkillRegistry> {
        &self.skills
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

    /// Returns the currently active primary Foreground model route/ID.
    #[inline]
    pub fn default_model(&self) -> String {
        self.live_config.snapshot().default_model.clone()
    }

    /// Returns the currently active primary Foreground reasoning effort default.
    #[inline]
    pub fn default_reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.live_config.snapshot().default_reasoning_effort
    }

    /// Returns the currently active specialist `Bot` model route/ID (falling back to `default_model`).
    #[inline]
    pub fn bot_model(&self) -> String {
        self.live_config.snapshot().resolved_bot_model().to_owned()
    }

    /// Returns the currently active specialist `Bot` reasoning effort default.
    #[inline]
    pub fn bot_reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.live_config.snapshot().bot_reasoning_effort
    }

    /// Returns the currently active auxiliary utility model route/ID (falling back to `default_model`).
    #[inline]
    pub fn utility_model(&self) -> String {
        self.live_config
            .snapshot()
            .resolved_utility_model()
            .to_owned()
    }

    /// Returns the currently active Tier-2 semantic arbiter model route/ID
    /// (falling back to `utility_model`, then `default_model`).
    #[inline]
    pub fn arbiter_model(&self) -> String {
        self.live_config
            .snapshot()
            .resolved_arbiter_model()
            .to_owned()
    }

    /// Returns an `O(1)` snapshot of the sorted static `Zone 0C` / `Zone B0D` prompt slots.
    #[inline]
    pub fn static_slots(&self) -> Arc<[StaticSlot]> {
        Arc::clone(&self.live_config.snapshot().static_slots)
    }

    /// Hot-upserts and durably persists a static prompt slot (e.g. persona/rules) by `slot_id`.
    pub async fn upsert_static_slot(&self, slot: StaticSlot) -> Result<()> {
        let _ = self.gateway.put_static_slot(slot).await?;
        Ok(())
    }

    /// Hot-removes and durably deletes a static prompt slot by `slot_id`, returning `true` if one existed.
    pub async fn remove_static_slot(&self, slot_id: &str) -> Result<bool> {
        self.gateway.delete_static_slot(slot_id).await
    }

    /// Atomically replaces and durably persists all static prompt slots (validated and sorted by `slot_id`).
    pub async fn replace_static_slots(&self, slots: Vec<StaticSlot>) -> Result<()> {
        self.gateway.replace_static_slots(slots).await
    }

    /// Returns a serializable snapshot of all hot-reloadable runtime configuration fields.
    pub fn runtime_config(&self) -> RuntimeConfigView {
        self.live_config.view()
    }

    /// Atomically validates, durably persists, and applies a partial hot-reload configuration patch.
    pub async fn update_runtime_config(
        &self,
        patch: &RuntimeConfigPatch,
    ) -> Result<RuntimeConfigView> {
        self.gateway.apply_runtime_config_patch(patch.clone()).await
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

    /// Garbage-collects unpinned ephemeral blobs older than the active `ephemeral_blob_ttl`.
    pub async fn sweep_expired_blobs(&self) -> Result<u64> {
        let ttl = self.live_config.snapshot().ephemeral_blob_ttl;
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        let cutoff_ms = self.clock.now_ms().saturating_sub(ttl_ms);
        self.blobs.sweep_expired(cutoff_ms).await
    }

    /// Permanently prunes telemetry records (`metrics`, `usage`, `traces`) older than
    /// `telemetry_retention_days` (returns an empty report when retention is `0`).
    pub async fn prune_expired_telemetry(&self) -> Result<TelemetryPruneReport> {
        if self.telemetry_retention_days == 0 {
            return Ok(TelemetryPruneReport::default());
        }
        let retention_ms = i64::from(self.telemetry_retention_days).saturating_mul(86_400_000);
        let cutoff_ms = self.clock.now_ms().saturating_sub(retention_ms);
        self.telemetry.prune_before(cutoff_ms).await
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
        let active_tokens = self.gateway.reload_and_recover().await?;
        let recovered = self.bots.recover().await?;
        tracing::info!(
            active_tokens,
            recovered_bots = recovered.len(),
            "kernel recovery completed"
        );
        Ok(recovered)
    }

    /// Waits for the next batch in Foreground's `PriorityInbox` and runs one Foreground turn.
    pub async fn step(&self) -> Result<Option<Event>> {
        self.foreground.step().await
    }

    /// Runs the Foreground loop, periodic metrics sampler, and optional blob sweeper until [`Kernel::shutdown`].
    pub async fn run(&self) -> Result<()> {
        let _shutdown_guard = self.shutdown.drop_guard();
        let foreground_loop = async {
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

        let (res, (), (), (), ()) = tokio::join!(
            foreground_loop,
            self.run_metrics_sampler(),
            self.run_blob_sweeper(),
            self.run_telemetry_pruner(),
            self.run_auth_maintenance(),
        );
        self.shutdown.cancel();
        self.bots.drain().await;
        self.foreground.drain_compactor().await;
        if let Err(err) = self.gateway.flush_token_usage(0).await {
            tracing::warn!(error = %err, "final token last_used_at flush failed during shutdown");
        }
        let flush_res = self.telemetry.flush().await;
        res.and(flush_res)
    }

    async fn run_metrics_sampler(&self) {
        let interval = self.metrics_sample_interval;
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

    async fn run_blob_sweeper(&self) {
        let interval = self.blob_sweep_interval;
        if interval.is_zero() {
            self.shutdown.cancelled().await;
            return;
        }
        let Some(first_tick) = tokio::time::Instant::now().checked_add(interval) else {
            self.shutdown.cancelled().await;
            return;
        };

        let mut ticker = tokio::time::interval_at(first_tick, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while self
            .shutdown
            .run_until_cancelled(ticker.tick())
            .await
            .is_some()
        {
            if let Err(err) = self.sweep_expired_blobs().await {
                self.telemetry.record(TelemetryEntry::Trace {
                    kind: "kernel.blob_sweep_error".to_owned(),
                    payload: json!({
                        "code": err.code(),
                        "message": err.to_string(),
                    }),
                    created_at: self.clock.now_ms(),
                });
            }
        }
    }

    async fn run_telemetry_pruner(&self) {
        const TELEMETRY_PRUNE_INTERVAL: Duration = Duration::from_hours(1);

        if self.telemetry_retention_days == 0 {
            self.shutdown.cancelled().await;
            return;
        }
        let Some(first_tick) = tokio::time::Instant::now().checked_add(TELEMETRY_PRUNE_INTERVAL)
        else {
            self.shutdown.cancelled().await;
            return;
        };

        let mut ticker = tokio::time::interval_at(first_tick, TELEMETRY_PRUNE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while self
            .shutdown
            .run_until_cancelled(ticker.tick())
            .await
            .is_some()
        {
            match self.prune_expired_telemetry().await {
                Ok(report) if report.total_removed() > 0 => {
                    tracing::info!(
                        metrics_removed = report.metrics_removed,
                        usage_removed = report.usage_removed,
                        traces_removed = report.traces_removed,
                        retention_days = self.telemetry_retention_days,
                        "pruned expired telemetry records"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "periodic telemetry retention prune failed");
                }
            }
        }
    }

    async fn run_auth_maintenance(&self) {
        const TOKEN_USAGE_FLUSH_INTERVAL: Duration = Duration::from_mins(5);
        const TOKEN_USAGE_FLUSH_MIN_DELTA_MS: i64 = 300_000;

        let interval = self.auth_maintenance_interval;
        if interval.is_zero() {
            self.shutdown.cancelled().await;
            return;
        }
        let Some(first_tick) = tokio::time::Instant::now().checked_add(interval) else {
            self.shutdown.cancelled().await;
            return;
        };

        let mut ticker = tokio::time::interval_at(first_tick, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_usage_flush = tokio::time::Instant::now();
        while self
            .shutdown
            .run_until_cancelled(ticker.tick())
            .await
            .is_some()
        {
            if let Err(err) = self.gateway.purge_expired_pairings().await {
                tracing::warn!(error = %err, "periodic pairing ticket sweep failed");
            }
            if let Err(err) = self.gateway.purge_expired_tokens().await {
                tracing::warn!(error = %err, "periodic expired token sweep failed");
            }
            if last_usage_flush.elapsed() >= TOKEN_USAGE_FLUSH_INTERVAL {
                if let Err(err) = self
                    .gateway
                    .flush_token_usage(TOKEN_USAGE_FLUSH_MIN_DELTA_MS)
                    .await
                {
                    tracing::warn!(error = %err, "periodic token last_used_at flush failed");
                }
                last_usage_flush = tokio::time::Instant::now();
            }
        }
    }
}

struct CoreRegistries {
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    hooks: Arc<HookRegistry>,
    signals: Arc<SignalBus>,
    skills: Arc<SkillRegistry>,
    foreground_inbox: Arc<PriorityInbox>,
    foreground_tape_lock: Arc<tokio::sync::Mutex<()>>,
    infer: InferCaller,
}

impl CoreRegistries {
    fn new(config: &KernelConfig, deps: &KernelDeps, clock: &Arc<dyn Clock>) -> Self {
        let metrics = Arc::new(RuntimeMetrics::new());
        let capabilities = Arc::new(CapabilityRegistry::with_metrics(Arc::clone(&metrics)));
        let hooks = Arc::new(HookRegistry::new());
        let signals = Arc::new(SignalBus::default());
        let foreground_inbox = Arc::new(PriorityInbox::with_metrics(
            config.foreground_inbox_capacity,
            Arc::clone(&metrics),
        ));
        let foreground_tape_lock = Arc::new(tokio::sync::Mutex::new(()));
        let skills = Arc::new(SkillRegistry::new(
            Arc::clone(&deps.state),
            Arc::clone(&deps.blobs),
            Arc::clone(&signals),
            Arc::clone(clock),
        ));
        let infer = InferCaller::new(
            Arc::clone(clock),
            Arc::clone(&deps.oracle),
            Arc::clone(&deps.blobs),
            Arc::clone(&deps.telemetry),
            Arc::clone(&metrics),
            Arc::clone(&signals),
        );
        Self {
            metrics,
            capabilities,
            hooks,
            signals,
            skills,
            foreground_inbox,
            foreground_tape_lock,
            infer,
        }
    }
}

struct BotsGatewayAssembly<'a> {
    max_concurrent_bots: usize,
    session_stream_capacity: usize,
    max_sync_batch: usize,
    live_config: &'a Arc<LiveConfig>,
    core: &'a CoreRegistries,
    foreground_compactor: &'a Arc<ForegroundCompactor>,
    clock: &'a Arc<dyn Clock>,
    events: &'a Arc<dyn EventStore>,
    state: &'a Arc<dyn StateStore>,
    bots_store: Arc<dyn BotStore>,
    blobs: &'a Arc<dyn BlobStore>,
    secrets: Option<Arc<dyn SecretStore>>,
    oracle: &'a Arc<dyn Oracle>,
    telemetry: &'a Arc<dyn Telemetry>,
    shutdown: &'a CancelToken,
}

fn assemble_bots_and_gateway(params: BotsGatewayAssembly<'_>) -> (Arc<BotPool>, Arc<Gateway>) {
    let bots = Arc::new(BotPool::new(BotPoolInit {
        max_concurrent_bots: params.max_concurrent_bots,
        live_config: Arc::clone(params.live_config),
        hooks: Arc::clone(&params.core.hooks),
        signals: Arc::clone(&params.core.signals),
        clock: Arc::clone(params.clock),
        events: Arc::clone(params.events),
        bots: params.bots_store,
        blobs: Arc::clone(params.blobs),
        oracle: Arc::clone(params.oracle),
        infer: params.core.infer.clone(),
        telemetry: Arc::clone(params.telemetry),
        metrics: Arc::clone(&params.core.metrics),
        capabilities: Arc::clone(&params.core.capabilities),
        skills: Arc::clone(&params.core.skills),
        foreground_inbox: Arc::clone(&params.core.foreground_inbox),
        shutdown: params.shutdown.clone(),
    }));

    let gateway = Arc::new(Gateway::new(GatewayInit {
        clock: Arc::clone(params.clock),
        events: Arc::clone(params.events),
        state: Arc::clone(params.state),
        blobs: Arc::clone(params.blobs),
        secrets: params.secrets,
        oracle: Arc::clone(params.oracle),
        infer: params.core.infer.clone(),
        telemetry: Arc::clone(params.telemetry),
        metrics: Arc::clone(&params.core.metrics),
        capabilities: Arc::clone(&params.core.capabilities),
        hooks: Arc::clone(&params.core.hooks),
        signals: Arc::clone(&params.core.signals),
        skills: Arc::clone(&params.core.skills),
        bots: Arc::clone(&bots),
        foreground_inbox: Arc::clone(&params.core.foreground_inbox),
        foreground_tape_lock: Arc::clone(&params.core.foreground_tape_lock),
        foreground_compactor: Arc::clone(params.foreground_compactor),
        session_stream_capacity: params.session_stream_capacity,
        max_sync_batch: params.max_sync_batch,
        live_config: Arc::clone(params.live_config),
    }));
    (bots, gateway)
}

struct ForegroundAssembly<'a> {
    live_config: &'a Arc<LiveConfig>,
    core: &'a CoreRegistries,
    compactor: Arc<ForegroundCompactor>,
    gateway: &'a Arc<Gateway>,
    bots: &'a Arc<BotPool>,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    telemetry: &'a Arc<dyn Telemetry>,
    clock: &'a Arc<dyn Clock>,
    shutdown: &'a CancelToken,
}

fn assemble_foreground_driver(params: ForegroundAssembly<'_>) -> ForegroundDriver {
    ForegroundDriver::new(ForegroundDriverInit {
        live_config: Arc::clone(params.live_config),
        hooks: Arc::clone(&params.core.hooks),
        signals: Arc::clone(&params.core.signals),
        inbox: Arc::clone(&params.core.foreground_inbox),
        tape_lock: Arc::clone(&params.core.foreground_tape_lock),
        compactor: params.compactor,
        data_plane: Arc::clone(params.gateway) as Arc<dyn ForegroundDataPlane>,
        bots: Arc::clone(params.bots),
        capabilities: Arc::clone(&params.core.capabilities),
        skills: Arc::clone(&params.core.skills),
        events: params.events,
        state: params.state,
        blobs: params.blobs,
        oracle: params.oracle,
        infer: params.core.infer.clone(),
        telemetry: Arc::clone(params.telemetry),
        metrics: Arc::clone(&params.core.metrics),
        clock: Arc::clone(params.clock),
        shutdown: params.shutdown.clone(),
    })
}
