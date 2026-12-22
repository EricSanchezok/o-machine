// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stateful `BotPool` orchestrating `spawn`, `talk`, `stop`, `close`, `query`, `recover`,
//! 64-slot `Running`-first roster caching, semaphore queuing, and `BotTurnHost`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use proto::Actor;
use proto::capability::CapabilityCall;
use proto::control::{
    BotSpawnRequest, TimelineCompactReceipt, TimelineContextSnapshot, TimelineSurfaceSnapshot,
};
use proto::event::{Event, EventKind, Part, Priority, Source, StreamFrame};
use proto::identity::FieldPatch;
use proto::signal::Signal;
use proto::store::{normalize_bot_label_patch, normalize_bot_labels};
use proto::{BotId, MAX_BOT_IDEMPOTENCY_KEY_LEN, ModelSlot, SourceId};
use serde_json::json;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

use crate::bot::compactor::{BotCompactionDeps, compact_bot_now, maybe_compact_bot};
use crate::bot::context::{
    BotContextBuild, BotItemsProjection, build_bot_context, project_bot_items,
};
use crate::bot::prompt::compose_bot_system;
use crate::cancel::CancelToken;
use crate::capability::{Caller, CapabilityRegistry, RunBudget};
use crate::clock::Clock;
use crate::error::{KernelError, Result, StoreErrorKind};
use crate::hook::HookRegistry;
use crate::oracle::{
    Context, GenerateRequest, InferCaller, InferDelta, ModelSpec, Oracle, validate_model_and_effort,
};
use crate::runtime::{
    Envelope, LiveConfig, LiveConfigSnapshot, PriorityInbox, TurnDeps, TurnHost, TurnOutcome,
    TurnSurface, compute_usage_pct, estimate_context_tokens, estimate_parts_tokens,
    exceeds_compaction_watermark, flatten_parts_text, format_source_header, prepend_attribution,
    run_turn, validate_message_parts,
};
use crate::signal::SignalBus;
use crate::skill::SkillRegistry;
use crate::store::presentation::InboxPresentation;
use crate::store::{
    AppendOutcome, BlobStore, BotAnchor, BotPage, BotPatch, BotPolicy, BotQuery, BotRecord,
    BotStatus, BotStore, BotSummary, EventStore, NewEvent, Timeline, append_pinned_event,
    load_uncompacted_events,
};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage, UsageSummary};

const DEFAULT_MAX_STATUS_NOTE_BYTES: usize = 240;
const MAX_STATUS_NOTE_INPUT_BYTES: usize = 8 * 1024;
const STATUS_NOTE_EXCERPT_MARKER: &str = "\n[...omitted...]\n";
const RESTART_INTERRUPTED_NOTE: &str = "interrupted by kernel restart";
const BOT_STATUS_NOTE_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/bot_status_note_system.md").trim_ascii();

/// Operational parameters dedicated to [`BotPool`].
#[derive(Debug, Clone)]
pub struct BotConfig {
    /// Maximum simultaneously executing `Bot` turns (`32` default; startup-fixed semaphore permits).
    pub max_concurrent_bots: usize,
    /// Maximum non-`Closed` `BotSummary` entries cached for Foreground's `Zone 3B` (`64` default).
    pub roster_size: usize,
    /// Bounded `PriorityInbox` depth per newly awakened `Bot` (`256` default).
    pub inbox_capacity: usize,
    /// Maximum peer-to-peer `Bot -> Bot` `talk` hops before requiring Foreground coordination (`8` default).
    pub max_bot_hops: u8,
    /// Optional per-run duration/token/cost guardrails (`RunBudget::default()` = all `None`).
    pub default_budget: RunBudget,
    /// Context window percentage triggering proactive Bot compaction (mid-turn between steps and
    /// asynchronously at turn end; `75` default; `0` disables).
    pub compaction_watermark_pct: u8,
    /// Minimum trailing atomic step units retained uncompressed when compacting (`6` default).
    pub min_recent_steps: usize,
    /// Maximum UTF-8 bytes stored in `BotRecord::status_note` (`240` default; completed outputs
    /// exceeding this threshold are stored truncated immediately and distilled asynchronously via
    /// `utility_model`; `0` disables `status_note` updates).
    pub max_status_note_bytes: usize,
}

impl Default for BotConfig {
    fn default() -> Self {
        Self {
            max_concurrent_bots: 32,
            roster_size: 64,
            inbox_capacity: 256,
            max_bot_hops: 8,
            default_budget: RunBudget::default(),
            compaction_watermark_pct: 75,
            min_recent_steps: 6,
            max_status_note_bytes: DEFAULT_MAX_STATUS_NOTE_BYTES,
        }
    }
}

pub(crate) struct BotPoolInit {
    pub(crate) max_concurrent_bots: usize,
    pub(crate) live_config: Arc<LiveConfig>,
    pub(crate) hooks: Arc<HookRegistry>,
    pub(crate) signals: Arc<SignalBus>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) bots: Arc<dyn BotStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) infer: InferCaller,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) foreground_inbox: Arc<PriorityInbox>,
    pub(crate) shutdown: CancelToken,
}

/// Authenticated origin of a [`BotPool::spawn`] (initial task) or [`BotPool::talk`] message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotSender {
    /// Internal agent caller (`Foreground` or peer `Bot` carrying relay `hop`).
    Agent(Caller),
    /// Authenticated full operator Control Plane caller (`owner = None`).
    Control(Source),
    /// Authenticated least-privilege extension caller (`owner = Some(source.id)`).
    Extension(Source),
}

impl BotSender {
    /// Convenience constructor for [`Caller::Foreground`].
    #[inline]
    #[must_use]
    pub const fn foreground() -> Self {
        Self::Agent(Caller::Foreground)
    }

    /// Returns the immutable owning extension [`SourceId`] when spawned by an extension token.
    #[inline]
    #[must_use]
    pub fn owner(&self) -> Option<SourceId> {
        match self {
            Self::Extension(source) => Some(source.id.clone()),
            Self::Agent(_) | Self::Control(_) => None,
        }
    }
}

struct ActiveBotHandle {
    inbox: Arc<PriorityInbox>,
    close_cancel: CancelToken,
    turn_abort: CancelToken,
    closing: Arc<AtomicBool>,
}

enum BotSlot {
    /// Worker is transitioning `Idle -> Running` in `BotStore`; concurrent callers await `done`
    /// rather than enqueueing into an unspawned inbox.
    Activating {
        done: watch::Sender<bool>,
        closing: Arc<AtomicBool>,
        stop_requested: Arc<AtomicBool>,
    },
    /// Manual `timeline.compact` is executing on an idle Bot; `close()` and `shutdown()` cancel it.
    Compacting {
        done: watch::Sender<bool>,
        closing: Arc<AtomicBool>,
        cancel: CancelToken,
    },
    /// Live worker owning `inbox` and cancellation handles.
    Active(ActiveBotHandle),
}

enum IdempotencyState {
    /// Leading caller is validating/enqueueing this `(bot_id, key)`; concurrent duplicate callers
    /// await `outcome` (`Some(true)` = accepted/committed, `Some(false)` = failed/cancelled).
    InFlight(watch::Sender<Option<bool>>),
    /// Envelope has been accepted into the Bot's inbox and is awaiting durable tape commit.
    Accepted,
}

enum TalkPresentation {
    Reserve,
    Reserved(Option<InboxPresentation>),
}

struct ExternalCallSlot {
    generation: u64,
    cancel: CancelToken,
    active_calls: usize,
}

struct BotBackgroundJob {
    generation: u64,
    cancel: CancelToken,
}

/// Per-Bot cancellation and single-flight registry for detached post-turn background jobs.
#[derive(Default)]
struct BotJobRegistry {
    jobs: Arc<Mutex<HashMap<BotId, BotBackgroundJob>>>,
    next_gen: AtomicU64,
}

struct BotJobGuard {
    jobs: Arc<Mutex<HashMap<BotId, BotBackgroundJob>>>,
    bot_id: BotId,
    generation: u64,
}

impl Drop for BotJobGuard {
    fn drop(&mut self) {
        let mut guard = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .get(&self.bot_id)
            .is_some_and(|job| job.generation == self.generation)
        {
            guard.remove(&self.bot_id);
        }
    }
}

impl BotJobRegistry {
    fn replace(&self, bot_id: &BotId, parent: &CancelToken) -> (CancelToken, BotJobGuard) {
        let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
        let cancel = parent.child();
        let prev = {
            let mut guard = self
                .jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(
                bot_id.clone(),
                BotBackgroundJob {
                    generation,
                    cancel: cancel.clone(),
                },
            )
        };
        if let Some(old) = prev {
            old.cancel.cancel();
        }
        (
            cancel,
            BotJobGuard {
                jobs: Arc::clone(&self.jobs),
                bot_id: bot_id.clone(),
                generation,
            },
        )
    }

    fn try_start(
        &self,
        bot_id: &BotId,
        parent: &CancelToken,
    ) -> Option<(CancelToken, BotJobGuard)> {
        let mut guard = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(bot_id) {
            return None;
        }
        let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
        let cancel = parent.child();
        guard.insert(
            bot_id.clone(),
            BotBackgroundJob {
                generation,
                cancel: cancel.clone(),
            },
        );
        Some((
            cancel,
            BotJobGuard {
                jobs: Arc::clone(&self.jobs),
                bot_id: bot_id.clone(),
                generation,
            },
        ))
    }

    fn cancel(&self, bot_id: &BotId) {
        let removed = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bot_id);
        if let Some(job) = removed {
            job.cancel.cancel();
        }
    }

    fn cancel_all(&self) {
        let jobs: Vec<BotBackgroundJob> = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, job)| job)
            .collect();
        for job in jobs {
            job.cancel.cancel();
        }
    }
}

struct PendingNoteRefinement {
    full_text: String,
    fallback_note: String,
    max_bytes: usize,
}

struct BotCompactionHint {
    model: String,
    max_context_tokens: usize,
    last_used_tokens: u64,
}

struct BotRunReport {
    outcome: TurnOutcome,
    compaction_hint: Option<BotCompactionHint>,
}

impl BotRunReport {
    const fn aborted() -> Self {
        Self {
            outcome: TurnOutcome::Aborted {
                partial_event: None,
            },
            compaction_hint: None,
        }
    }
}

#[derive(Default)]
struct PostRunBackgroundWork {
    note_refinement: Option<PendingNoteRefinement>,
    compaction_hint: Option<BotCompactionHint>,
}

/// RAII registration linking an out-of-turn external call (`capability.bot_invoke`) to its owning
/// Bot's `stop`/`close`/`shutdown` lifecycle cancellation.
pub(crate) struct ExternalCallGuard {
    slots: Arc<Mutex<HashMap<BotId, ExternalCallSlot>>>,
    bot_id: BotId,
    generation: u64,
    cancel: CancelToken,
}

impl ExternalCallGuard {
    pub(crate) const fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }
}

impl Drop for ExternalCallGuard {
    fn drop(&mut self) {
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = guard.get_mut(&self.bot_id)
            && slot.generation == self.generation
        {
            slot.active_calls = slot.active_calls.saturating_sub(1);
            if slot.active_calls == 0 {
                guard.remove(&self.bot_id);
            }
        }
    }
}

/// Persistent specialist `Bot` lifecycle manager and concurrent execution pool.
pub struct BotPool {
    live_config: Arc<LiveConfig>,
    hooks: Arc<HookRegistry>,
    signals: Arc<SignalBus>,
    clock: Arc<dyn Clock>,
    events: Arc<dyn EventStore>,
    bots: Arc<dyn BotStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    infer: InferCaller,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    skills: Arc<SkillRegistry>,
    foreground_inbox: Arc<PriorityInbox>,
    shutdown: CancelToken,
    semaphore: Arc<Semaphore>,
    active: Mutex<HashMap<BotId, BotSlot>>,
    external_call_cancels: Arc<Mutex<HashMap<BotId, ExternalCallSlot>>>,
    media_watermarks: Mutex<HashMap<BotId, u64>>,
    pending_idempotency: Mutex<HashMap<(BotId, String), IdempotencyState>>,
    roster_refresh_lock: tokio::sync::Mutex<()>,
    roster_cache: RwLock<Arc<[BotSummary]>>,
    tasks: Mutex<JoinSet<()>>,
    note_jobs: BotJobRegistry,
    compaction_jobs: BotJobRegistry,
    background_tasks: Mutex<JoinSet<()>>,
    next_id_seq: AtomicU64,
    next_turn_seq: AtomicU64,
    next_external_gen: AtomicU64,
}

impl std::fmt::Debug for BotPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotPool")
            .field("active_bots", &self.active_count())
            .field("roster_len", &self.roster_snapshot().len())
            .finish_non_exhaustive()
    }
}

impl BotPool {
    pub(crate) fn new(init: BotPoolInit) -> Self {
        let permits = init.max_concurrent_bots.max(1);
        Self {
            live_config: init.live_config,
            hooks: init.hooks,
            signals: init.signals,
            clock: init.clock,
            events: init.events,
            bots: init.bots,
            blobs: init.blobs,
            oracle: init.oracle,
            infer: init.infer,
            telemetry: init.telemetry,
            metrics: init.metrics,
            capabilities: init.capabilities,
            skills: init.skills,
            foreground_inbox: init.foreground_inbox,
            shutdown: init.shutdown,
            semaphore: Arc::new(Semaphore::new(permits)),
            active: Mutex::new(HashMap::new()),
            external_call_cancels: Arc::new(Mutex::new(HashMap::new())),
            media_watermarks: Mutex::new(HashMap::new()),
            pending_idempotency: Mutex::new(HashMap::new()),
            roster_refresh_lock: tokio::sync::Mutex::new(()),
            roster_cache: RwLock::new(Arc::from([])),
            tasks: Mutex::new(JoinSet::new()),
            note_jobs: BotJobRegistry::default(),
            compaction_jobs: BotJobRegistry::default(),
            background_tasks: Mutex::new(JoinSet::new()),
            next_id_seq: AtomicU64::new(1),
            next_turn_seq: AtomicU64::new(1),
            next_external_gen: AtomicU64::new(1),
        }
    }

    /// Parses a [`BotId`] argument, tolerating an optional `"bot:"` prefix copied from `[from: bot:<id>]` headers.
    pub(crate) fn parse_bot_id(raw: &str) -> Result<BotId> {
        let trimmed = raw.trim();
        let canonical = trimmed.strip_prefix("bot:").unwrap_or(trimmed);
        Ok(BotId::new(canonical)?)
    }

    /// Number of currently active (`Running`) Bots.
    pub fn active_count(&self) -> usize {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        count_active_handles(&active)
    }

    /// Current peer-to-peer `Bot -> Bot` hop ceiling.
    #[inline]
    pub fn max_bot_hops(&self) -> u8 {
        self.live_config.snapshot().bot_max_hops
    }

    /// Returns an `O(1)` snapshot of the top 64 non-`Closed` Bots (`Running` first, `updated_at DESC`).
    pub fn roster_snapshot(&self) -> Arc<[BotSummary]> {
        Arc::clone(
            &self
                .roster_cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Fetches a single [`BotRecord`] by `id`.
    pub async fn get(&self, id: &BotId) -> Result<Option<BotRecord>> {
        self.bots.get(id).await
    }

    /// Queries Bots with optional status filter, keyword search, and keyset pagination.
    pub async fn query(&self, query: &BotQuery) -> Result<BotPage> {
        self.bots.query(query).await
    }

    /// Computes a read-only context occupancy snapshot for `bot_id` (`timeline.context`).
    pub(crate) async fn inspect_context(
        &self,
        bot_id: &BotId,
        include_summary: bool,
    ) -> Result<TimelineContextSnapshot> {
        let record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        let cfg = self.live_config.snapshot();
        let (slot_model, slot_effort) = cfg.resolve_slot(ModelSlot::Bot);
        let model = record
            .model
            .clone()
            .unwrap_or_else(|| slot_model.to_owned());
        let reasoning_effort = record.reasoning_effort.or(slot_effort);
        let max_context_tokens = self
            .oracle
            .model(&model)
            .map(|spec| spec.max_context_tokens)
            .filter(|&n| n > 0);
        let surface = TurnSurface::for_bot(&record.policy, &self.capabilities, &self.skills, &cfg);
        let system = compose_bot_system(&record, &surface);
        let uncompacted = load_uncompacted_events(
            self.events.as_ref(),
            Timeline::Bot(record.id.as_str()),
            record.compacted_through_id,
            None,
        )
        .await?;
        let estimated_tokens =
            estimate_context_tokens(&system, record.compacted_summary.as_deref(), &uncompacted);
        let usage_pct = compute_usage_pct(estimated_tokens, max_context_tokens);
        let summary_bytes = record.compacted_summary.as_ref().map_or(0, String::len);
        Ok(TimelineContextSnapshot {
            timeline: format!("bot:{}", record.id),
            model,
            reasoning_effort,
            estimated_tokens,
            max_context_tokens,
            usage_pct,
            uncompacted_events: uncompacted.len(),
            compacted_through_id: record.compacted_through_id,
            compacted_summary_bytes: summary_bytes,
            compacted_summary: if include_summary {
                record.compacted_summary
            } else {
                None
            },
        })
    }

    /// Computes a read-only static `TurnSurface` snapshot for `bot_id` (`timeline.surface`).
    pub(crate) async fn inspect_surface(
        &self,
        bot_id: &BotId,
        include_prompt: bool,
    ) -> Result<TimelineSurfaceSnapshot> {
        let record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        let cfg = self.live_config.snapshot();
        let (slot_model, slot_effort) = cfg.resolve_slot(ModelSlot::Bot);
        let model = record
            .model
            .clone()
            .unwrap_or_else(|| slot_model.to_owned());
        let reasoning_effort = record.reasoning_effort.or(slot_effort);
        let surface = TurnSurface::for_bot(&record.policy, &self.capabilities, &self.skills, &cfg);
        let system = compose_bot_system(&record, &surface);
        let prompt_text = flatten_parts_text(&system);
        let static_prompt_bytes = prompt_text.len();
        let estimated_static_tokens = estimate_parts_tokens(&system);
        let capabilities = surface.summarize_capabilities();
        let cli_capabilities = surface.summarize_cli_capabilities();
        let static_slots = surface.summarize_slots();
        let hooks = self.hooks.list_for_actor(Some(&record.policy));
        Ok(TimelineSurfaceSnapshot {
            timeline: format!("bot:{}", record.id),
            actor: Self::bot_actor(&record),
            model,
            reasoning_effort,
            capabilities,
            cli_capabilities,
            group_instructions_count: surface.group_instructions.len(),
            bot_claims: Vec::new(),
            skills: surface.skills,
            hooks,
            static_slots,
            model_routes: Vec::new(),
            static_prompt_bytes,
            estimated_static_tokens,
            static_prompt: include_prompt.then_some(prompt_text),
        })
    }

    /// Runs a synchronous manual compaction on an idle specialist `Bot` (`timeline.compact`),
    /// rejecting `Running` bots with `Conflict` and `Closed` bots with `BotClosed`.
    pub(crate) async fn compact_bot(
        self: &Arc<Self>,
        bot_id: &BotId,
        keep_recent: Option<usize>,
        instructions: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<TimelineCompactReceipt> {
        if self.shutdown.is_cancelled() {
            return Err(KernelError::ShuttingDown);
        }
        let compact_cancel = cancel.child();
        let _activation_guard = {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active.contains_key(bot_id) {
                return Err(KernelError::store(
                    StoreErrorKind::Conflict,
                    format!(
                        "bot '{bot_id}' is currently running; wait for idle or stop it before compacting"
                    ),
                ));
            }
            let (done_tx, _done_rx) = watch::channel(false);
            active.insert(
                bot_id.clone(),
                BotSlot::Compacting {
                    done: done_tx,
                    closing: Arc::new(AtomicBool::new(false)),
                    cancel: compact_cancel.clone(),
                },
            );
            ActivatingBotGuard::new(Arc::clone(self), bot_id.clone())
        };

        self.compaction_jobs.cancel(bot_id);

        let mut record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        if record.status.is_closed() {
            return Err(KernelError::BotClosed(bot_id.clone()));
        }
        if record.status == BotStatus::Running {
            return Err(KernelError::store(
                StoreErrorKind::Conflict,
                format!(
                    "bot '{bot_id}' is currently running; wait for idle or stop it before compacting"
                ),
            ));
        }

        let cfg = self.live_config.snapshot();
        let (slot_model, _) = cfg.resolve_slot(ModelSlot::Bot);
        let model = record
            .model
            .clone()
            .unwrap_or_else(|| slot_model.to_owned());
        let model_spec = self
            .oracle
            .model(&model)
            .unwrap_or_else(|| ModelSpec::fallback(&model));
        let surface = TurnSurface::for_bot(&record.policy, &self.capabilities, &self.skills, &cfg);
        let system = compose_bot_system(&record, &surface);
        let before_events = load_uncompacted_events(
            self.events.as_ref(),
            Timeline::Bot(record.id.as_str()),
            record.compacted_through_id,
            None,
        )
        .await?;
        let before_tokens =
            estimate_context_tokens(&system, record.compacted_summary.as_deref(), &before_events);

        let min_recent_steps = keep_recent.unwrap_or(cfg.bot_min_recent_steps).max(1);
        let deps = BotCompactionDeps {
            model: &model,
            max_context_tokens: model_spec.max_context_tokens,
            watermark_pct: 100,
            min_recent_steps,
            instructions,
            infer: &self.infer,
            events: self.events.as_ref(),
            bots: self.bots.as_ref(),
            telemetry: self.telemetry.as_ref(),
            clock: self.clock.as_ref(),
        };
        let outcome = compact_bot_now(deps, &mut record, &compact_cancel).await?;
        let (compacted, after_tokens) = match outcome {
            Some(remaining) => (
                true,
                estimate_context_tokens(&system, record.compacted_summary.as_deref(), &remaining),
            ),
            None => (false, before_tokens),
        };
        Ok(TimelineCompactReceipt {
            timeline: format!("bot:{}", record.id),
            compacted,
            before_tokens,
            after_tokens,
            compacted_through_id: record.compacted_through_id,
            summary_bytes: record.compacted_summary.as_ref().map_or(0, String::len),
        })
    }

    /// Creates a new specialist `Bot` in `BotStore` from a typed [`BotSpawnRequest`] and optionally
    /// delivers initial `parts` attributed to `sender`.
    pub async fn spawn(
        self: &Arc<Self>,
        sender: &BotSender,
        req: BotSpawnRequest,
    ) -> Result<BotRecord> {
        if self.shutdown.is_cancelled() {
            return Err(KernelError::ShuttingDown);
        }
        let name = req.name.trim().to_owned();
        let role = req.role.trim().to_owned();
        if name.is_empty() || role.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bot 'name' and 'role' must not be empty".to_owned(),
            ));
        }
        if let Some(parts) = req.parts.as_deref() {
            validate_message_parts(parts)?;
        }
        let policy = match req.policy {
            Some(raw) => raw.normalize().map_err(KernelError::InvalidArgument)?,
            None => BotPolicy::default(),
        };
        let model = match req.model {
            Some(raw) => {
                let trimmed = raw.trim().to_owned();
                if trimmed.is_empty() {
                    return Err(KernelError::InvalidArgument(
                        "bot 'model' must not be empty".to_owned(),
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };
        let labels = normalize_bot_labels(req.labels).map_err(KernelError::InvalidArgument)?;
        validate_bot_label_write_access(sender, labels.keys().map(String::as_str))?;
        let reasoning_effort = req.reasoning_effort;
        if model.is_some() || reasoning_effort.is_some() {
            let cfg = self.live_config.snapshot();
            let (slot_model, slot_effort) = cfg.resolve_slot(ModelSlot::Bot);
            let effective_model = model.as_deref().unwrap_or(slot_model);
            let effective_effort = reasoning_effort.or(slot_effort);
            validate_model_and_effort(self.oracle.as_ref(), effective_model, effective_effort)?;
        }

        // Atomically validate and pin the presentation + declared assets before persisting the Bot,
        // preventing orphan Bots and sweep races between create and initial delivery.
        let presentation = match req.parts.as_deref() {
            Some(parts) => InboxPresentation::reserve(Arc::clone(&self.blobs), parts).await?,
            None => None,
        };

        let now = self.clock.now_ms();
        let seq = self.next_id_seq.fetch_add(1, Ordering::Relaxed);
        let id = BotId::new(format!("bot_{now}_{seq}"))?;
        let clean_inst = req
            .instructions
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let record = BotRecord {
            id: id.clone(),
            owner: sender.owner(),
            name,
            role,
            instructions: clean_inst,
            policy,
            model,
            reasoning_effort,
            labels,
            status: BotStatus::Idle,
            status_note: None,
            compacted_through_id: 0,
            compacted_summary: None,
            anchor: None,
            total_usage: UsageSummary::default(),
            created_at: now,
            updated_at: now,
        };
        if let Err(err) = self.persist_spawned_bot(&record).await {
            if let Some(presentation) = presentation {
                presentation.finish(false).await;
            }
            return Err(err);
        }

        if let Some(parts) = req.parts {
            let _ = self
                .talk_with_presentation(sender, &id, parts, Priority::Normal, presentation)
                .await?;
            return self
                .bots
                .get(&id)
                .await?
                .ok_or(KernelError::BotNotFound(id));
        }
        Ok(record)
    }

    async fn persist_spawned_bot(&self, record: &BotRecord) -> Result<()> {
        self.bots.create(record).await?;
        self.refresh_roster().await?;
        self.publish_bot_updated(record);
        tracing::info!(
            bot_id = %record.id,
            name = %record.name,
            in_roster = record.policy.in_roster,
            model = ?record.model,
            reasoning_effort = ?record.reasoning_effort,
            labels_count = record.labels.len(),
            "bot spawned"
        );
        Ok(())
    }

    /// Partially updates a non-`Closed` Bot's profile (`name`, `role`, `instructions`, `model`,
    /// `reasoning_effort`, `labels`) and/or [`BotPolicy`] attributed to `sender` (persists,
    /// refreshes the live roster, and emits [`Signal::BotUpdated`] immediately; changes to
    /// prompt/model/policy/labels apply cleanly on the Bot's next run).
    pub async fn patch(
        &self,
        sender: &BotSender,
        bot_id: &BotId,
        patch: BotPatch,
    ) -> Result<BotRecord> {
        if self.shutdown.is_cancelled() {
            return Err(KernelError::ShuttingDown);
        }
        let normalized = normalize_bot_patch(patch)?;
        validate_bot_label_write_access(sender, normalized.labels.keys().map(String::as_str))?;
        if !normalized.model.is_unchanged() || !normalized.reasoning_effort.is_unchanged() {
            let existing = self
                .bots
                .get(bot_id)
                .await?
                .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
            if existing.status.is_closed() {
                return Err(KernelError::BotClosed(bot_id.clone()));
            }
            let next_model = match &normalized.model {
                FieldPatch::Unchanged => existing.model.as_deref(),
                FieldPatch::Clear => None,
                FieldPatch::Set(m) => Some(m.as_str()),
            };
            let next_effort = match normalized.reasoning_effort {
                FieldPatch::Unchanged => existing.reasoning_effort,
                FieldPatch::Clear => None,
                FieldPatch::Set(e) => Some(e),
            };
            let cfg = self.live_config.snapshot();
            let (slot_model, slot_effort) = cfg.resolve_slot(ModelSlot::Bot);
            let effective_model = next_model.unwrap_or(slot_model);
            let effective_effort = next_effort.or(slot_effort);
            validate_model_and_effort(self.oracle.as_ref(), effective_model, effective_effort)?;
        }

        let now = self.clock.now_ms();
        let updated = self.bots.patch(bot_id, &normalized, now).await?;
        self.refresh_roster().await?;
        self.publish_bot_updated(&updated);
        tracing::info!(
            bot_id = %bot_id,
            name = %updated.name,
            in_roster = updated.policy.in_roster,
            model = ?updated.model,
            reasoning_effort = ?updated.reasoning_effort,
            labels_count = updated.labels.len(),
            "bot patched"
        );
        Ok(updated)
    }

    /// Delivers multimodal `talk` `parts` (`0ms` non-blocking) attributed to `sender` to `bot_id`,
    /// waking it if `Idle` or queueing into its live `PriorityInbox` if `Running`.
    ///
    /// When `idempotency_key` is provided, deduplicates against both in-flight inbox entries and
    /// committed `Timeline::Bot(bot_id)` records, returning `Ok(true)` if newly enqueued or
    /// `Ok(false)` if deduplicated.
    pub async fn talk(
        self: &Arc<Self>,
        sender: &BotSender,
        bot_id: &BotId,
        parts: Vec<Part>,
        priority: Priority,
        idempotency_key: Option<String>,
    ) -> Result<bool> {
        self.deliver_talk(
            sender,
            bot_id,
            parts,
            priority,
            idempotency_key,
            TalkPresentation::Reserve,
        )
        .await
    }

    /// Delivers `parts` using a presentation reservation already pinned before `create`/`patch`.
    pub(crate) async fn talk_with_presentation(
        self: &Arc<Self>,
        sender: &BotSender,
        bot_id: &BotId,
        parts: Vec<Part>,
        priority: Priority,
        presentation: Option<InboxPresentation>,
    ) -> Result<bool> {
        self.deliver_talk(
            sender,
            bot_id,
            parts,
            priority,
            None,
            TalkPresentation::Reserved(presentation),
        )
        .await
    }

    async fn deliver_talk(
        self: &Arc<Self>,
        sender: &BotSender,
        bot_id: &BotId,
        parts: Vec<Part>,
        priority: Priority,
        idempotency_key: Option<String>,
        reservation: TalkPresentation,
    ) -> Result<bool> {
        let (already_reserved, mut presentation) = match reservation {
            TalkPresentation::Reserve => (false, None),
            TalkPresentation::Reserved(pres) => (true, pres),
        };

        let setup = async {
            if self.shutdown.is_cancelled() {
                return Err(KernelError::ShuttingDown);
            }
            validate_message_parts(&parts)?;

            let normalized_key = normalize_bot_idempotency_key(idempotency_key)?;
            let (sender_header, sender_source, next_hop) = self.validate_sender(sender, bot_id)?;

            // Singleflight idempotency claim: concurrent same-key callers await the leader's outcome
            // instead of returning a premature `delivered: true` that could later roll back.
            let mut idem_guard = PendingIdempotencyGuard::new(self, None);
            if let Some(ref key) = normalized_key {
                match self.claim_idempotency_key(bot_id, key).await? {
                    IdempotencyClaim::Deduplicated => return Ok(None),
                    IdempotencyClaim::Leader(outcome_tx) => {
                        idem_guard.arm((bot_id.clone(), key.clone()), outcome_tx);
                    }
                }
                if self
                    .events
                    .contains_idempotency_key(Timeline::Bot(bot_id.as_str()), key)
                    .await?
                {
                    idem_guard.finish_deduplicated();
                    return Ok(None);
                }
            }

            if !already_reserved {
                presentation = InboxPresentation::reserve(Arc::clone(&self.blobs), &parts).await?;
            }
            Ok(Some((
                Envelope {
                    source: Some(sender_source),
                    parts: prepend_attribution(&sender_header, parts),
                    priority,
                    channel_event_id: None,
                    idempotency_key: normalized_key,
                    hop: next_hop,
                },
                idem_guard,
            )))
        }
        .await;

        let (envelope, mut idem_guard) = match setup {
            Ok(Some(ready)) => ready,
            Ok(None) => {
                if let Some(presentation) = presentation {
                    presentation.finish(false).await;
                }
                return Ok(false);
            }
            Err(err) => {
                if let Some(presentation) = presentation {
                    presentation.finish(false).await;
                }
                return Err(err);
            }
        };

        let delivery = self
            .activate_or_enqueue(bot_id, envelope, &mut idem_guard)
            .await;
        if let Some(presentation) = presentation {
            presentation.finish(delivery.is_ok()).await;
        }
        delivery.map(|()| true)
    }

    async fn claim_idempotency_key(&self, bot_id: &BotId, key: &str) -> Result<IdempotencyClaim> {
        loop {
            if self.shutdown.is_cancelled() {
                return Err(KernelError::ShuttingDown);
            }
            let maybe_wait = {
                let mut map = self
                    .pending_idempotency
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let map_key = (bot_id.clone(), key.to_owned());
                match map.get(&map_key) {
                    Some(IdempotencyState::Accepted) => return Ok(IdempotencyClaim::Deduplicated),
                    Some(IdempotencyState::InFlight(tx)) => Some(tx.subscribe()),
                    None => {
                        let (tx, _rx) = watch::channel(None);
                        map.insert(map_key, IdempotencyState::InFlight(tx.clone()));
                        return Ok(IdempotencyClaim::Leader(tx));
                    }
                }
            };
            if let Some(mut rx) = maybe_wait {
                let outcome = rx.wait_for(Option::is_some).await.ok().and_then(|v| *v);
                if outcome == Some(true) {
                    return Ok(IdempotencyClaim::Deduplicated);
                }
                // Leader failed or was cancelled — retry claiming ownership cleanly.
            }
        }
    }

    fn release_pending_idempotency(&self, bot_id: &BotId, key: Option<&str>) {
        if let Some(key) = key {
            let removed = self
                .pending_idempotency
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&(bot_id.clone(), key.to_owned()));
            if let Some(IdempotencyState::InFlight(tx)) = removed {
                let _ = tx.send(Some(false));
            }
        }
    }

    fn release_pending_idempotency_for_bot(&self, bot_id: &BotId) {
        let mut to_fail = Vec::new();
        {
            let mut map = self
                .pending_idempotency
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.retain(|(id, _), state| {
                if id == bot_id {
                    if let IdempotencyState::InFlight(tx) = state {
                        to_fail.push(tx.clone());
                    }
                    false
                } else {
                    true
                }
            });
        }
        for tx in to_fail {
            let _ = tx.send(Some(false));
        }
    }

    fn validate_sender(
        &self,
        sender: &BotSender,
        target_bot: &BotId,
    ) -> Result<(String, Source, u8)> {
        match sender {
            BotSender::Agent(Caller::Foreground) => {
                let src = Source::new(SourceId::new("foreground")?, "foreground");
                Ok(("[from: foreground]".to_owned(), src, 0))
            }
            BotSender::Agent(Caller::Bot { id, name, hop }) => {
                if id == target_bot {
                    return Err(KernelError::InvalidArgument(format!(
                        "bot '{id}' cannot talk to itself"
                    )));
                }
                let next_hop = hop.saturating_add(1);
                let max_hops = self.live_config.snapshot().bot_max_hops;
                if next_hop > max_hops {
                    return Err(KernelError::BotHopLimitExceeded { max_hops });
                }
                let mut src = Source::new(SourceId::new(format!("bot:{id}"))?, "bot");
                src.meta.insert("bot_name".to_owned(), json!(name));
                Ok((format!("[from: bot:{id} ({name})]"), src, next_hop))
            }
            BotSender::Control(source) | BotSender::Extension(source) => {
                Ok((format_source_header(source), source.clone(), 0))
            }
        }
    }

    async fn activate_or_enqueue(
        self: &Arc<Self>,
        bot_id: &BotId,
        mut envelope: Envelope,
        idem_guard: &mut PendingIdempotencyGuard<'_>,
    ) -> Result<()> {
        enum EnqueueStep {
            Delivered(Option<watch::Sender<Option<bool>>>),
            Wait(watch::Receiver<bool>, Envelope),
            Activate(Envelope),
        }

        loop {
            if self.shutdown.is_cancelled() {
                return Err(KernelError::ShuttingDown);
            }
            let step = {
                let mut active = self
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match active.get(bot_id) {
                    Some(BotSlot::Active(handle)) => {
                        if handle.closing.load(Ordering::Acquire) {
                            return Err(KernelError::BotClosed(bot_id.clone()));
                        }
                        // Transition `InFlight -> Accepted` strictly BEFORE pushing into `inbox`
                        // so a fast worker cannot commit + release the key while still `InFlight`,
                        // and `close()` cannot interleave ahead of delivery.
                        let staged = idem_guard.stage_accepted();
                        if let Err(err) = handle.inbox.deliver(envelope) {
                            if let Some(entry) = staged {
                                self.pending_idempotency
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .remove(&entry.key);
                                let _ = entry.outcome_tx.send(Some(false));
                            }
                            return Err(err);
                        }
                        EnqueueStep::Delivered(staged.map(|entry| entry.outcome_tx))
                    }
                    Some(BotSlot::Activating { done, .. } | BotSlot::Compacting { done, .. }) => {
                        EnqueueStep::Wait(done.subscribe(), envelope)
                    }
                    None => {
                        let (done_tx, _done_rx) = watch::channel(false);
                        active.insert(
                            bot_id.clone(),
                            BotSlot::Activating {
                                done: done_tx,
                                closing: Arc::new(AtomicBool::new(false)),
                                stop_requested: Arc::new(AtomicBool::new(false)),
                            },
                        );
                        EnqueueStep::Activate(envelope)
                    }
                }
            };
            match step {
                EnqueueStep::Delivered(outcome_tx) => {
                    if let Some(tx) = outcome_tx {
                        let _ = tx.send(Some(true));
                    }
                    return Ok(());
                }
                EnqueueStep::Wait(mut rx, env) => {
                    envelope = env;
                    let _ = rx.wait_for(|&finished| finished).await;
                }
                EnqueueStep::Activate(env) => {
                    // We own `BotSlot::Activating`. Any error or cancellation removes the slot and
                    // wakes waiting callers via `done.send_replace(true)` without exposing an
                    // unspawned inbox.
                    return self.complete_bot_activation(bot_id, env, idem_guard).await;
                }
            }
        }
    }

    async fn rollback_failed_activation(&self, bot_id: &BotId, target_status: BotStatus) {
        if target_status == BotStatus::Running {
            return;
        }
        let now = self.clock.now_ms();
        match self
            .bots
            .update_status(bot_id, target_status, None, now)
            .await
        {
            Ok(()) => {
                let _ = self.refresh_roster().await;
            }
            Err(KernelError::BotClosed(_)) => {}
            Err(err) => {
                tracing::warn!(
                    bot_id = %bot_id,
                    status = ?target_status,
                    error = %err,
                    "failed to roll back bot status after aborted activation"
                );
            }
        }
    }

    /// Atomically verifies lifecycle flags under `active`, promotes `InFlight -> Accepted`,
    /// and publishes `BotSlot::Active` with zero `.await` gap before spawning the worker.
    fn publish_active_bot_slot(
        &self,
        bot_id: &BotId,
        handle: ActiveBotHandle,
        idem_guard: &mut PendingIdempotencyGuard<'_>,
    ) -> ActivationPublish {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match active.get(bot_id) {
            Some(BotSlot::Activating {
                closing: act_closing,
                stop_requested,
                ..
            }) => {
                if act_closing.load(Ordering::Acquire) {
                    ActivationPublish::Closed
                } else if self.shutdown.is_cancelled() {
                    ActivationPublish::ShuttingDown
                } else if stop_requested.load(Ordering::Acquire) {
                    ActivationPublish::Stopped
                } else {
                    let Some(BotSlot::Activating { done, .. }) = active.remove(bot_id) else {
                        unreachable!("verified BotSlot::Activating under active lock");
                    };
                    let outcome_tx = idem_guard.stage_accepted().map(|entry| entry.outcome_tx);
                    active.insert(bot_id.clone(), BotSlot::Active(handle));
                    self.metrics.set_active_bots(count_active_handles(&active));
                    ActivationPublish::Published {
                        done_tx: done,
                        outcome_tx,
                    }
                }
            }
            _ => ActivationPublish::Closed,
        }
    }

    async fn complete_bot_activation(
        self: &Arc<Self>,
        bot_id: &BotId,
        envelope: Envelope,
        idem_guard: &mut PendingIdempotencyGuard<'_>,
    ) -> Result<()> {
        let mut activation_guard = ActivatingBotGuard::new(Arc::clone(self), bot_id.clone());

        let record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        if record.status.is_closed() {
            return Err(KernelError::BotClosed(bot_id.clone()));
        }
        let prev_status = record.status;
        self.note_jobs.cancel(bot_id);
        let now = self.clock.now_ms();
        self.bots
            .update_status(bot_id, BotStatus::Running, None, now)
            .await?;
        if let Err(err) = self.refresh_roster().await {
            self.rollback_failed_activation(bot_id, prev_status).await;
            return Err(err);
        }

        let inbox_capacity = self.live_config.snapshot().bot_inbox_capacity;
        let inbox = Arc::new(PriorityInbox::new(inbox_capacity));
        if let Err(err) = inbox.deliver(envelope) {
            self.rollback_failed_activation(bot_id, prev_status).await;
            return Err(err);
        }
        let close_cancel = self.shutdown.child();
        let turn_abort = close_cancel.child();
        let closing = Arc::new(AtomicBool::new(false));
        let publish = self.publish_active_bot_slot(
            bot_id,
            ActiveBotHandle {
                inbox: Arc::clone(&inbox),
                close_cancel: close_cancel.clone(),
                turn_abort: turn_abort.clone(),
                closing: Arc::clone(&closing),
            },
            idem_guard,
        );

        let (done_tx, outcome_tx) = match publish {
            ActivationPublish::Published {
                done_tx,
                outcome_tx,
            } => (done_tx, outcome_tx),
            ActivationPublish::Closed => return Err(KernelError::BotClosed(bot_id.clone())),
            ActivationPublish::ShuttingDown => {
                self.rollback_failed_activation(bot_id, prev_status).await;
                return Err(KernelError::ShuttingDown);
            }
            ActivationPublish::Stopped => {
                let now = self.clock.now_ms();
                if self
                    .bots
                    .update_status(bot_id, BotStatus::Cancelled, None, now)
                    .await
                    .is_ok()
                {
                    let _ = self.refresh_roster().await;
                    self.publish_bot_status(&record, BotStatus::Cancelled, None);
                }
                return Err(KernelError::Cancelled);
            }
        };
        activation_guard.disarm();

        let pool = Arc::clone(self);
        let worker_bot_id = bot_id.clone();
        {
            let mut tasks = self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reap_finished_tasks(&mut tasks);
            tasks.spawn(async move {
                pool.run_bot_worker(worker_bot_id, inbox, close_cancel, turn_abort, closing)
                    .await;
            });
        }
        let _ = done_tx.send(true);
        if let Some(tx) = outcome_tx {
            let _ = tx.send(Some(true));
        }
        Ok(())
    }

    /// Registers an out-of-turn external capability call for `bot_id`, linking it to `stop`,
    /// `close`, and pool shutdown cancellation without TOCTOU races.
    pub(crate) async fn register_external_call(&self, bot_id: &BotId) -> Result<ExternalCallGuard> {
        if self.shutdown.is_cancelled() {
            return Err(KernelError::ShuttingDown);
        }
        let guard = {
            let mut slots = self
                .external_call_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let slot = slots.entry(bot_id.clone()).or_insert_with(|| {
                let generation = self.next_external_gen.fetch_add(1, Ordering::Relaxed);
                ExternalCallSlot {
                    generation,
                    cancel: self.shutdown.child(),
                    active_calls: 0,
                }
            });
            slot.active_calls = slot.active_calls.saturating_add(1);
            ExternalCallGuard {
                slots: Arc::clone(&self.external_call_cancels),
                bot_id: bot_id.clone(),
                generation: slot.generation,
                cancel: slot.cancel.child(),
            }
        };

        let is_closing = {
            let active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match active.get(bot_id) {
                Some(BotSlot::Active(h)) => h.closing.load(Ordering::Acquire),
                Some(BotSlot::Activating { closing, .. } | BotSlot::Compacting { closing, .. }) => {
                    closing.load(Ordering::Acquire)
                }
                None => false,
            }
        };
        if is_closing {
            return Err(KernelError::BotClosed(bot_id.clone()));
        }

        let record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        if record.status.is_closed() {
            return Err(KernelError::BotClosed(bot_id.clone()));
        }
        if record.status == BotStatus::Cancelled || guard.cancel_token().is_cancelled() {
            return Err(KernelError::Cancelled);
        }
        Ok(guard)
    }

    fn cancel_external_calls(&self, bot_id: &BotId) -> bool {
        let removed = self
            .external_call_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bot_id);
        if let Some(slot) = removed {
            slot.cancel.cancel();
            slot.active_calls > 0
        } else {
            false
        }
    }

    /// Cancels the active turn of `bot_id` (`AbortTurn`), leaving the Bot in `Cancelled` state.
    pub async fn stop(&self, bot_id: &BotId) -> Result<bool> {
        let record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        if record.status.is_closed() {
            return Err(KernelError::BotClosed(bot_id.clone()));
        }

        self.note_jobs.cancel(bot_id);
        let cancelled_external = self.cancel_external_calls(bot_id);

        // Cancel `turn_abort` and drain pre-stop envelopes atomically under `active` lock so
        // work queued before `stop` never restarts the worker, while any `talk` arriving after
        // `stop` unlocks still wakes the worker on a freshly minted `turn_abort`.
        let (stopped, stopped_activating) = {
            let active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match active.get(bot_id) {
                Some(BotSlot::Active(h)) => {
                    h.turn_abort.cancel();
                    (Some(h.inbox.drain_ready()), false)
                }
                Some(BotSlot::Activating { stop_requested, .. }) => {
                    stop_requested.store(true, Ordering::Release);
                    (None, true)
                }
                Some(BotSlot::Compacting { .. }) | None => (None, false),
            }
        };
        if let Some(aborted_envelopes) = stopped {
            self.persist_unexecuted_envelopes(bot_id, aborted_envelopes)
                .await;
            Ok(true)
        } else {
            Ok(stopped_activating || cancelled_external)
        }
    }

    /// Soft-archives `bot_id` as `Closed`, aborting any active run and evicting it from the 64-slot roster.
    pub async fn close(&self, bot_id: &BotId) -> Result<BotRecord> {
        let existing = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        let was_closed = existing.status.is_closed();

        let token = {
            let active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match active.get(bot_id) {
                Some(BotSlot::Active(h)) => {
                    h.closing.store(true, Ordering::Release);
                    Some(h.close_cancel.clone())
                }
                Some(BotSlot::Activating { closing, .. }) => {
                    closing.store(true, Ordering::Release);
                    None
                }
                Some(BotSlot::Compacting {
                    closing, cancel, ..
                }) => {
                    closing.store(true, Ordering::Release);
                    Some(cancel.clone())
                }
                None => None,
            }
        };
        if let Some(cancel) = token {
            cancel.cancel();
        }
        self.note_jobs.cancel(bot_id);
        self.compaction_jobs.cancel(bot_id);
        self.cancel_external_calls(bot_id);
        self.release_pending_idempotency_for_bot(bot_id);
        self.media_watermarks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bot_id);

        let now = self.clock.now_ms();
        self.bots
            .update_status(bot_id, BotStatus::Closed, None, now)
            .await?;
        self.refresh_roster().await?;
        let closed = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        if !was_closed {
            self.publish_bot_status(&closed, BotStatus::Closed, None);
        }
        tracing::info!(bot_id = %bot_id, "bot closed");
        Ok(closed)
    }

    /// Converges all stale `Running` records left behind by a prior unclean shutdown across
    /// every keyset page and warms the roster cache.
    pub async fn recover(&self) -> Result<Vec<BotRecord>> {
        let mut recovered = Vec::new();
        let mut cursor = None;
        loop {
            let stale_page = self
                .bots
                .query(&BotQuery {
                    status: Some(BotStatus::Running),
                    cursor,
                    limit: 512,
                    ..BotQuery::default()
                })
                .await?;
            for summary in stale_page.items {
                if let Some(mut rec) = self.bots.get(&summary.id).await?
                    && rec.status == BotStatus::Running
                {
                    let now = self.clock.now_ms();
                    self.bots
                        .update_status(
                            &rec.id,
                            BotStatus::Failed,
                            Some(RESTART_INTERRUPTED_NOTE),
                            now,
                        )
                        .await?;
                    rec.status = BotStatus::Failed;
                    rec.status_note = Some(RESTART_INTERRUPTED_NOTE.to_owned());
                    rec.updated_at = rec.updated_at.max(now);
                    self.notify_foreground_failure(&rec.id, &rec.name, RESTART_INTERRUPTED_NOTE);
                    recovered.push(rec);
                }
            }
            match stale_page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        self.refresh_roster().await?;
        Ok(recovered)
    }

    /// Awaits completion of all currently spawned post-turn background jobs (`status_note`
    /// distillation and turn-end history compaction) without cancelling them.
    pub async fn flush_background(&self) {
        loop {
            let mut set = {
                let mut guard = self
                    .background_tasks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.is_empty() {
                    break;
                }
                std::mem::take(&mut *guard)
            };
            while set.join_next().await.is_some() {}
        }
    }

    /// Cancels and awaits all running Bot tasks and post-turn background jobs during graceful shutdown.
    pub async fn drain(&self) {
        {
            let slots: Vec<ExternalCallSlot> = self
                .external_call_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain()
                .map(|(_, slot)| slot)
                .collect();
            for slot in slots {
                slot.cancel.cancel();
            }
        }
        {
            let active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slot in active.values() {
                match slot {
                    BotSlot::Active(handle) => handle.turn_abort.cancel(),
                    BotSlot::Compacting { cancel, .. } => cancel.cancel(),
                    BotSlot::Activating { .. } => {}
                }
            }
        }
        self.note_jobs.cancel_all();
        self.compaction_jobs.cancel_all();
        let mut set = {
            let mut guard = self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        while set.join_next().await.is_some() {}
        self.note_jobs.cancel_all();
        self.compaction_jobs.cancel_all();
        self.flush_background().await;
    }

    pub(crate) async fn refresh_roster(&self) -> Result<()> {
        let _guard = self.roster_refresh_lock.lock().await;
        let roster_size = self.live_config.snapshot().bot_roster_size;
        let list = self.bots.list_roster(roster_size).await?;
        let mut guard = self
            .roster_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Arc::from(list);
        Ok(())
    }

    fn notify_foreground_failure(&self, bot_id: &BotId, name: &str, error_msg: &str) {
        tracing::warn!(bot_id = %bot_id, name = %name, error = %error_msg, "bot run failed");
        let Ok(source_id) = SourceId::new("kernel") else {
            return;
        };
        let source = Source::new(source_id, "kernel");
        let text = format!("[from: kernel]\nBot {bot_id} ({name}) failed: {error_msg}");
        let _ = self.foreground_inbox.deliver(Envelope {
            source: Some(source),
            parts: vec![Part::text(text)],
            priority: Priority::High,
            channel_event_id: None,
            idempotency_key: None,
            hop: 0,
        });
    }

    async fn run_bot_worker(
        self: Arc<Self>,
        bot_id: BotId,
        inbox: Arc<PriorityInbox>,
        close_cancel: CancelToken,
        mut turn_abort: CancelToken,
        closing: Arc<AtomicBool>,
    ) {
        let mut worker_guard = ActiveBotGuard::new(Arc::clone(&self), bot_id.clone());
        loop {
            let turn_id = self.next_turn_seq.fetch_add(1, Ordering::Relaxed);
            let exec_res = self
                .execute_single_bot_run(&bot_id, &inbox, turn_id, &turn_abort, &closing)
                .await;

            let post_run = self
                .finalize_bot_run(&bot_id, turn_id, &closing, exec_res)
                .await;

            // Atomically either restart on a freshly minted `turn_abort` when new `talk` mail
            // arrived, or retire the worker and persist any shutdown-interrupted envelopes.
            // Spawn detached post-turn background jobs BEFORE releasing the active slot so any
            // observer waiting for `active_count() == 0` (including `flush_background()` and new
            // `talk` cancellations) sees those jobs already registered.
            let (should_restart, shutdown_leftover) = {
                let mut active = self
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let restart = !closing.load(Ordering::Acquire)
                    && !self.shutdown.is_cancelled()
                    && !inbox.is_empty();
                self.spawn_post_run_background(&bot_id, post_run, restart, &closing);
                if restart {
                    let next_abort = close_cancel.child();
                    if let Some(BotSlot::Active(handle)) = active.get_mut(&bot_id) {
                        handle.turn_abort = next_abort.clone();
                    }
                    turn_abort = next_abort;
                    (true, Vec::new())
                } else {
                    active.remove(&bot_id);
                    self.metrics.set_active_bots(count_active_handles(&active));
                    worker_guard.disarm();
                    let leftover = if closing.load(Ordering::Acquire) {
                        Vec::new()
                    } else {
                        inbox.drain_ready()
                    };
                    (false, leftover)
                }
            };

            if !shutdown_leftover.is_empty() {
                self.persist_unexecuted_envelopes(&bot_id, shutdown_leftover)
                    .await;
            }
            if let Err(err) = self.refresh_roster().await {
                tracing::warn!(bot_id = %bot_id, error = %err, "failed to refresh bot roster after run");
            }
            if !should_restart {
                break;
            }
        }
    }

    async fn activate_runnable_bot(&self, bot_id: &BotId) -> Result<Option<BotRecord>> {
        self.note_jobs.cancel(bot_id);
        let mut record = self
            .bots
            .get(bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
        if record.status.is_closed() {
            return Ok(None);
        }
        let now = self.clock.now_ms();
        match self
            .bots
            .update_status(bot_id, BotStatus::Running, None, now)
            .await
        {
            Ok(()) => {}
            Err(KernelError::BotClosed(_)) => return Ok(None),
            Err(err) => return Err(err),
        }
        record.status = BotStatus::Running;
        record.updated_at = record.updated_at.max(now);
        Ok(Some(record))
    }

    async fn execute_single_bot_run(
        &self,
        bot_id: &BotId,
        inbox: &PriorityInbox,
        turn_id: u64,
        turn_abort: &CancelToken,
        closing: &AtomicBool,
    ) -> Result<BotRunReport> {
        let Some(_permit) = turn_abort
            .run_until_cancelled(self.semaphore.acquire())
            .await
        else {
            return Ok(BotRunReport::aborted());
        };

        if closing.load(Ordering::Acquire) {
            return Ok(BotRunReport::aborted());
        }

        let Some(record) = self.activate_runnable_bot(bot_id).await? else {
            return Ok(BotRunReport::aborted());
        };

        let initial_envelopes = inbox.drain_ready();
        if initial_envelopes.is_empty() {
            return Ok(BotRunReport::aborted());
        }

        let cfg = self.live_config.snapshot();
        let (slot_model, slot_effort) = cfg.resolve_slot(ModelSlot::Bot);
        let effective_model = record
            .model
            .clone()
            .unwrap_or_else(|| slot_model.to_owned());
        let effective_effort = record.reasoning_effort.or(slot_effort);
        let model_spec = self
            .oracle
            .model(&effective_model)
            .unwrap_or_else(|| ModelSpec::fallback(&effective_model));
        let mut host = BotTurnHost::new(
            self,
            Arc::clone(&cfg),
            turn_id,
            record,
            effective_model.clone(),
            model_spec.max_context_tokens,
            turn_abort.clone(),
        );

        let initial_events = host.persist_envelopes(initial_envelopes).await?;
        if initial_events.is_empty() {
            return Ok(BotRunReport::aborted());
        }
        host.turn_start_id = initial_events.first().map_or(u64::MAX, |e| e.id);
        host.turn_user_events = initial_events;
        let surface =
            TurnSurface::for_bot(&host.record.policy, &self.capabilities, &self.skills, &cfg);
        let mut ctx = self
            .prepare_bot_context(bot_id, &mut host, &cfg, &model_spec, &surface, turn_abort)
            .await?;

        let bot_policy = host.record.policy.clone();
        let bot_labels = Arc::clone(&host.bot_labels);
        let deps = TurnDeps {
            model: &effective_model,
            reasoning_effort: effective_effort,
            capability_specs: &surface.capabilities,
            bot_policy: Some(&bot_policy),
            bot_labels: Some(&bot_labels),
            budget: cfg.bot_default_budget.clone(),
            capability_idle_timeout: cfg.capability_idle_timeout,
            stuck_warn_threshold: cfg.stuck_warn_threshold,
            stuck_abort_threshold: cfg.stuck_abort_threshold,
            max_inline_bytes: cfg.max_inline_result_bytes,
            infer: &self.infer,
            registry: &self.capabilities,
            hooks: &self.hooks,
            blobs: &self.blobs,
            telemetry: &self.telemetry,
            clock: &self.clock,
            metrics: &self.metrics,
        };

        self.publish_bot_status(&host.record, BotStatus::Running, None);
        let outcome = run_turn(&deps, &mut host, inbox, &mut ctx, turn_abort).await?;
        let compaction_hint = (host.last_used_tokens > 0).then_some(BotCompactionHint {
            model: effective_model,
            max_context_tokens: host.max_context_tokens,
            last_used_tokens: host.last_used_tokens,
        });
        Ok(BotRunReport {
            outcome,
            compaction_hint,
        })
    }

    async fn prepare_bot_context(
        &self,
        bot_id: &BotId,
        host: &mut BotTurnHost<'_>,
        cfg: &LiveConfigSnapshot,
        model_spec: &ModelSpec,
        surface: &TurnSurface,
        turn_abort: &CancelToken,
    ) -> Result<crate::oracle::Context> {
        let (ctx, next_media_watermark) = build_bot_context(BotContextBuild {
            record: &host.record,
            bot_labels: &host.bot_labels,
            actor: host.actor(),
            model: model_spec,
            surface,
            hooks: self.hooks.as_ref(),
            max_dynamic_bytes: cfg.max_dynamic_hook_bytes,
            media_pruned_through_id: self.media_watermark(bot_id),
            media_cache_ttl_ms: i64::try_from(cfg.media_cache_ttl.as_millis()).unwrap_or(i64::MAX),
            media_keep_recent_turns: cfg.media_keep_recent_turns,
            turn_id: host.turn_id,
            turn_start_id: host.turn_start_id,
            initial_events: &host.turn_user_events,
            now_ms: self.clock.now_ms(),
            cancel: turn_abort,
            events: self.events.as_ref(),
            blobs: self.blobs.as_ref(),
            telemetry: self.telemetry.as_ref(),
            clock: self.clock.as_ref(),
        })
        .await?;
        self.record_media_watermark(bot_id, next_media_watermark);
        host.media_pruned_through_id = next_media_watermark;
        Ok(ctx)
    }

    fn media_watermark(&self, bot_id: &BotId) -> u64 {
        self.media_watermarks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(bot_id)
            .copied()
            .unwrap_or(0)
    }

    fn record_media_watermark(&self, bot_id: &BotId, watermark: u64) {
        if watermark == 0 {
            return;
        }
        let mut map = self
            .media_watermarks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = map.entry(bot_id.clone()).or_insert(0);
        *entry = (*entry).max(watermark);
    }

    async fn persist_unexecuted_envelopes(&self, bot_id: &BotId, envelopes: Vec<Envelope>) {
        if envelopes.is_empty() {
            return;
        }
        let mut latest_anchor = None;
        let mut pending = UnpersistedEnvelopesGuard::new(self, bot_id, envelopes);
        while let Some(env) = pending.pop_front() {
            let kind = EventKind::User {
                parts: env.parts.clone(),
            };
            let draft = NewEvent::bot(bot_id.clone(), env.source, kind, false)
                .with_idempotency_key(env.idempotency_key.clone());
            let appended =
                append_pinned_event(self.events.as_ref(), self.blobs.as_ref(), draft).await;
            self.release_pending_idempotency(bot_id, env.idempotency_key.as_deref());
            if let Ok(AppendOutcome::Created(ev)) = appended {
                latest_anchor = Some(BotAnchor {
                    event_id: ev.id,
                    parts: env.parts,
                });
            }
        }
        if let Some(anchor) = latest_anchor {
            let _ = self
                .bots
                .update_anchor(bot_id, &anchor, self.clock.now_ms())
                .await;
        }
    }

    fn initial_status_note(
        &self,
        event: &Event,
        allow_async_refinement: bool,
    ) -> (Option<String>, Option<PendingNoteRefinement>) {
        let max_bytes = self.live_config.snapshot().bot_max_status_note_bytes;
        if max_bytes == 0 {
            return (None, None);
        }
        let Some(text) = extract_event_text(event) else {
            return (None, None);
        };
        if text.len() <= max_bytes {
            return (Some(text), None);
        }
        let fallback_note = crate::text::truncate_utf8(&text, max_bytes, "...");
        let pending = allow_async_refinement.then(|| PendingNoteRefinement {
            full_text: text,
            fallback_note: fallback_note.clone(),
            max_bytes,
        });
        (Some(fallback_note), pending)
    }

    fn spawn_post_run_background(
        self: &Arc<Self>,
        bot_id: &BotId,
        work: PostRunBackgroundWork,
        should_restart: bool,
        closing: &AtomicBool,
    ) {
        if closing.load(Ordering::Acquire) || self.shutdown.is_cancelled() {
            return;
        }
        if !should_restart && let Some(refinement) = work.note_refinement {
            self.spawn_status_note_refinement(bot_id, refinement);
        }
        if let Some(hint) = work.compaction_hint {
            self.maybe_spawn_background_compaction(bot_id, hint);
        }
    }

    fn spawn_status_note_refinement(
        self: &Arc<Self>,
        bot_id: &BotId,
        refinement: PendingNoteRefinement,
    ) {
        let cfg = self.live_config.snapshot();
        let (utility_model, utility_effort) = cfg.resolve_slot(ModelSlot::Utility);
        let utility_model = utility_model.to_owned();
        let (cancel, guard) = self.note_jobs.replace(bot_id, &self.shutdown);
        let pool = Arc::clone(self);
        let bot_id = bot_id.clone();

        let mut tasks = self
            .background_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reap_finished_tasks(&mut tasks);
        tasks.spawn(async move {
            let _guard = guard;
            let caller = format!("kernel:bot_status_note:{bot_id}");
            let excerpt = crate::text::excerpt_head_tail(
                &refinement.full_text,
                MAX_STATUS_NOTE_INPUT_BYTES,
                STATUS_NOTE_EXCERPT_MARKER,
            );
            let mut req = GenerateRequest::prompt(
                &caller,
                &utility_model,
                BOT_STATUS_NOTE_SYSTEM_PROMPT,
                excerpt,
            )
            .with_temperature(0.0);
            if let Some(effort) = utility_effort {
                req = req.with_reasoning_effort(effort);
            }

            let refined = match pool.infer.generate_text(req, &cancel).await {
                Ok(summary) => {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let compact = crate::text::collapse_whitespace(&summary);
                    if compact.is_empty() {
                        pool.record_status_note_fallback(
                            &bot_id,
                            &utility_model,
                            "empty_summary",
                            None,
                        );
                        return;
                    }
                    crate::text::truncate_utf8(&compact, refinement.max_bytes, "...")
                }
                Err(KernelError::Cancelled) => return,
                Err(err) => {
                    pool.record_status_note_fallback(
                        &bot_id,
                        &utility_model,
                        err.code(),
                        Some(&err.to_string()),
                    );
                    return;
                }
            };

            if cancel.is_cancelled() || refined == refinement.fallback_note {
                return;
            }

            match pool
                .bots
                .update_status_note(
                    &bot_id,
                    BotStatus::Idle,
                    &refinement.fallback_note,
                    &refined,
                )
                .await
            {
                Ok(true) => {
                    if let Err(err) = pool.refresh_roster().await {
                        tracing::warn!(
                            bot_id = %bot_id,
                            error = %err,
                            "failed to refresh bot roster after async status_note refinement"
                        );
                    }
                    match pool.bots.get(&bot_id).await {
                        Ok(Some(updated)) => pool.publish_bot_updated(&updated),
                        Ok(None) => {}
                        Err(err) => tracing::warn!(
                            bot_id = %bot_id,
                            error = %err,
                            "failed to reload bot record after async status_note refinement"
                        ),
                    }
                }
                Ok(false) => {}
                Err(err) => tracing::warn!(
                    bot_id = %bot_id,
                    error = %err,
                    "failed to persist async refined status_note"
                ),
            }
        });
    }

    fn maybe_spawn_background_compaction(
        self: &Arc<Self>,
        bot_id: &BotId,
        hint: BotCompactionHint,
    ) {
        let cfg = self.live_config.snapshot();
        if !exceeds_compaction_watermark(
            hint.last_used_tokens,
            hint.max_context_tokens,
            cfg.bot_compaction_watermark_pct,
        ) {
            return;
        }
        let Some((cancel, guard)) = self.compaction_jobs.try_start(bot_id, &self.shutdown) else {
            return;
        };
        let min_recent_steps = cfg.bot_min_recent_steps;
        let watermark_pct = cfg.bot_compaction_watermark_pct;
        let pool = Arc::clone(self);
        let bot_id = bot_id.clone();

        let mut tasks = self
            .background_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reap_finished_tasks(&mut tasks);
        tasks.spawn(async move {
            let _guard = guard;
            let mut record = match pool.bots.get(&bot_id).await {
                Ok(Some(rec)) => rec,
                Ok(None) => return,
                Err(err) => {
                    tracing::warn!(
                        bot_id = %bot_id,
                        error = %err,
                        "failed to load bot record for post-turn compaction"
                    );
                    return;
                }
            };
            if record.status.is_closed() || cancel.is_cancelled() {
                return;
            }
            let deps = BotTurnHost::build_compaction_deps(
                pool.as_ref(),
                &hint.model,
                hint.max_context_tokens,
                watermark_pct,
                min_recent_steps,
            );
            match compact_bot_now(deps, &mut record, &cancel).await {
                Ok(_) | Err(KernelError::Cancelled) => {}
                Err(err) => {
                    pool.telemetry.record(TelemetryEntry::Trace {
                        kind: "bot.compaction_error".to_owned(),
                        payload: json!({
                            "bot_id": bot_id,
                            "code": err.code(),
                            "message": err.to_string(),
                        }),
                        created_at: pool.clock.now_ms(),
                    });
                    tracing::warn!(
                        bot_id = %bot_id,
                        error = %err,
                        "post-turn async bot compaction failed; keeping committed turn intact"
                    );
                }
            }
        });
    }

    fn record_status_note_fallback(
        &self,
        bot_id: &BotId,
        model: &str,
        reason: &str,
        message: Option<&str>,
    ) {
        self.telemetry.record(TelemetryEntry::Trace {
            kind: "bot.status_note_fallback".to_owned(),
            payload: json!({
                "bot_id": bot_id,
                "model": model,
                "reason": reason,
                "message": message,
            }),
            created_at: self.clock.now_ms(),
        });
    }

    fn publish_bot_updated(&self, record: &BotRecord) {
        self.signals.publish_fact_with(|| Signal::BotUpdated {
            bot: Box::new(BotSummary::from(record)),
        });
    }

    fn publish_bot_status(&self, record: &BotRecord, status: BotStatus, note: Option<&str>) {
        self.signals.publish_fact_with(|| Signal::BotStatusChanged {
            bot_id: record.id.clone(),
            name: record.name.clone(),
            status,
            status_note: note.map(str::to_owned),
        });
    }

    fn bot_actor(record: &BotRecord) -> Actor {
        Actor::Bot {
            id: record.id.clone(),
            name: record.name.clone(),
            role: Some(record.role.clone()),
            hop: 0,
        }
    }

    fn publish_bot_stream(
        &self,
        record: &BotRecord,
        turn_id: u64,
        build: impl FnOnce() -> StreamFrame,
    ) {
        self.signals.publish_stream_with(|| Signal::Stream {
            actor: Self::bot_actor(record),
            turn_id,
            frame: build(),
        });
    }

    fn publish_bot_turn_finished(
        &self,
        record: &BotRecord,
        turn_id: u64,
        aborted: bool,
        final_event_id: Option<u64>,
    ) {
        self.signals.publish_fact_with(|| Signal::TurnFinished {
            actor: Self::bot_actor(record),
            turn_id,
            aborted,
            final_event_id,
        });
    }

    async fn finalize_bot_run(
        &self,
        bot_id: &BotId,
        turn_id: u64,
        closing: &AtomicBool,
        report: Result<BotRunReport>,
    ) -> PostRunBackgroundWork {
        let record = match self.bots.get(bot_id).await {
            Ok(Some(rec)) => rec,
            Ok(None) => return PostRunBackgroundWork::default(),
            Err(err) => {
                tracing::warn!(bot_id = %bot_id, error = %err, "failed to load bot record during finalization");
                return PostRunBackgroundWork::default();
            }
        };

        if closing.load(Ordering::Acquire) || record.status.is_closed() {
            if let Err(err) = self
                .bots
                .update_status(bot_id, BotStatus::Closed, None, self.clock.now_ms())
                .await
            {
                tracing::warn!(bot_id = %bot_id, error = %err, "failed to persist closed bot status");
            }
            self.publish_bot_stream(&record, turn_id, || StreamFrame::End { event_id: None });
            self.publish_bot_turn_finished(&record, turn_id, true, None);
            self.metrics.inc_cancelled_bot_runs();
            return PostRunBackgroundWork::default();
        }

        match report {
            Ok(BotRunReport {
                outcome: TurnOutcome::Completed { final_event },
                compaction_hint,
            }) => {
                self.finalize_completed_bot_run(
                    &record,
                    turn_id,
                    final_event.as_ref(),
                    compaction_hint,
                )
                .await
            }
            Ok(BotRunReport {
                outcome: aborted @ (TurnOutcome::Aborted { .. } | TurnOutcome::NeedsRebase),
                ..
            }) => {
                let partial_event = match aborted {
                    TurnOutcome::Aborted { partial_event } => partial_event,
                    TurnOutcome::NeedsRebase | TurnOutcome::Completed { .. } => None,
                };
                self.finalize_aborted_bot_run(&record, turn_id, partial_event.as_ref())
                    .await;
                PostRunBackgroundWork::default()
            }
            Err(err) => {
                self.finalize_failed_bot_run(&record, turn_id, &err).await;
                PostRunBackgroundWork::default()
            }
        }
    }

    async fn finalize_completed_bot_run(
        &self,
        record: &BotRecord,
        turn_id: u64,
        final_event: Option<&Event>,
        compaction_hint: Option<BotCompactionHint>,
    ) -> PostRunBackgroundWork {
        let final_id = final_event.map(|ev| ev.id);
        let (note, pending_refinement) = match final_event {
            Some(ev) => self.initial_status_note(ev, true),
            None => (None, None),
        };
        let res = self
            .bots
            .update_status(
                &record.id,
                BotStatus::Idle,
                note.as_deref(),
                self.clock.now_ms(),
            )
            .await;
        let transitioned_idle = match res {
            Ok(()) => {
                self.publish_bot_status(record, BotStatus::Idle, note.as_deref());
                self.metrics.inc_completed_bot_runs();
                true
            }
            Err(KernelError::BotClosed(_)) => {
                self.metrics.inc_cancelled_bot_runs();
                false
            }
            Err(err) => {
                tracing::warn!(bot_id = %record.id, error = %err, "failed to transition completed bot to idle");
                self.metrics.inc_completed_bot_runs();
                false
            }
        };
        self.publish_bot_stream(record, turn_id, || StreamFrame::End { event_id: final_id });
        self.publish_bot_turn_finished(record, turn_id, false, final_id);
        if transitioned_idle {
            PostRunBackgroundWork {
                note_refinement: pending_refinement,
                compaction_hint,
            }
        } else {
            PostRunBackgroundWork::default()
        }
    }

    async fn finalize_aborted_bot_run(
        &self,
        record: &BotRecord,
        turn_id: u64,
        partial_event: Option<&Event>,
    ) {
        let final_id = partial_event.map(|ev| ev.id);
        let (note, _) = match partial_event {
            Some(ev) => self.initial_status_note(ev, false),
            None => (None, None),
        };
        let status_res = self
            .bots
            .update_status(
                &record.id,
                BotStatus::Cancelled,
                note.as_deref(),
                self.clock.now_ms(),
            )
            .await;
        self.publish_bot_stream(record, turn_id, || StreamFrame::End { event_id: final_id });
        match status_res {
            Ok(()) => {
                self.publish_bot_status(record, BotStatus::Cancelled, note.as_deref());
            }
            Err(KernelError::BotClosed(_)) => {}
            Err(err) => {
                tracing::warn!(bot_id = %record.id, error = %err, "failed to transition aborted bot to cancelled");
            }
        }
        self.publish_bot_turn_finished(record, turn_id, true, final_id);
        self.metrics.inc_cancelled_bot_runs();
    }

    async fn finalize_failed_bot_run(&self, record: &BotRecord, turn_id: u64, err: &KernelError) {
        let msg = err.to_string();
        let max_bytes = self.live_config.snapshot().bot_max_status_note_bytes;
        let note = (max_bytes > 0).then(|| crate::text::truncate_utf8(&msg, max_bytes, "..."));
        let res = self
            .bots
            .update_status(
                &record.id,
                BotStatus::Failed,
                note.as_deref(),
                self.clock.now_ms(),
            )
            .await;
        match res {
            Err(KernelError::BotClosed(_)) => self.metrics.inc_cancelled_bot_runs(),
            Ok(()) => {
                self.publish_bot_status(record, BotStatus::Failed, note.as_deref());
                self.metrics.inc_failed_bot_runs();
                if record.policy.in_roster {
                    self.notify_foreground_failure(&record.id, &record.name, &msg);
                }
            }
            Err(store_err) => {
                tracing::warn!(bot_id = %record.id, error = %store_err, "failed to persist failed bot status");
                self.metrics.inc_failed_bot_runs();
                if record.policy.in_roster {
                    self.notify_foreground_failure(&record.id, &record.name, &msg);
                }
            }
        }
        self.publish_bot_stream(record, turn_id, || StreamFrame::Error {
            code: err.code().to_owned(),
            message: msg,
            retryable: err.is_retryable(),
        });
        self.publish_bot_stream(record, turn_id, || StreamFrame::End { event_id: None });
        self.publish_bot_turn_finished(record, turn_id, true, None);
    }
}

/// RAII guard removing `bot_id` from `BotPool::active` on error, cancellation, or worker panic.
struct ActiveBotGuard {
    pool: Arc<BotPool>,
    bot_id: BotId,
    armed: bool,
}

impl ActiveBotGuard {
    fn new(pool: Arc<BotPool>, bot_id: BotId) -> Self {
        Self {
            pool,
            bot_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActiveBotGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut active = self
            .pool
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.remove(&self.bot_id).is_some() {
            self.pool
                .metrics
                .set_active_bots(count_active_handles(&active));
        }
    }
}

/// RAII guard removing a half-initialized [`BotSlot::Activating`] entry and waking waiting callers
/// on error or cancellation before the worker is spawned.
struct ActivatingBotGuard {
    pool: Arc<BotPool>,
    bot_id: BotId,
    armed: bool,
}

impl ActivatingBotGuard {
    fn new(pool: Arc<BotPool>, bot_id: BotId) -> Self {
        Self {
            pool,
            bot_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActivatingBotGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let done_tx = {
            let mut active = self
                .pool
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match active.get(&self.bot_id) {
                Some(BotSlot::Activating { .. } | BotSlot::Compacting { .. }) => {
                    match active.remove(&self.bot_id) {
                        Some(
                            BotSlot::Activating { done, .. } | BotSlot::Compacting { done, .. },
                        ) => Some(done),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        if let Some(done) = done_tx {
            let _ = done.send(true);
        }
    }
}

fn count_active_handles(map: &HashMap<BotId, BotSlot>) -> usize {
    map.values()
        .filter(|slot| matches!(slot, BotSlot::Active(_)))
        .count()
}

struct BotTurnHost<'a> {
    pool: &'a BotPool,
    cfg: Arc<LiveConfigSnapshot>,
    actor_id: String,
    turn_id: u64,
    record: BotRecord,
    bot_labels: Arc<BTreeMap<String, String>>,
    effective_model: String,
    current_hop: u8,
    max_context_tokens: usize,
    last_used_tokens: u64,
    media_pruned_through_id: u64,
    turn_start_id: u64,
    turn_user_events: Vec<Event>,
    turn_abort: CancelToken,
}

impl<'a> BotTurnHost<'a> {
    fn new(
        pool: &'a BotPool,
        cfg: Arc<LiveConfigSnapshot>,
        turn_id: u64,
        record: BotRecord,
        effective_model: String,
        max_context_tokens: usize,
        turn_abort: CancelToken,
    ) -> Self {
        let actor_id = format!("bot:{}", record.id);
        let bot_labels = Arc::new(record.labels.clone());
        Self {
            pool,
            cfg,
            actor_id,
            turn_id,
            record,
            bot_labels,
            effective_model,
            current_hop: 0,
            max_context_tokens,
            last_used_tokens: 0,
            media_pruned_through_id: 0,
            turn_start_id: u64::MAX,
            turn_user_events: Vec::new(),
            turn_abort,
        }
    }

    fn actor(&self) -> Actor {
        Actor::Bot {
            id: self.record.id.clone(),
            name: self.record.name.clone(),
            role: Some(self.record.role.clone()),
            hop: self.current_hop,
        }
    }

    fn build_compaction_deps<'b>(
        pool: &'b BotPool,
        model: &'b str,
        max_context_tokens: usize,
        watermark_pct: u8,
        min_recent_steps: usize,
    ) -> BotCompactionDeps<'b> {
        BotCompactionDeps {
            model,
            max_context_tokens,
            watermark_pct,
            min_recent_steps,
            instructions: None,
            infer: &pool.infer,
            events: pool.events.as_ref(),
            bots: pool.bots.as_ref(),
            telemetry: pool.telemetry.as_ref(),
            clock: pool.clock.as_ref(),
        }
    }

    async fn sync_compaction_checkpoint(&mut self) -> bool {
        let Ok(Some(latest)) = self.pool.bots.get(&self.record.id).await else {
            return false;
        };
        if latest.compacted_through_id > self.record.compacted_through_id {
            self.record.compacted_through_id = latest.compacted_through_id;
            self.record.compacted_summary = latest.compacted_summary;
            return true;
        }
        false
    }

    async fn reproject_from_store(&self, ctx: &mut Context, cancel: &CancelToken) -> bool {
        let Ok(remaining) = load_uncompacted_events(
            self.pool.events.as_ref(),
            Timeline::Bot(self.record.id.as_str()),
            self.record.compacted_through_id,
            None,
        )
        .await
        else {
            return false;
        };
        ctx.items = self.project_items(&remaining, cancel).await;
        true
    }

    async fn project_items(
        &self,
        uncompacted_events: &[Event],
        cancel: &CancelToken,
    ) -> Vec<EventKind> {
        project_bot_items(BotItemsProjection {
            record: &self.record,
            bot_labels: &self.bot_labels,
            actor: self.actor(),
            model_id: &self.effective_model,
            turn_id: self.turn_id,
            turn_start_id: self.turn_start_id,
            trigger_events: &self.turn_user_events,
            uncompacted_events,
            media_pruned_through_id: self.media_pruned_through_id,
            max_dynamic_bytes: self.cfg.max_dynamic_hook_bytes,
            now_ms: self.pool.clock.now_ms(),
            cancel,
            hooks: self.pool.hooks.as_ref(),
            blobs: self.pool.blobs.as_ref(),
            telemetry: self.pool.telemetry.as_ref(),
            clock: self.pool.clock.as_ref(),
        })
        .await
    }

    fn publish_stream(&self, build: impl FnOnce() -> StreamFrame) {
        self.pool.signals.publish_stream_with(|| Signal::Stream {
            actor: self.actor(),
            turn_id: self.turn_id,
            frame: build(),
        });
    }
    async fn persist_envelopes(&mut self, envelopes: Vec<Envelope>) -> Result<Vec<Event>> {
        let mut committed = Vec::with_capacity(envelopes.len());
        let mut pending = UnpersistedEnvelopesGuard::new(self.pool, &self.record.id, envelopes);
        while let Some(env) = pending.pop_front() {
            self.current_hop = self.current_hop.max(env.hop);
            let kind = EventKind::User {
                parts: env.parts.clone(),
            };
            let draft = NewEvent::bot(self.record.id.clone(), env.source, kind, false)
                .with_idempotency_key(env.idempotency_key.clone());
            let outcome =
                append_pinned_event(self.pool.events.as_ref(), self.pool.blobs.as_ref(), draft)
                    .await;
            self.pool
                .release_pending_idempotency(&self.record.id, env.idempotency_key.as_deref());
            let AppendOutcome::Created(ev) = outcome? else {
                continue;
            };
            self.record.anchor = Some(BotAnchor {
                event_id: ev.id,
                parts: env.parts,
            });
            self.pool
                .signals
                .publish_fact_with(|| Signal::EventAppended {
                    event: ev.clone(),
                    standalone: false,
                });
            committed.push(ev);
        }
        if let Some(anchor) = &self.record.anchor {
            let now = self.pool.clock.now_ms();
            self.pool
                .bots
                .update_anchor(&self.record.id, anchor, now)
                .await?;
            self.record.updated_at = self.record.updated_at.max(now);
        }
        Ok(committed)
    }
}

#[async_trait]
impl TurnHost for BotTurnHost<'_> {
    fn actor_id(&self) -> &str {
        &self.actor_id
    }

    fn caller(&self) -> Caller {
        Caller::Bot {
            id: self.record.id.clone(),
            name: self.record.name.clone(),
            hop: self.current_hop,
        }
    }

    fn on_delta(&self, delta: InferDelta<'_>) {
        match delta {
            InferDelta::Text(t) if !t.is_empty() => {
                self.publish_stream(|| StreamFrame::Text { text: t.to_owned() });
            }
            InferDelta::Reasoning(r) if !r.is_empty() => {
                self.publish_stream(|| StreamFrame::Reasoning { text: r.to_owned() });
            }
            InferDelta::Text(_) | InferDelta::Reasoning(_) => {}
        }
    }

    fn on_capability_calls(&self, calls: &[CapabilityCall]) {
        if self.pool.signals.stream_subscriber_count() == 0 {
            return;
        }
        for call in calls {
            self.publish_stream(|| StreamFrame::CapabilityCall {
                call_id: call.call_id.clone(),
                name: call.name.clone(),
                args: call.args.clone(),
            });
        }
    }

    fn on_capability_result(
        &self,
        call_id: &str,
        name: &str,
        parts: &[Part],
        is_error: bool,
        staged: bool,
    ) {
        self.publish_stream(|| StreamFrame::CapabilityResult {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            parts: parts.to_vec(),
            is_error,
            staged,
        });
    }

    async fn record_step_event(
        &mut self,
        kind: EventKind,
        interrupted: bool,
    ) -> Result<Option<Event>> {
        let draft = NewEvent::bot(self.record.id.clone(), None, kind, interrupted);
        let ev = append_pinned_event(self.pool.events.as_ref(), self.pool.blobs.as_ref(), draft)
            .await?
            .into_event();
        self.pool
            .signals
            .publish_fact_with(|| Signal::EventAppended {
                event: ev.clone(),
                standalone: false,
            });
        Ok(Some(ev))
    }

    async fn record_envelopes(
        &mut self,
        ctx: &mut Context,
        envelopes: Vec<Envelope>,
    ) -> Result<()> {
        let events = self.persist_envelopes(envelopes).await?;
        for ev in events {
            ctx.items.push(ev.kind.clone());
            self.turn_user_events.push(ev);
        }
        Ok(())
    }

    async fn record_step_usage(&mut self, usage: &Usage) -> Result<()> {
        self.last_used_tokens = usage.total_context_tokens();
        let now = self.pool.clock.now_ms();
        self.pool
            .bots
            .record_usage(&self.record.id, usage, now)
            .await?;
        self.record.total_usage.accumulate(usage);
        self.record.updated_at = self.record.updated_at.max(now);
        Ok(())
    }

    async fn maybe_compact_after_step(&mut self, usage: &Usage, ctx: &mut Context) -> Result<()> {
        if !exceeds_compaction_watermark(
            usage.total_context_tokens(),
            self.max_context_tokens,
            self.cfg.bot_compaction_watermark_pct,
        ) {
            return Ok(());
        }
        self.pool.compaction_jobs.cancel(&self.record.id);
        let refreshed = self.sync_compaction_checkpoint().await;
        let deps = Self::build_compaction_deps(
            self.pool,
            &self.effective_model,
            self.max_context_tokens,
            self.cfg.bot_compaction_watermark_pct,
            self.cfg.bot_min_recent_steps,
        );
        match maybe_compact_bot(deps, &mut self.record, usage, &self.turn_abort).await {
            Ok(Some(remaining)) => {
                ctx.items = self.project_items(&remaining, &self.turn_abort).await;
            }
            Ok(None) if refreshed => {
                let _ = self.reproject_from_store(ctx, &self.turn_abort).await;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    bot_id = %self.record.id,
                    error = %err,
                    "post-step bot compaction failed; keeping committed turn intact"
                );
            }
        }
        Ok(())
    }

    async fn emergency_compact(&mut self, ctx: &mut Context, cancel: &CancelToken) -> Result<bool> {
        self.pool.compaction_jobs.cancel(&self.record.id);
        let refreshed = self.sync_compaction_checkpoint().await;
        let deps = Self::build_compaction_deps(
            self.pool,
            &self.effective_model,
            self.max_context_tokens,
            100,
            1,
        );
        match compact_bot_now(deps, &mut self.record, cancel).await {
            Ok(Some(remaining)) => {
                ctx.items = self.project_items(&remaining, cancel).await;
                Ok(true)
            }
            Ok(None) if refreshed => Ok(self.reproject_from_store(ctx, cancel).await),
            Ok(None) => Ok(false),
            Err(KernelError::Cancelled) => Err(KernelError::Cancelled),
            Err(err) => {
                self.pool.telemetry.record(TelemetryEntry::Trace {
                    kind: "bot.emergency_compaction_error".to_owned(),
                    payload: json!({
                        "bot_id": self.record.id,
                        "code": err.code(),
                        "message": err.to_string(),
                    }),
                    created_at: self.pool.clock.now_ms(),
                });
                Ok(false)
            }
        }
    }
}

fn extract_event_text(event: &Event) -> Option<String> {
    let EventKind::Assistant(turn) = &event.kind else {
        return None;
    };
    let mut text = String::new();
    for part in &turn.parts {
        if let Part::Text { text: chunk } = part
            && !chunk.trim().is_empty()
        {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(chunk.trim());
        }
    }
    (!text.is_empty()).then_some(text)
}

fn reap_finished_tasks(set: &mut JoinSet<()>) {
    while set.try_join_next().is_some() {}
}

enum IdempotencyClaim {
    Leader(watch::Sender<Option<bool>>),
    Deduplicated,
}

struct InFlightIdempotencyEntry {
    key: (BotId, String),
    outcome_tx: watch::Sender<Option<bool>>,
}

struct PendingIdempotencyGuard<'a> {
    pool: &'a BotPool,
    entry: Option<InFlightIdempotencyEntry>,
}

enum ActivationPublish {
    Published {
        done_tx: watch::Sender<bool>,
        outcome_tx: Option<watch::Sender<Option<bool>>>,
    },
    Closed,
    ShuttingDown,
    Stopped,
}

impl<'a> PendingIdempotencyGuard<'a> {
    const fn new(pool: &'a BotPool, entry: Option<InFlightIdempotencyEntry>) -> Self {
        Self { pool, entry }
    }

    fn arm(&mut self, key: (BotId, String), outcome_tx: watch::Sender<Option<bool>>) {
        self.entry = Some(InFlightIdempotencyEntry { key, outcome_tx });
    }

    /// Atomically promotes an `InFlight` key to `Accepted` under the caller's `active` lock
    /// *before* delivering into the inbox / spawning the worker, returning the entry so the
    /// caller can either notify waiters on success or roll back on immediate inbox delivery error.
    fn stage_accepted(&mut self) -> Option<InFlightIdempotencyEntry> {
        let entry = self.entry.take()?;
        {
            let mut map = self
                .pool
                .pending_idempotency
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(entry.key.clone(), IdempotencyState::Accepted);
        }
        Some(entry)
    }

    /// Releases the transient in-flight entry after confirming the key is already durably committed
    /// in `EventStore`, notifying any concurrent same-key waiters to return deduplicated.
    fn finish_deduplicated(&mut self) {
        if let Some(InFlightIdempotencyEntry { key, outcome_tx }) = self.entry.take() {
            {
                let mut map = self
                    .pool
                    .pending_idempotency
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.remove(&key);
            }
            let _ = outcome_tx.send(Some(true));
        }
    }
}

impl Drop for PendingIdempotencyGuard<'_> {
    fn drop(&mut self) {
        if let Some(InFlightIdempotencyEntry { key, outcome_tx }) = self.entry.take() {
            {
                let mut map = self
                    .pool
                    .pending_idempotency
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.remove(&key);
            }
            let _ = outcome_tx.send(Some(false));
        }
    }
}

/// RAII guard guaranteeing that if `persist_envelopes` aborts early (e.g. `EventStore` error or
/// task cancellation), all remaining unpersisted envelopes release their `pending_idempotency` keys.
struct UnpersistedEnvelopesGuard<'a> {
    pool: &'a BotPool,
    bot_id: &'a BotId,
    remaining: VecDeque<Envelope>,
}

impl<'a> UnpersistedEnvelopesGuard<'a> {
    fn new(pool: &'a BotPool, bot_id: &'a BotId, envelopes: Vec<Envelope>) -> Self {
        Self {
            pool,
            bot_id,
            remaining: VecDeque::from(envelopes),
        }
    }

    fn pop_front(&mut self) -> Option<Envelope> {
        self.remaining.pop_front()
    }
}

impl Drop for UnpersistedEnvelopesGuard<'_> {
    fn drop(&mut self) {
        while let Some(env) = self.remaining.pop_front() {
            self.pool
                .release_pending_idempotency(self.bot_id, env.idempotency_key.as_deref());
        }
    }
}

fn normalize_bot_idempotency_key(raw: Option<String>) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.len() > MAX_BOT_IDEMPOTENCY_KEY_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(KernelError::InvalidArgument(format!(
            "'idempotency_key' must be 1..={MAX_BOT_IDEMPOTENCY_KEY_LEN} UTF-8 bytes after trimming, without control characters"
        )));
    }
    Ok(Some(raw))
}

fn normalize_bot_patch(patch: BotPatch) -> Result<BotPatch> {
    if patch.is_empty() {
        return Err(KernelError::InvalidArgument(
            "bot patch must specify at least one field to update".to_owned(),
        ));
    }
    let name = match patch.name {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "bot 'name' must not be empty".to_owned(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let role = match patch.role {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "bot 'role' must not be empty".to_owned(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let instructions = match patch.instructions {
        FieldPatch::Unchanged => FieldPatch::Unchanged,
        FieldPatch::Clear => FieldPatch::Clear,
        FieldPatch::Set(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                FieldPatch::Clear
            } else {
                FieldPatch::Set(trimmed)
            }
        }
    };
    let policy = patch
        .policy
        .map(|pp| pp.normalize().map_err(KernelError::InvalidArgument))
        .transpose()?;
    let model = match patch.model {
        FieldPatch::Unchanged => FieldPatch::Unchanged,
        FieldPatch::Clear => FieldPatch::Clear,
        FieldPatch::Set(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "bot 'model' must not be empty (pass null to clear)".to_owned(),
                ));
            }
            FieldPatch::Set(trimmed)
        }
    };
    let labels = normalize_bot_label_patch(patch.labels).map_err(KernelError::InvalidArgument)?;
    Ok(BotPatch {
        name,
        role,
        instructions,
        policy,
        model,
        reasoning_effort: patch.reasoning_effort,
        labels,
    })
}

fn validate_bot_label_write_access<'a>(
    sender: &BotSender,
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    for key in keys {
        if key.starts_with("kernel:") {
            return Err(KernelError::Unauthorized(format!(
                "bot label key '{key}' uses reserved 'kernel:' namespace"
            )));
        }
        if let BotSender::Extension(source) = sender
            && key.starts_with("ext:")
        {
            let allowed = source
                .id
                .extension_id()
                .is_some_and(|ext_id| key.starts_with(&ext_id.label_prefix()));
            if !allowed {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{}' may not modify foreign extension label '{key}'",
                    source.id
                )));
            }
        }
    }
    Ok(())
}
