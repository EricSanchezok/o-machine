// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Warm Path ingestion subsystem: O-Machine Tape Formatter, anti-echo filtering, structured
//! `utility_model` extraction, hard Bot ACL write clamping, and non-blocking `SignalBus`
//! [`WarmObserver`] worker.

pub mod extract;
pub mod tape;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use proto::capability::namespace_remote_group;
use proto::event::Part;
use proto::store::{BotQuery, BotStatus};
use proto::{Actor, BotId, SourceId};
use sdk::{CancelToken, OMachineClient};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::acl::{BankAclResolver, BotMeta, EffectiveBankAccess};
use crate::backend::{MemoryBackend, StreamCursor, WriteMemoryInput};
use crate::bank::{is_bot_bank, is_self_bank};
use crate::config::MemoryRuntimeConfig;
use crate::contract::{
    EdgeKind, EpisodeRecord, MEMORY_CAPABILITY_GROUP, MemoryError, MemoryMode, MemoryOrigin,
    Result, SIGNAL_INGESTED,
};
use crate::embed::Embedder;
use crate::model::ModelRuntimeCoordinator;
use crate::util::current_unix_ms;

pub use extract::{
    ExtractedMemoryCandidate, ExtractionOutput, ExtractionTarget, GatewayTextGenerator,
    TextGenerator, build_extraction_request, clamp_extracted_bank, parse_extraction_response,
    prompt_allowed_write_banks,
};
pub use tape::{
    DEFAULT_MAX_CHUNK_CHARS, FormattedTapeChunk, PRIOR_CONTEXT_EVENTS, RenderedEventLine,
    TapeRenderMode, chunk_events_for_extraction, format_event_line, is_memory_capability_name,
    strip_recalled_memory_blocks,
};

const EVENT_PAGE_LIMIT: usize = 64;
const BOT_PAGE_LIMIT: usize = 64;
const MAX_BOTS_PER_RECONCILE: usize = 256;
const MAX_BACKLOG_EVENTS_PER_PASS: usize = 512;
const MAX_PARSE_RETRIES_PER_SPAN: u32 = 3;
const MAX_TRACKED_PARSE_FAILURE_SPANS: usize = 256;
const MAX_DRAINED_CLOSED_BOTS: usize = 2_048;
const PREBLOCK_ENTITY_LIMIT: usize = 30;
const GROUNDED_BANK_LIMIT: usize = 24;
const DEFAULT_BOT_IDLE_DEBOUNCE_SECS: u64 = 180;
const DEFAULT_BOT_MAX_WAIT_SECS: u64 = 900;
const CAUSAL_EDGE_WEIGHT: f32 = 0.85;
const RETRY_BACKOFF_SECS: [u64; 3] = [30, 120, 300];

/// Construction parameters for [`WarmObserver`].
pub struct WarmObserverInit {
    /// Authenticated kernel Syscall client (`event.list`, `bot.get`, `bot.query`, `signal.emit`).
    pub omachine: OMachineClient,
    /// Authoritative `SourceId` of this memory extension (used for exact remote anti-echo matching).
    pub own_source_id: SourceId,
    /// Persistent memory store (`SqliteBackend`).
    pub backend: Arc<dyn MemoryBackend>,
    /// Shared hierarchical bank ACL resolver (same instance as [`crate::MemoryManager`]).
    pub acl: Arc<BankAclResolver>,
    /// Embedding provider (zero-cost degrade to `None` when downloading/disabled).
    pub embedder: Arc<dyn Embedder>,
    /// Structured text generator (`GatewayTextGenerator` in production, scripted mocks in tests).
    pub generator: Arc<dyn TextGenerator>,
    /// Optional ONNX backfill coordinator notified whenever extracted rows lack embeddings.
    pub coordinator: Option<Arc<ModelRuntimeCoordinator>>,
    /// Initial validated runtime configuration (`mode`, `warm_debounce_secs`, `model`).
    pub initial_config: MemoryRuntimeConfig,
    /// Optional debounce override for sub-second integration tests (`None` uses `warm_debounce_secs`).
    pub debounce_override: Option<Duration>,
}

/// Non-blocking Warm Path `SignalBus` observer ingesting Foreground turns (debounced) and
/// specialist Bot milestones (`Idle` / `Closed` / `Failed` / `Cancelled`) into bi-temporal L2/L3 memory.
pub struct WarmObserver {
    tx: mpsc::UnboundedSender<ObserverCommand>,
    cancel: CancelToken,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for WarmObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WarmObserver").finish_non_exhaustive()
    }
}

enum ObserverCommand {
    ReconcileBacklog,
    ForegroundEvent {
        standalone: bool,
    },
    ForegroundTurnFinished(Option<u64>),
    BotEvent {
        bot_id: BotId,
    },
    BotStatusChanged {
        bot_id: BotId,
        status: BotStatus,
        status_note: Option<String>,
    },
    ConfigUpdated(MemoryRuntimeConfig),
    Flush(oneshot::Sender<Result<()>>),
    FlushForDream {
        allow_in_explicit: bool,
        reply: oneshot::Sender<Result<bool>>,
    },
}

impl WarmObserver {
    /// Spawns the serialized background Warm Path worker task without blocking startup.
    #[must_use]
    pub fn spawn(init: WarmObserverInit) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = CancelToken::new();
        let own_memory_group = namespace_remote_group(&init.own_source_id, MEMORY_CAPABILITY_GROUP);
        let worker = ObserverWorker {
            omachine: init.omachine,
            own_memory_group,
            backend: init.backend,
            acl: init.acl,
            embedder: init.embedder,
            generator: init.generator,
            coordinator: init.coordinator,
            config: init.initial_config,
            debounce_override: init.debounce_override,
            cancel: cancel.clone(),
            fg_deadline: None,
            bot_schedules: HashMap::new(),
            fg_failures: 0,
            fg_retry_deadline: None,
            bot_failures: 0,
            bot_retry_deadline: None,
            parse_failures: HashMap::new(),
            drained_closed_bots: HashSet::new(),
        };
        let handle = tokio::spawn(worker.run(rx));
        Self {
            tx,
            cancel,
            join_handle: Mutex::new(Some(handle)),
        }
    }

    /// Triggers cursor-based backlog catch-up after Extension Plane registration or reconnect.
    pub fn notify_registered(&self) {
        let _ = self.tx.send(ObserverCommand::ReconcileBacklog);
    }

    /// Triggers cursor-based catch-up after `SignalChannel::Fact` ring overflow (`SignalLagged`).
    pub fn notify_fact_lagged(&self) {
        let _ = self.tx.send(ObserverCommand::ReconcileBacklog);
    }

    /// Extends an armed Foreground debounce timer when live turn events arrive, or arms it
    /// immediately when `standalone` is `true` (committed via `event.append` with no upcoming `TurnFinished`).
    pub fn notify_foreground_event(&self, _event_id: u64, standalone: bool) {
        let _ = self
            .tx
            .send(ObserverCommand::ForegroundEvent { standalone });
    }

    /// Arms or resets the Foreground debounce timer on non-aborted `TurnFinished(Foreground)`.
    pub fn notify_foreground_turn_finished(&self, final_event_id: Option<u64>) {
        let _ = self
            .tx
            .send(ObserverCommand::ForegroundTurnFinished(final_event_id));
    }

    /// Slides a debounced Bot's idle extraction deadline forward while it remains actively
    /// producing tape events (bounded by the max-wait safety cap).
    pub fn notify_bot_event(&self, bot_id: BotId) {
        let _ = self.tx.send(ObserverCommand::BotEvent { bot_id });
    }

    /// Updates per-Bot Warm Path scheduling from lifecycle transitions (`Idle` debounced,
    /// `Running` extends active debounce within max-wait, `Closed`/`Failed`/`Cancelled` extracted immediately).
    pub fn notify_bot_status_changed(
        &self,
        bot_id: BotId,
        status: BotStatus,
        status_note: Option<String>,
    ) {
        let _ = self.tx.send(ObserverCommand::BotStatusChanged {
            bot_id,
            status,
            status_note,
        });
    }

    /// Applies hot-reloaded [`MemoryRuntimeConfig`] (`mode`, `warm_debounce_secs`, `model`).
    pub fn notify_config_changed(&self, config: MemoryRuntimeConfig) {
        let _ = self.tx.send(ObserverCommand::ConfigUpdated(config));
    }

    /// Forces an immediate serialized Warm Path flush across Foreground and milestone Bots.
    ///
    /// No-ops cleanly (`Ok(())`) under `sleep_only` and `explicit_only` modes.
    pub async fn flush_now(&self) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(ObserverCommand::Flush(reply_tx))
            .map_err(|_| MemoryError::Transport("warm observer worker stopped".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| MemoryError::Transport("warm observer flush channel closed".to_owned()))?
    }

    /// Invoked by Cold Path `Dreamer` before sleep-time consolidation to ingest any pending tape
    /// backlog under `auto` and `sleep_only` modes (no-ops with `Ok(false)` under `explicit_only`
    /// unless `allow_in_explicit` is explicitly requested).
    pub async fn flush_for_dream(&self, allow_in_explicit: bool) -> Result<bool> {
        let (reply, reply_rx) = oneshot::channel();
        self.tx
            .send(ObserverCommand::FlushForDream {
                allow_in_explicit,
                reply,
            })
            .map_err(|_| MemoryError::Transport("warm observer worker stopped".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| MemoryError::Transport("warm observer flush channel closed".to_owned()))?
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

struct BotSchedule {
    ready_at: Instant,
    first_seen_at: Instant,
    urgent: bool,
    status_note: Option<String>,
}

struct ObserverWorker {
    omachine: OMachineClient,
    own_memory_group: String,
    backend: Arc<dyn MemoryBackend>,
    acl: Arc<BankAclResolver>,
    embedder: Arc<dyn Embedder>,
    generator: Arc<dyn TextGenerator>,
    coordinator: Option<Arc<ModelRuntimeCoordinator>>,
    config: MemoryRuntimeConfig,
    debounce_override: Option<Duration>,
    cancel: CancelToken,
    fg_deadline: Option<Instant>,
    bot_schedules: HashMap<BotId, BotSchedule>,
    fg_failures: u32,
    fg_retry_deadline: Option<Instant>,
    bot_failures: u32,
    bot_retry_deadline: Option<Instant>,
    parse_failures: HashMap<(String, u64), u32>,
    drained_closed_bots: HashSet<BotId>,
}

impl ObserverWorker {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<ObserverCommand>) {
        loop {
            if self.cancel.is_cancelled() {
                break;
            }

            // Drain any ready commands before executing queued Bot milestones so shutdown /
            // config updates always take precedence over background work.
            while let Ok(cmd) = rx.try_recv() {
                self.handle_command(cmd).await;
                if self.cancel.is_cancelled() {
                    return;
                }
            }

            if self.config.mode == MemoryMode::Auto
                && self.bot_retry_deadline.is_none()
                && let Some((bot_id, sched)) = self.pop_ready_bot(Instant::now())
            {
                if self.drained_closed_bots.contains(&bot_id) {
                    continue;
                }
                let note = sched.status_note.clone();
                match self.process_bot_backlog(&bot_id, note.clone()).await {
                    Ok(()) => self.clear_bot_retry(),
                    Err(MemoryError::Cancelled) => break,
                    Err(err) => {
                        warn!(bot_id = %bot_id, error = %err, "warm observer bot ingestion failed; preserving cursor");
                        self.schedule_bot_urgent(bot_id, note);
                        self.schedule_bot_retry();
                    }
                }
                continue;
            }

            let next_wake = self.earliest_wake_deadline();
            match next_wake {
                Some(deadline) => {
                    tokio::select! {
                        () = self.cancel.cancelled() => break,
                        cmd = rx.recv() => {
                            let Some(cmd) = cmd else { break; };
                            self.handle_command(cmd).await;
                        }
                        () = tokio::time::sleep_until(deadline) => {
                            self.handle_timer_fired().await;
                        }
                    }
                }
                None => {
                    tokio::select! {
                        () = self.cancel.cancelled() => break,
                        cmd = rx.recv() => {
                            let Some(cmd) = cmd else { break; };
                            self.handle_command(cmd).await;
                        }
                    }
                }
            }
        }
        debug!("warm observer worker stopped");
    }

    async fn handle_command(&mut self, cmd: ObserverCommand) {
        match cmd {
            ObserverCommand::ReconcileBacklog => {
                if self.config.mode != MemoryMode::Auto {
                    return;
                }
                self.reconcile_backlog_independent().await;
            }
            ObserverCommand::ForegroundEvent { standalone } => {
                if self.config.mode == MemoryMode::Auto
                    && (standalone || self.fg_deadline.is_some())
                {
                    self.fg_deadline = Some(Instant::now() + self.fg_debounce_duration());
                }
            }
            ObserverCommand::ForegroundTurnFinished(_final_event_id) => {
                if self.config.mode == MemoryMode::Auto {
                    self.fg_deadline = Some(Instant::now() + self.fg_debounce_duration());
                }
            }
            ObserverCommand::BotEvent { bot_id } => {
                if self.config.mode == MemoryMode::Auto {
                    self.extend_bot_debounce(&bot_id, Instant::now());
                }
            }
            ObserverCommand::BotStatusChanged {
                bot_id,
                status,
                status_note,
            } => {
                if self.config.mode == MemoryMode::Auto {
                    self.handle_bot_status_changed(bot_id, status, status_note, Instant::now());
                }
            }
            ObserverCommand::ConfigUpdated(next_cfg) => {
                self.apply_config_update(next_cfg).await;
            }
            ObserverCommand::Flush(reply) => {
                let res = self.handle_flush_command().await;
                let _ = reply.send(res);
            }
            ObserverCommand::FlushForDream {
                allow_in_explicit,
                reply,
            } => {
                let res = self.handle_flush_for_dream(allow_in_explicit).await;
                let _ = reply.send(res);
            }
        }
    }

    async fn apply_config_update(&mut self, next_cfg: MemoryRuntimeConfig) {
        let was_auto = self.config.mode == MemoryMode::Auto;
        self.config = next_cfg;
        if self.config.mode != MemoryMode::Auto {
            self.fg_deadline = None;
            self.clear_fg_retry();
            self.clear_bot_retry();
            self.bot_schedules.clear();
            self.parse_failures.clear();
        } else if !was_auto {
            self.reconcile_backlog_independent().await;
        } else if let Some(deadline) = self.fg_deadline {
            // Re-clamp armed Foreground debounce when `warm_debounce_secs` shrinks live.
            let max_deadline = Instant::now() + self.fg_debounce_duration();
            if deadline > max_deadline {
                self.fg_deadline = Some(max_deadline);
            }
        }
    }

    async fn handle_flush_command(&mut self) -> Result<()> {
        self.fg_deadline = None;
        self.fg_retry_deadline = None;
        self.bot_retry_deadline = None;
        if self.config.mode != MemoryMode::Auto {
            self.clear_fg_retry();
            self.clear_bot_retry();
            self.bot_schedules.clear();
            return Ok(());
        }
        let res = self.flush_all_streams_now().await;
        if res.is_ok() {
            self.clear_fg_retry();
            self.clear_bot_retry();
        }
        res
    }

    async fn handle_flush_for_dream(&mut self, allow_in_explicit: bool) -> Result<bool> {
        let should_ingest = self.config.mode != MemoryMode::ExplicitOnly || allow_in_explicit;
        if !should_ingest {
            return Ok(false);
        }
        self.fg_deadline = None;
        self.fg_retry_deadline = None;
        self.bot_retry_deadline = None;
        let res = self.flush_all_streams_now().await.map(|()| true);
        if res.is_ok() || self.config.mode != MemoryMode::Auto {
            // In non-`Auto` modes (`SleepOnly` / `ExplicitOnly`), `Dreamer` owns retry cadence;
            // never leave deferred schedules or retry deadlines armed on `ObserverWorker`.
            self.fg_deadline = None;
            self.clear_fg_retry();
            self.clear_bot_retry();
            if self.config.mode != MemoryMode::Auto {
                self.bot_schedules.clear();
            }
        }
        res
    }

    async fn handle_timer_fired(&mut self) {
        if self.config.mode != MemoryMode::Auto {
            self.fg_deadline = None;
            self.clear_fg_retry();
            self.clear_bot_retry();
            self.bot_schedules.clear();
            return;
        }
        let now = Instant::now();
        let fg_retry_due = self.fg_retry_deadline.is_some_and(|d| d <= now);
        let fg_due = self.fg_deadline.is_some_and(|d| d <= now);
        let bot_retry_due = self.bot_retry_deadline.is_some_and(|d| d <= now);

        if bot_retry_due {
            self.bot_retry_deadline = None;
            if self.bot_schedules.is_empty()
                && let Err(err) = self.enqueue_idle_bots().await
                && !matches!(err, MemoryError::Cancelled)
            {
                warn!(error = %err, "warm observer bot retry reconciliation failed; backing off");
                self.schedule_bot_retry();
            }
        }
        if fg_retry_due || fg_due {
            self.fg_deadline = None;
            self.fg_retry_deadline = None;
            match self.process_foreground_backlog().await {
                Ok(()) => self.clear_fg_retry(),
                Err(MemoryError::Cancelled) => {}
                Err(err) => {
                    warn!(error = %err, "warm observer foreground extraction failed; preserving cursor");
                    self.schedule_fg_retry();
                }
            }
        }
    }

    async fn reconcile_backlog_independent(&mut self) {
        self.fg_deadline = None;
        match self.process_foreground_backlog().await {
            Ok(()) => self.clear_fg_retry(),
            Err(MemoryError::Cancelled) => return,
            Err(err) => {
                warn!(error = %err, "warm observer foreground backlog reconciliation failed; scheduling retry");
                self.schedule_fg_retry();
            }
        }
        match self.enqueue_idle_bots().await {
            Ok(()) => {
                if self.bot_schedules.is_empty() {
                    self.clear_bot_retry();
                }
            }
            Err(MemoryError::Cancelled) => {}
            Err(err) => {
                warn!(error = %err, "warm observer bot backlog reconciliation failed; scheduling retry");
                self.schedule_bot_retry();
            }
        }
    }

    async fn flush_all_streams_now(&mut self) -> Result<()> {
        if let Err(err) = self.process_foreground_backlog().await {
            if !matches!(err, MemoryError::Cancelled) {
                self.schedule_fg_retry();
            }
            return Err(err);
        }
        self.clear_fg_retry();
        if let Err(err) = self.enqueue_idle_bots().await {
            if !matches!(err, MemoryError::Cancelled) {
                self.schedule_bot_retry();
            }
            return Err(err);
        }
        while let Some((bot_id, sched)) = self.pop_any_bot() {
            if self.drained_closed_bots.contains(&bot_id) {
                continue;
            }
            let note = sched.status_note;
            if let Err(err) = self.process_bot_backlog(&bot_id, note.clone()).await {
                self.schedule_bot_urgent(bot_id, note);
                if !matches!(err, MemoryError::Cancelled) {
                    self.schedule_bot_retry();
                }
                return Err(err);
            }
        }
        self.clear_bot_retry();
        Ok(())
    }

    async fn enqueue_idle_bots(&mut self) -> Result<()> {
        let cursor_ms_by_stream: HashMap<String, i64> = self
            .backend
            .list_stream_cursors()
            .await?
            .into_iter()
            .map(|c| (c.stream_key, c.last_processed_ms))
            .collect();
        let mut cursor = None;
        let mut scanned = 0usize;
        while scanned < MAX_BOTS_PER_RECONCILE {
            let req = BotQuery {
                cursor: cursor.clone(),
                limit: BOT_PAGE_LIMIT,
                ..BotQuery::default()
            };
            let page = race_observer_cancel(&self.cancel, async {
                self.omachine
                    .bots()
                    .query(&req)
                    .await
                    .map_err(|err| MemoryError::Transport(format!("bot.query: {err}")))
            })
            .await?;
            if page.items.is_empty() {
                break;
            }
            for bot in page.items {
                scanned += 1;
                if bot.status == BotStatus::Closed {
                    let stream_key = format!("bot:{}", bot.id);
                    let already_drained = self.drained_closed_bots.contains(&bot.id)
                        || cursor_ms_by_stream
                            .get(&stream_key)
                            .is_some_and(|&processed_ms| processed_ms > bot.updated_at);
                    if already_drained {
                        continue;
                    }
                }
                if is_milestone_status(bot.status) {
                    self.schedule_bot_urgent(bot.id, bot.status_note);
                }
            }
            if page.next_cursor.is_none() {
                break;
            }
            cursor = page.next_cursor;
        }
        Ok(())
    }

    async fn process_foreground_backlog(&mut self) -> Result<()> {
        let access = self.acl.resolve_actor(&Actor::Foreground).await?;
        self.process_stream_backlog(
            "foreground",
            &TapeRenderMode::Foreground,
            &ExtractionTarget::Foreground,
            &access,
            None,
        )
        .await
    }

    async fn process_bot_backlog(
        &mut self,
        bot_id: &BotId,
        milestone_note: Option<String>,
    ) -> Result<()> {
        let bot_record = race_observer_cancel(&self.cancel, async {
            self.omachine
                .bots()
                .get(bot_id)
                .await
                .map_err(|err| MemoryError::Transport(format!("bot.get '{bot_id}': {err}")))
        })
        .await?;

        let is_closed = bot_record
            .as_ref()
            .is_some_and(|rec| rec.status == BotStatus::Closed);
        let (name, role, anchor_text, status_note, preloaded_meta) = match bot_record {
            Some(rec) => {
                let anchor = rec.anchor.as_ref().map(|a| render_anchor_parts(&a.parts));
                // Prefer the live persisted `BotRecord::status_note` so asynchronous `utility_model`
                // refinements committed after `BotStatusChanged(Idle)` are never overwritten by an
                // earlier truncated fallback cached during the idle debounce window.
                let note = rec.status_note.or(milestone_note);
                let meta = BotMeta {
                    owner: rec.owner,
                    name: rec.name.clone(),
                    role: rec.role.clone(),
                    instructions: rec.instructions,
                };
                (rec.name, rec.role, anchor, note, Some(meta))
            }
            None => (
                bot_id.as_str().to_owned(),
                "specialist bot".to_owned(),
                None,
                milestone_note,
                None,
            ),
        };

        let mode = TapeRenderMode::Bot {
            bot_id: bot_id.clone(),
            name,
            role,
            anchor_text,
            status_note,
        };
        let target = ExtractionTarget::Bot(bot_id.clone());
        let access = self
            .acl
            .resolve_bot_with_meta(bot_id, preloaded_meta.as_ref())
            .await?;
        let stream_key = format!("bot:{bot_id}");
        self.process_stream_backlog(&stream_key, &mode, &target, &access, Some(bot_id))
            .await?;
        if is_closed {
            self.mark_closed_bot_drained(bot_id);
        }
        Ok(())
    }

    fn mark_closed_bot_drained(&mut self, bot_id: &BotId) {
        if self.drained_closed_bots.len() >= MAX_DRAINED_CLOSED_BOTS
            && !self.drained_closed_bots.contains(bot_id)
        {
            self.drained_closed_bots.clear();
        }
        self.drained_closed_bots.insert(bot_id.clone());
    }

    async fn process_stream_backlog(
        &mut self,
        stream_key: &str,
        mode: &TapeRenderMode,
        target: &ExtractionTarget,
        access: &EffectiveBankAccess,
        bot_id: Option<&BotId>,
    ) -> Result<()> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(MemoryError::Cancelled);
            }
            let last_event_id = self
                .backend
                .get_stream_cursor(stream_key)
                .await?
                .map_or(0, |c| c.last_event_id);

            let (new_events, has_more) = self.fetch_new_events(stream_key, last_event_id).await?;
            if new_events.is_empty() {
                return Ok(());
            }

            let prior_events = if last_event_id > 0 {
                race_observer_cancel(&self.cancel, async {
                    self.omachine
                        .timeline()
                        .events_before(
                            stream_key,
                            Some(last_event_id.saturating_add(1)),
                            Some(PRIOR_CONTEXT_EVENTS),
                        )
                        .await
                        .map_err(|err| {
                            MemoryError::Transport(format!(
                                "event.list(before) '{stream_key}': {err}"
                            ))
                        })
                })
                .await?
                .events
            } else {
                Vec::new()
            };

            let chunks = chunk_events_for_extraction(
                &prior_events,
                &new_events,
                mode,
                Some(&self.own_memory_group),
                DEFAULT_MAX_CHUNK_CHARS,
            );

            for chunk in chunks {
                if self.cancel.is_cancelled() {
                    return Err(MemoryError::Cancelled);
                }
                self.ingest_chunk(stream_key, mode, target, access, bot_id, &chunk)
                    .await?;
            }

            if !has_more {
                return Ok(());
            }
            let advanced_id = self
                .backend
                .get_stream_cursor(stream_key)
                .await?
                .map_or(0, |c| c.last_event_id);
            if advanced_id <= last_event_id {
                return Ok(());
            }
        }
    }

    async fn fetch_new_events(
        &self,
        stream_key: &str,
        last_event_id: u64,
    ) -> Result<(Vec<proto::event::Event>, bool)> {
        let mut all_new = Vec::new();
        let mut cursor = last_event_id;
        let mut has_more_remaining = false;
        loop {
            let page = race_observer_cancel(&self.cancel, async {
                self.omachine
                    .timeline()
                    .events_since(stream_key, cursor, Some(EVENT_PAGE_LIMIT))
                    .await
                    .map_err(|err| {
                        MemoryError::Transport(format!("event.list(since) '{stream_key}': {err}"))
                    })
            })
            .await?;
            if page.events.is_empty() {
                break;
            }
            if let Some(last) = page.events.last() {
                cursor = last.id;
            }
            all_new.extend(page.events);
            if !page.has_more {
                break;
            }
            if all_new.len() >= MAX_BACKLOG_EVENTS_PER_PASS {
                has_more_remaining = true;
                break;
            }
        }
        Ok((all_new, has_more_remaining))
    }

    async fn ingest_chunk(
        &mut self,
        stream_key: &str,
        mode: &TapeRenderMode,
        target: &ExtractionTarget,
        access: &EffectiveBankAccess,
        bot_id: Option<&BotId>,
        chunk: &FormattedTapeChunk,
    ) -> Result<()> {
        if !chunk.has_substantive_content {
            self.advance_cursor(stream_key, chunk.end_event_id, current_unix_ms())
                .await?;
            debug!(
                stream_key = stream_key,
                end_event_id = chunk.end_event_id,
                "warm observer skipped non-substantive span (0 LLM tokens)"
            );
            return Ok(());
        }

        let known_entities = self
            .backend
            .find_relevant_entities(&chunk.rendered_text, PREBLOCK_ENTITY_LIMIT)
            .await?;

        let allowed_banks = prompt_allowed_write_banks(target, access);
        let existing_banks = self.collect_existing_writable_banks(target, access).await?;
        let req = build_extraction_request(
            chunk,
            mode,
            &allowed_banks,
            &existing_banks,
            &known_entities,
            &self.config.inference_target,
        );
        // Transient LLM / guardrail failure returns Err BEFORE advancing `stream_cursors`.
        let raw_response = race_observer_cancel(&self.cancel, self.generator.generate(req)).await?;
        let ingested_at_ms = current_unix_ms();

        let span_key = (stream_key.to_owned(), chunk.start_event_id);
        let extracted = match parse_extraction_response(&raw_response, chunk.ended_at_ms) {
            Ok(parsed) => {
                self.parse_failures.remove(&span_key);
                parsed
            }
            Err(err) => {
                if self
                    .handle_parse_failure(span_key, bot_id, chunk, ingested_at_ms, &err)
                    .await?
                {
                    return Ok(());
                }
                return Err(err);
            }
        };

        let persisted_episode_id = self
            .persist_episode_if_present(stream_key, bot_id, chunk, &extracted)
            .await?;

        let write_stats = self
            .persist_extracted_memories(
                stream_key,
                target,
                access,
                chunk,
                persisted_episode_id.as_deref(),
                &extracted.memories,
                ingested_at_ms,
            )
            .await?;

        self.advance_cursor(stream_key, chunk.end_event_id, ingested_at_ms)
            .await?;

        if write_stats.needs_backfill
            && let Some(ref coord) = self.coordinator
        {
            coord.notify_backfill();
        }

        if write_stats.created > 0 || write_stats.reinforced > 0 {
            self.emit_ingested_signal(
                stream_key,
                persisted_episode_id.as_deref(),
                chunk,
                &write_stats,
            )
            .await;
        }
        Ok(())
    }

    async fn handle_parse_failure(
        &mut self,
        span_key: (String, u64),
        bot_id: Option<&BotId>,
        chunk: &FormattedTapeChunk,
        ingested_at_ms: i64,
        err: &MemoryError,
    ) -> Result<bool> {
        if self.parse_failures.len() >= MAX_TRACKED_PARSE_FAILURE_SPANS
            && !self.parse_failures.contains_key(&span_key)
        {
            self.parse_failures.clear();
        }
        let attempts = self.parse_failures.entry(span_key.clone()).or_insert(0);
        *attempts = attempts.saturating_add(1);
        let count = *attempts;
        if count < MAX_PARSE_RETRIES_PER_SPAN {
            return Ok(false);
        }
        self.parse_failures.remove(&span_key);
        let stream_key = &span_key.0;
        warn!(
            stream_key = stream_key.as_str(),
            start_event_id = chunk.start_event_id,
            end_event_id = chunk.end_event_id,
            attempts = count,
            error = %err,
            "warm observer hit poison-pill parse retry cap; recording skipped episode and advancing cursor"
        );
        let skipped = EpisodeRecord {
            id: deterministic_episode_id(stream_key, chunk.start_event_id, chunk.end_event_id),
            stream_key: stream_key.clone(),
            start_event_id: chunk.start_event_id,
            end_event_id: chunk.end_event_id,
            bot_id: bot_id.cloned(),
            channel_id: chunk.channel_id.clone(),
            summary: format!(
                "Skipped tape span {stream_key} #{}..#{} after {count} unparseable extraction outputs",
                chunk.start_event_id, chunk.end_event_id
            ),
            tags: vec!["skipped_parse_error".to_owned()],
            started_at_ms: chunk.started_at_ms,
            ended_at_ms: chunk.ended_at_ms,
            status: "skipped".to_owned(),
        };
        let _ = self.backend.upsert_episode(&skipped).await?;
        self.advance_cursor(stream_key, chunk.end_event_id, ingested_at_ms)
            .await?;
        Ok(true)
    }

    async fn persist_episode_if_present(
        &self,
        stream_key: &str,
        bot_id: Option<&BotId>,
        chunk: &FormattedTapeChunk,
        extracted: &ExtractionOutput,
    ) -> Result<Option<String>> {
        if extracted.memories.is_empty() && extracted.episode_summary.is_empty() {
            return Ok(None);
        }
        let summary = if extracted.episode_summary.is_empty() {
            format!(
                "Tape span {stream_key} #{}..#{}",
                chunk.start_event_id, chunk.end_event_id
            )
        } else {
            extracted.episode_summary.clone()
        };
        let ep = EpisodeRecord {
            id: deterministic_episode_id(stream_key, chunk.start_event_id, chunk.end_event_id),
            stream_key: stream_key.to_owned(),
            start_event_id: chunk.start_event_id,
            end_event_id: chunk.end_event_id,
            bot_id: bot_id.cloned(),
            channel_id: chunk.channel_id.clone(),
            summary,
            tags: extracted.episode_tags.clone(),
            started_at_ms: chunk.started_at_ms,
            ended_at_ms: chunk.ended_at_ms,
            status: "active".to_owned(),
        };
        let canonical = self.backend.upsert_episode(&ep).await?;
        Ok(Some(canonical.id))
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_extracted_memories(
        &self,
        stream_key: &str,
        target: &ExtractionTarget,
        access: &EffectiveBankAccess,
        chunk: &FormattedTapeChunk,
        episode_id: Option<&str>,
        candidates: &[ExtractedMemoryCandidate],
        now_ms: i64,
    ) -> Result<ChunkWriteStats> {
        if candidates.is_empty() {
            return Ok(ChunkWriteStats::default());
        }
        let passages: Vec<String> = candidates.iter().map(|c| c.content.clone()).collect();
        let embeddings = self
            .embedder
            .embed_passages(&passages)
            .await
            .unwrap_or_else(|_| vec![None; passages.len()]);
        let calibration = self.embedder.calibration();

        let mut stats = ChunkWriteStats::default();
        let mut written_ids = Vec::with_capacity(candidates.len());

        for (cand, embedding) in candidates.iter().zip(embeddings) {
            let clamped_bank = clamp_extracted_bank(&cand.bank, target, access);
            let outcome = self
                .backend
                .remember(WriteMemoryInput {
                    bank: clamped_bank,
                    kind: cand.kind,
                    content: cand.content.clone(),
                    tags: cand.tags.clone(),
                    entities: cand.entities.clone(),
                    origin: MemoryOrigin::Extracted,
                    source_actor: stream_key.to_owned(),
                    confidence: cand.confidence,
                    valid_from_ms: cand.valid_from_ms.or(Some(chunk.ended_at_ms)),
                    ingested_at_ms: now_ms,
                    episode_id: episode_id.map(str::to_owned),
                    stream_key: Some(stream_key.to_owned()),
                    start_event_id: Some(chunk.start_event_id),
                    end_event_id: Some(chunk.end_event_id),
                    embedding,
                    calibration,
                })
                .await?;

            if outcome.created {
                stats.created += 1;
            } else {
                stats.reinforced += 1;
            }
            stats.needs_backfill |= !outcome.memory.has_embedding;
            stats.banks.insert(outcome.memory.bank);
            written_ids.push(outcome.memory.id);
        }

        // Weave validated causal links (`cause -> effect`) across newly persisted/reinforced nodes.
        for (effect_idx, cand) in candidates.iter().enumerate() {
            let Some(effect_id) = written_ids.get(effect_idx) else {
                continue;
            };
            for &cause_idx in &cand.causal_links {
                if let Some(cause_id) = written_ids.get(cause_idx)
                    && cause_id != effect_id
                {
                    let _ = self
                        .backend
                        .add_memory_edge(
                            cause_id,
                            effect_id,
                            EdgeKind::Causal,
                            CAUSAL_EDGE_WEIGHT,
                            now_ms,
                        )
                        .await;
                }
            }
        }

        stats.memory_ids = written_ids;
        Ok(stats)
    }

    async fn emit_ingested_signal(
        &self,
        stream_key: &str,
        episode_id: Option<&str>,
        chunk: &FormattedTapeChunk,
        stats: &ChunkWriteStats,
    ) {
        let banks: Vec<&String> = stats.banks.iter().collect();
        let payload = json!({
            "stream_key": stream_key,
            "episode_id": episode_id,
            "start_event_id": chunk.start_event_id,
            "end_event_id": chunk.end_event_id,
            "created": stats.created,
            "reinforced": stats.reinforced,
            "memory_ids": stats.memory_ids,
            "banks": banks,
        });
        if let Err(err) = self
            .omachine
            .signals()
            .emit_simple(SIGNAL_INGESTED, payload)
            .await
        {
            debug!(error = %err, "non-fatal: failed to emit memory.ingested signal");
        } else {
            info!(
                stream_key = stream_key,
                created = stats.created,
                reinforced = stats.reinforced,
                end_event_id = chunk.end_event_id,
                "warm observer ingested tape chunk"
            );
        }
    }

    async fn advance_cursor(&self, stream_key: &str, end_event_id: u64, now_ms: i64) -> Result<()> {
        self.backend
            .upsert_stream_cursor(&StreamCursor {
                stream_key: stream_key.to_owned(),
                last_event_id: end_event_id,
                last_processed_ms: now_ms,
            })
            .await
    }

    async fn collect_existing_writable_banks(
        &self,
        target: &ExtractionTarget,
        access: &EffectiveBankAccess,
    ) -> Result<Vec<String>> {
        let mut summaries = self.backend.list_banks().await?;
        summaries.sort_by(|a, b| {
            b.active_count
                .cmp(&a.active_count)
                .then_with(|| a.bank.cmp(&b.bank))
        });
        let mut banks = Vec::new();
        for summary in summaries {
            if summary.active_count == 0 {
                continue;
            }
            let permitted = match target {
                ExtractionTarget::Foreground => {
                    !is_bot_bank(&summary.bank) && access.can_write(&summary.bank)
                }
                ExtractionTarget::Bot(_) => {
                    !is_self_bank(&summary.bank) && access.can_write(&summary.bank)
                }
            };
            if permitted {
                banks.push(summary.bank);
                if banks.len() >= GROUNDED_BANK_LIMIT {
                    break;
                }
            }
        }
        Ok(banks)
    }

    fn handle_bot_status_changed(
        &mut self,
        bot_id: BotId,
        status: BotStatus,
        status_note: Option<String>,
        now: Instant,
    ) {
        match status {
            BotStatus::Closed => {
                if !self.drained_closed_bots.contains(&bot_id) {
                    self.schedule_bot_urgent(bot_id, status_note);
                }
            }
            BotStatus::Failed | BotStatus::Cancelled => {
                self.schedule_bot_urgent(bot_id, status_note);
            }
            BotStatus::Idle => {
                self.schedule_bot_idle_debounced(bot_id, status_note, now);
            }
            BotStatus::Running => {
                self.extend_bot_debounce(&bot_id, now);
            }
        }
    }

    fn schedule_bot_urgent(&mut self, bot_id: BotId, status_note: Option<String>) {
        let now = Instant::now();
        self.bot_schedules
            .entry(bot_id)
            .and_modify(|sched| {
                sched.ready_at = now;
                sched.urgent = true;
                if status_note.is_some() {
                    sched.status_note.clone_from(&status_note);
                }
            })
            .or_insert(BotSchedule {
                ready_at: now,
                first_seen_at: now,
                urgent: true,
                status_note,
            });
    }

    fn schedule_bot_idle_debounced(
        &mut self,
        bot_id: BotId,
        status_note: Option<String>,
        now: Instant,
    ) {
        let debounce = self.bot_idle_debounce_duration();
        let max_wait = self.bot_max_wait_duration();
        self.bot_schedules
            .entry(bot_id)
            .and_modify(|sched| {
                if !sched.urgent {
                    let cap = sched.first_seen_at + max_wait;
                    sched.ready_at = (now + debounce).min(cap);
                }
                if status_note.is_some() {
                    sched.status_note.clone_from(&status_note);
                }
            })
            .or_insert(BotSchedule {
                ready_at: now + debounce,
                first_seen_at: now,
                urgent: false,
                status_note,
            });
    }

    fn extend_bot_debounce(&mut self, bot_id: &BotId, now: Instant) {
        let debounce = self.bot_idle_debounce_duration();
        let max_wait = self.bot_max_wait_duration();
        if let Some(sched) = self.bot_schedules.get_mut(bot_id)
            && !sched.urgent
        {
            let cap = sched.first_seen_at + max_wait;
            sched.ready_at = (now + debounce).min(cap);
        }
    }

    fn pop_ready_bot(&mut self, now: Instant) -> Option<(BotId, BotSchedule)> {
        let next_id = self
            .bot_schedules
            .iter()
            .filter(|(_, sched)| sched.ready_at <= now)
            .min_by_key(|(_, sched)| sched.ready_at)
            .map(|(id, _)| id.clone())?;
        self.bot_schedules
            .remove(&next_id)
            .map(|sched| (next_id, sched))
    }

    fn pop_any_bot(&mut self) -> Option<(BotId, BotSchedule)> {
        let next_id = self
            .bot_schedules
            .iter()
            .min_by_key(|(_, sched)| sched.ready_at)
            .map(|(id, _)| id.clone())?;
        self.bot_schedules
            .remove(&next_id)
            .map(|sched| (next_id, sched))
    }

    fn fg_debounce_duration(&self) -> Duration {
        self.debounce_override
            .unwrap_or_else(|| Duration::from_secs(self.config.warm_debounce_secs))
    }

    fn bot_idle_debounce_duration(&self) -> Duration {
        self.debounce_override
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_BOT_IDLE_DEBOUNCE_SECS))
    }

    fn bot_max_wait_duration(&self) -> Duration {
        self.debounce_override.map_or_else(
            || Duration::from_secs(DEFAULT_BOT_MAX_WAIT_SECS),
            |d| d.saturating_mul(4),
        )
    }

    fn earliest_wake_deadline(&self) -> Option<Instant> {
        if self.config.mode != MemoryMode::Auto {
            return None;
        }
        let bot_min = if self.bot_retry_deadline.is_none() {
            self.bot_schedules.values().map(|s| s.ready_at).min()
        } else {
            None
        };
        [
            self.fg_deadline,
            self.fg_retry_deadline,
            self.bot_retry_deadline,
            bot_min,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn schedule_fg_retry(&mut self) {
        let idx = usize::try_from(self.fg_failures)
            .unwrap_or(RETRY_BACKOFF_SECS.len() - 1)
            .min(RETRY_BACKOFF_SECS.len() - 1);
        self.fg_failures = self.fg_failures.saturating_add(1);
        self.fg_retry_deadline =
            Some(Instant::now() + Duration::from_secs(RETRY_BACKOFF_SECS[idx]));
    }

    fn clear_fg_retry(&mut self) {
        self.fg_failures = 0;
        self.fg_retry_deadline = None;
    }

    fn schedule_bot_retry(&mut self) {
        let idx = usize::try_from(self.bot_failures)
            .unwrap_or(RETRY_BACKOFF_SECS.len() - 1)
            .min(RETRY_BACKOFF_SECS.len() - 1);
        self.bot_failures = self.bot_failures.saturating_add(1);
        self.bot_retry_deadline =
            Some(Instant::now() + Duration::from_secs(RETRY_BACKOFF_SECS[idx]));
    }

    fn clear_bot_retry(&mut self) {
        self.bot_failures = 0;
        self.bot_retry_deadline = None;
    }
}

async fn race_observer_cancel<T>(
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

#[derive(Default)]
struct ChunkWriteStats {
    created: u64,
    reinforced: u64,
    needs_backfill: bool,
    memory_ids: Vec<String>,
    banks: BTreeSet<String>,
}

const fn is_milestone_status(status: BotStatus) -> bool {
    matches!(
        status,
        BotStatus::Idle | BotStatus::Closed | BotStatus::Failed | BotStatus::Cancelled
    )
}

fn deterministic_episode_id(stream_key: &str, start_event_id: u64, end_event_id: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(stream_key.as_bytes());
    hasher.update([0u8]);
    hasher.update(start_event_id.to_le_bytes());
    hasher.update(end_event_id.to_le_bytes());
    let digest = hasher.finalize();
    let mut id = String::with_capacity(19);
    id.push_str("ep_");
    for byte in &digest[..8] {
        let _ = write!(&mut id, "{byte:02x}");
    }
    id
}

fn render_anchor_parts(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(Part::as_text)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
