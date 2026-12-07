// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Warm Path ingestion subsystem: O-Machine Tape Formatter, anti-echo filtering, structured
//! `utility_model` extraction, hard Bot ACL write clamping, and non-blocking `SignalBus`
//! [`WarmObserver`] worker.

pub mod extract;
pub mod tape;

use std::collections::{BTreeSet, HashMap, VecDeque};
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

use crate::acl::{BankAclResolver, EffectiveBankAccess};
use crate::backend::{MemoryBackend, StreamCursor, WriteMemoryInput};
use crate::config::MemoryRuntimeConfig;
use crate::contract::{
    EdgeKind, EpisodeRecord, MEMORY_CAPABILITY_GROUP, MemoryError, MemoryMode, MemoryOrigin,
    Result, SIGNAL_INGESTED,
};
use crate::embed::Embedder;
use crate::model::ModelRuntimeCoordinator;
use crate::util::{current_unix_ms, truncate_utf8_bytes};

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
const PREBLOCK_ENTITY_LIMIT: usize = 30;
const PREBLOCK_QUERY_BYTES: usize = 2_048;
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
/// specialist Bot milestones (`Idle` / `Closed` / `Failed`) into bi-temporal L2/L3 memory.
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
    ForegroundEvent(u64),
    ForegroundTurnFinished(Option<u64>),
    BotMilestone {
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
            bot_queue: VecDeque::new(),
            bot_notes: HashMap::new(),
            consecutive_failures: 0,
            retry_deadline: None,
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

    /// Extends an armed Foreground debounce timer when live Foreground events continue arriving.
    pub fn notify_foreground_event(&self, event_id: u64) {
        let _ = self.tx.send(ObserverCommand::ForegroundEvent(event_id));
    }

    /// Arms or resets the Foreground debounce timer on non-aborted `TurnFinished(Foreground)`.
    pub fn notify_foreground_turn_finished(&self, final_event_id: Option<u64>) {
        let _ = self
            .tx
            .send(ObserverCommand::ForegroundTurnFinished(final_event_id));
    }

    /// Enqueues a milestone Bot (`Idle` / `Closed` / `Failed`) for deduplicated Warm Path ingestion.
    pub fn notify_bot_milestone(
        &self,
        bot_id: BotId,
        status: BotStatus,
        status_note: Option<String>,
    ) {
        let _ = self.tx.send(ObserverCommand::BotMilestone {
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
    bot_queue: VecDeque<BotId>,
    bot_notes: HashMap<BotId, Option<String>>,
    consecutive_failures: u32,
    retry_deadline: Option<Instant>,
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
                && self.retry_deadline.is_none()
                && let Some(bot_id) = self.bot_queue.pop_front()
            {
                let note = self.bot_notes.remove(&bot_id).flatten();
                if let Err(err) = self.process_bot_backlog(&bot_id, note.clone()).await {
                    warn!(bot_id = %bot_id, error = %err, "warm observer bot ingestion failed; preserving cursor");
                    self.enqueue_bot(bot_id, note);
                    self.schedule_retry();
                } else {
                    self.clear_retry();
                }
                continue;
            }

            let next_wake = earliest_deadline(self.fg_deadline, self.retry_deadline);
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
                if let Err(err) = self.reconcile_backlog_now().await {
                    warn!(error = %err, "warm observer backlog reconciliation failed; scheduling retry");
                    self.schedule_retry();
                } else {
                    self.clear_retry();
                }
            }
            ObserverCommand::ForegroundEvent(_event_id) => {
                if self.config.mode == MemoryMode::Auto && self.fg_deadline.is_some() {
                    self.fg_deadline = Some(Instant::now() + self.debounce_duration());
                }
            }
            ObserverCommand::ForegroundTurnFinished(_final_event_id) => {
                if self.config.mode == MemoryMode::Auto {
                    self.fg_deadline = Some(Instant::now() + self.debounce_duration());
                }
            }
            ObserverCommand::BotMilestone {
                bot_id,
                status,
                status_note,
            } => {
                if self.config.mode == MemoryMode::Auto && is_milestone_status(status) {
                    self.enqueue_bot(bot_id, status_note);
                }
            }
            ObserverCommand::ConfigUpdated(next_cfg) => {
                let was_auto = self.config.mode == MemoryMode::Auto;
                self.config = next_cfg;
                if self.config.mode != MemoryMode::Auto {
                    self.fg_deadline = None;
                    self.retry_deadline = None;
                    self.consecutive_failures = 0;
                    self.bot_queue.clear();
                    self.bot_notes.clear();
                } else if !was_auto {
                    if let Err(err) = self.reconcile_backlog_now().await {
                        warn!(error = %err, "warm observer catch-up after switching to auto failed");
                        self.schedule_retry();
                    } else {
                        self.clear_retry();
                    }
                }
            }
            ObserverCommand::Flush(reply) => {
                let res = if self.config.mode == MemoryMode::Auto {
                    self.fg_deadline = None;
                    self.retry_deadline = None;
                    self.flush_all_streams_now().await
                } else {
                    self.fg_deadline = None;
                    self.retry_deadline = None;
                    self.bot_queue.clear();
                    self.bot_notes.clear();
                    Ok(())
                };
                if res.is_err() {
                    self.schedule_retry();
                } else {
                    self.clear_retry();
                }
                let _ = reply.send(res);
            }
            ObserverCommand::FlushForDream {
                allow_in_explicit,
                reply,
            } => {
                let should_ingest =
                    self.config.mode != MemoryMode::ExplicitOnly || allow_in_explicit;
                let res = if should_ingest {
                    self.fg_deadline = None;
                    self.retry_deadline = None;
                    self.flush_all_streams_now().await.map(|()| true)
                } else {
                    Ok(false)
                };
                if res.is_err() {
                    self.schedule_retry();
                } else {
                    self.clear_retry();
                }
                let _ = reply.send(res);
            }
        }
    }

    async fn handle_timer_fired(&mut self) {
        if self.config.mode != MemoryMode::Auto {
            self.fg_deadline = None;
            self.retry_deadline = None;
            return;
        }
        let now = Instant::now();
        let retry_due = self.retry_deadline.is_some_and(|d| d <= now);
        let fg_due = self.fg_deadline.is_some_and(|d| d <= now);

        if retry_due {
            self.retry_deadline = None;
            if let Err(err) = self.reconcile_backlog_now().await {
                warn!(error = %err, "warm observer retry failed; backing off");
                self.schedule_retry();
            } else {
                self.clear_retry();
            }
        } else if fg_due {
            self.fg_deadline = None;
            if let Err(err) = self.process_foreground_backlog().await {
                warn!(error = %err, "warm observer foreground extraction failed; preserving cursor");
                self.schedule_retry();
            } else {
                self.clear_retry();
            }
        }
    }

    async fn reconcile_backlog_now(&mut self) -> Result<()> {
        self.fg_deadline = None;
        self.process_foreground_backlog().await?;
        self.enqueue_idle_bots().await?;
        Ok(())
    }

    async fn flush_all_streams_now(&mut self) -> Result<()> {
        self.process_foreground_backlog().await?;
        self.enqueue_idle_bots().await?;
        while let Some(bot_id) = self.bot_queue.pop_front() {
            let note = self.bot_notes.remove(&bot_id).flatten();
            if let Err(err) = self.process_bot_backlog(&bot_id, note.clone()).await {
                self.enqueue_bot(bot_id, note);
                return Err(err);
            }
        }
        Ok(())
    }

    async fn enqueue_idle_bots(&mut self) -> Result<()> {
        let mut cursor = None;
        let mut scanned = 0usize;
        while scanned < MAX_BOTS_PER_RECONCILE {
            let page = self
                .omachine
                .bots()
                .query(&BotQuery {
                    cursor: cursor.clone(),
                    limit: BOT_PAGE_LIMIT,
                    ..BotQuery::default()
                })
                .await
                .map_err(|err| MemoryError::Transport(format!("bot.query: {err}")))?;
            if page.items.is_empty() {
                break;
            }
            for bot in page.items {
                scanned += 1;
                if is_milestone_status(bot.status) {
                    self.enqueue_bot(bot.id, bot.status_note);
                }
            }
            if page.next_cursor.is_none() {
                break;
            }
            cursor = page.next_cursor;
        }
        Ok(())
    }

    async fn process_foreground_backlog(&self) -> Result<()> {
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
        &self,
        bot_id: &BotId,
        milestone_note: Option<String>,
    ) -> Result<()> {
        let bot_record = self
            .omachine
            .bots()
            .get(bot_id)
            .await
            .map_err(|err| MemoryError::Transport(format!("bot.get '{bot_id}': {err}")))?;

        let (name, role, anchor_text, status_note) = match bot_record {
            Some(rec) => {
                let anchor = rec.anchor.as_ref().map(|a| render_anchor_parts(&a.parts));
                let note = milestone_note.or(rec.status_note);
                (rec.name, rec.role, anchor, note)
            }
            None => (
                bot_id.as_str().to_owned(),
                "specialist bot".to_owned(),
                None,
                milestone_note,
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
        let access = self.acl.resolve_bot(bot_id).await?;
        let stream_key = format!("bot:{bot_id}");
        self.process_stream_backlog(&stream_key, &mode, &target, &access, Some(bot_id))
            .await
    }

    async fn process_stream_backlog(
        &self,
        stream_key: &str,
        mode: &TapeRenderMode,
        target: &ExtractionTarget,
        access: &EffectiveBankAccess,
        bot_id: Option<&BotId>,
    ) -> Result<()> {
        let last_event_id = self
            .backend
            .get_stream_cursor(stream_key)
            .await?
            .map_or(0, |c| c.last_event_id);

        let new_events = self.fetch_new_events(stream_key, last_event_id).await?;
        if new_events.is_empty() {
            return Ok(());
        }

        let prior_events = if last_event_id > 0 {
            self.omachine
                .timeline()
                .events_before(
                    stream_key,
                    Some(last_event_id.saturating_add(1)),
                    Some(PRIOR_CONTEXT_EVENTS),
                )
                .await
                .map_err(|err| {
                    MemoryError::Transport(format!("event.list(before) '{stream_key}': {err}"))
                })?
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
                break;
            }
            self.ingest_chunk(stream_key, mode, target, access, bot_id, &chunk)
                .await?;
        }
        Ok(())
    }

    async fn fetch_new_events(
        &self,
        stream_key: &str,
        last_event_id: u64,
    ) -> Result<Vec<proto::event::Event>> {
        let mut all_new = Vec::new();
        let mut cursor = last_event_id;
        loop {
            let page = self
                .omachine
                .timeline()
                .events_since(stream_key, cursor, Some(EVENT_PAGE_LIMIT))
                .await
                .map_err(|err| {
                    MemoryError::Transport(format!("event.list(since) '{stream_key}': {err}"))
                })?;
            if page.events.is_empty() {
                break;
            }
            if let Some(last) = page.events.last() {
                cursor = last.id;
            }
            all_new.extend(page.events);
            if !page.has_more || all_new.len() >= MAX_BACKLOG_EVENTS_PER_PASS {
                break;
            }
        }
        Ok(all_new)
    }

    async fn ingest_chunk(
        &self,
        stream_key: &str,
        mode: &TapeRenderMode,
        target: &ExtractionTarget,
        access: &EffectiveBankAccess,
        bot_id: Option<&BotId>,
        chunk: &FormattedTapeChunk,
    ) -> Result<()> {
        let now_ms = current_unix_ms();
        if !chunk.has_substantive_content {
            self.advance_cursor(stream_key, chunk.end_event_id, now_ms)
                .await?;
            debug!(
                stream_key = stream_key,
                end_event_id = chunk.end_event_id,
                "warm observer skipped non-substantive span (0 LLM tokens)"
            );
            return Ok(());
        }

        let query_slice = truncate_utf8_bytes(&chunk.rendered_text, PREBLOCK_QUERY_BYTES);
        let transcript_vec = self.embedder.embed_query(query_slice).await.unwrap_or(None);
        let known_entities = self
            .backend
            .find_relevant_entities(
                &chunk.rendered_text,
                transcript_vec.as_deref(),
                PREBLOCK_ENTITY_LIMIT,
            )
            .await?;

        let allowed_banks = prompt_allowed_write_banks(target, access);
        let req = build_extraction_request(
            chunk,
            mode,
            &allowed_banks,
            &known_entities,
            self.config.model.as_deref(),
        );
        // Transient LLM / guardrail failure returns Err BEFORE advancing `stream_cursors`.
        let raw_response = self.generator.generate(req).await?;
        let extracted = parse_extraction_response(&raw_response, chunk.ended_at_ms)?;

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
                now_ms,
            )
            .await?;

        self.advance_cursor(stream_key, chunk.end_event_id, now_ms)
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

    fn enqueue_bot(&mut self, bot_id: BotId, status_note: Option<String>) {
        if let Some(existing) = self.bot_notes.get_mut(&bot_id) {
            if status_note.is_some() {
                *existing = status_note;
            }
        } else {
            self.bot_notes.insert(bot_id.clone(), status_note);
            self.bot_queue.push_back(bot_id);
        }
    }

    fn debounce_duration(&self) -> Duration {
        self.debounce_override
            .unwrap_or_else(|| Duration::from_secs(self.config.warm_debounce_secs))
    }

    fn schedule_retry(&mut self) {
        let idx = usize::try_from(self.consecutive_failures)
            .unwrap_or(RETRY_BACKOFF_SECS.len() - 1)
            .min(RETRY_BACKOFF_SECS.len() - 1);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.retry_deadline = Some(Instant::now() + Duration::from_secs(RETRY_BACKOFF_SECS[idx]));
    }

    fn clear_retry(&mut self) {
        self.consecutive_failures = 0;
        self.retry_deadline = None;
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
        BotStatus::Idle | BotStatus::Closed | BotStatus::Failed
    )
}

fn earliest_deadline(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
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
