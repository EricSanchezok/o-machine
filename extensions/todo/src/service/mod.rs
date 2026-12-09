// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Core single-Bot todo state machine (`TodoService`), `<1ms` in-memory `BeforeInfer` cache,
//! per-Bot mutation serialization, lifecycle archival, periodic retention pruning, and typed
//! `SignalBus` event emission.

mod mutations;
mod queries;

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proto::capability::encode_remote_capability_name;
use proto::store::BotStatus;
use proto::{BotId, ExtensionConfigSnapshot, SourceId};
use sdk::{CancelToken, OMachineClient, SignalEmitRequest};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::config::TodoRuntimeConfig;
use crate::contract::{
    ArchiveReason, MAX_SIGNAL_EMBEDDED_LIST_BYTES, Result, SIGNAL_LIST_ARCHIVED,
    SIGNAL_LIST_CHANGED, TODO_GROUP, TOOL_SET, TOOL_UPDATE, TodoArchiveRecord, TodoChangeKind,
    TodoList, TodoListArchivedSignal, TodoListChangedSignal, TodoListState,
};
use crate::render::render_before_infer_block;
use crate::store::TodoStore;

pub use mutations::TodoSetOutcome;

const PRUNE_INTERVAL: Duration = Duration::from_hours(6);
const MS_PER_DAY: i64 = 86_400_000;
const SYSTEM_LIFECYCLE_ACTOR: &str = "system:lifecycle";

/// Thread-safe domain service owning Bot todo state, cache coherence, archival, and signals.
pub struct TodoService {
    pub(super) store: Arc<dyn TodoStore>,
    omachine: OMachineClient,
    own_source_id: SourceId,
    fallback_config: TodoRuntimeConfig,
    live_config: RwLock<(TodoRuntimeConfig, u64)>,
    live_cache: RwLock<HashMap<BotId, TodoList>>,
    bot_locks: RwLock<HashMap<BotId, Arc<Mutex<()>>>>,
    shutdown_token: CancelToken,
    prune_task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for TodoService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TodoService")
            .field("own_source_id", &self.own_source_id)
            .finish_non_exhaustive()
    }
}

impl TodoService {
    /// Initializes [`TodoService`], warms its in-memory `BeforeInfer` cache from `store`,
    /// performs an initial retention sweep, and spawns the background pruning task.
    pub async fn spawn(
        store: Arc<dyn TodoStore>,
        omachine: OMachineClient,
        own_source_id: SourceId,
        fallback_config: TodoRuntimeConfig,
    ) -> Result<Arc<Self>> {
        fallback_config.validate()?;
        let live_lists = store.load_all_live().await?;
        let mut cache = HashMap::with_capacity(live_lists.len());
        for list in live_lists {
            cache.insert(list.bot_id.clone(), list);
        }

        let service = Arc::new(Self {
            store,
            omachine,
            own_source_id,
            fallback_config: fallback_config.clone(),
            live_config: RwLock::new((fallback_config, 0)),
            live_cache: RwLock::new(cache),
            bot_locks: RwLock::new(HashMap::new()),
            shutdown_token: CancelToken::new(),
            prune_task: Mutex::new(None),
        });

        service.prune_expired_history().await;

        let weak = Arc::downgrade(&service);
        let cancel = service.shutdown_token.clone();
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PRUNE_INTERVAL);
            ticker.tick().await;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        let Some(svc) = weak.upgrade() else {
                            break;
                        };
                        svc.prune_expired_history().await;
                    }
                }
            }
        });
        *service.prune_task.lock().await = Some(handle);

        Ok(service)
    }

    /// Stops background maintenance tasks cleanly.
    pub async fn shutdown(&self) {
        self.shutdown_token.cancel();
        let handle = self.prune_task.lock().await.take();
        if let Some(task) = handle {
            let _ = task.await;
        }
    }

    /// Returns this extension instance's authoritative `SourceId`.
    #[inline]
    #[must_use]
    pub fn own_source_id(&self) -> &SourceId {
        &self.own_source_id
    }

    /// Returns the wire-encoded capability name for a raw tool inside group `"todo"`.
    #[must_use]
    pub fn wire_tool_name(&self, raw_tool: &str) -> String {
        encode_remote_capability_name(&self.own_source_id, TODO_GROUP, raw_tool)
    }

    /// Returns a snapshot of the active runtime configuration and host revision.
    #[must_use]
    pub fn config_snapshot(&self) -> (TodoRuntimeConfig, u64) {
        self.live_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Reconciles a hot-reloaded host declarative config snapshot.
    pub fn apply_config_snapshot(&self, snapshot: &ExtensionConfigSnapshot) {
        match TodoRuntimeConfig::from_snapshot(snapshot, &self.fallback_config) {
            Ok(cfg) => {
                let mut guard = self
                    .live_config
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = (cfg, snapshot.revision);
                debug!(
                    revision = snapshot.revision,
                    "reconciled hot todo configuration"
                );
            }
            Err(err) => {
                warn!(
                    revision = snapshot.revision,
                    error = %err,
                    "ignored invalid host config snapshot for todo extension"
                );
            }
        }
    }

    /// Sub-millisecond in-memory `BeforeInfer` projection for a single specialist `Bot`.
    ///
    /// Performs zero SQLite I/O and returns `None` when the Bot has no live todo list.
    #[must_use]
    pub fn render_bot_awareness(&self, bot_id: &BotId, remaining_bytes: usize) -> Option<String> {
        let (cfg, _) = self.config_snapshot();
        let budget = remaining_bytes.min(cfg.max_inject_bytes);
        if budget == 0 {
            return None;
        }
        let list = {
            let guard = self
                .live_cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(bot_id).cloned()?
        };
        let wire_update = self.wire_tool_name(TOOL_UPDATE);
        let wire_set = self.wire_tool_name(TOOL_SET);
        render_before_infer_block(&list, budget, &wire_update, &wire_set)
    }

    /// Idempotent turn-end lifecycle hook (`Signal::TurnFinished` or `BotStatus::Idle`).
    ///
    /// - `Completed` → archives (`ArchiveReason::Completed`) and clears live state.
    /// - `Active` → transitions list state to `Paused` without mutating individual item statuses.
    /// - `Paused` / absent → no-op.
    pub async fn on_bot_turn_ended(&self, bot_id: &BotId) {
        if self.can_skip_turn_end(bot_id) {
            return;
        }

        let lock = self.bot_lock(bot_id);
        let guard = lock.lock().await;
        let now = now_ms();

        let current = match self.store.get_live(bot_id).await {
            Ok(Some(list)) => list,
            Ok(None) => {
                self.cache_remove(bot_id);
                drop(guard);
                drop(lock);
                self.evict_bot_lock(bot_id);
                return;
            }
            Err(err) => {
                warn!(bot_id = %bot_id, error = %err, "failed to load todo list on turn end");
                return;
            }
        };

        let mut archived_to_emit = None;
        let mut paused_to_emit = None;
        let mut should_evict_lock = false;

        match current.state {
            TodoListState::Completed => {
                match self
                    .store
                    .archive_and_delete_live(
                        bot_id,
                        ArchiveReason::Completed,
                        SYSTEM_LIFECYCLE_ACTOR,
                        None,
                        now,
                    )
                    .await
                {
                    Ok(archived) => {
                        self.cache_remove(bot_id);
                        archived_to_emit = archived;
                        should_evict_lock = true;
                    }
                    Err(err) => {
                        warn!(bot_id = %bot_id, error = %err, "failed to archive completed todo list");
                    }
                }
            }
            TodoListState::Active => {
                match self
                    .store
                    .transition_live_state(
                        bot_id,
                        TodoListState::Active,
                        TodoListState::Paused,
                        SYSTEM_LIFECYCLE_ACTOR,
                        now,
                    )
                    .await
                {
                    Ok(Some(paused)) => {
                        self.cache_insert(paused.clone());
                        paused_to_emit = Some(paused);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(bot_id = %bot_id, error = %err, "failed to pause todo list on turn end");
                    }
                }
            }
            TodoListState::Paused => {}
        }

        // Release per-Bot mutex BEFORE evicting idle lock or emitting outbound HTTP signals.
        drop(guard);
        drop(lock);
        if should_evict_lock {
            self.evict_bot_lock(bot_id);
        }

        if let Some(archive) = archived_to_emit {
            self.emit_archived_signal(&archive).await;
        }
        if let Some(paused) = paused_to_emit {
            self.emit_changed_signal(&paused, TodoChangeKind::Paused, Vec::new())
                .await;
        }
    }

    /// Fast-path skip only when neither the live cache nor an in-flight per-Bot lock exists,
    /// avoiding a race where a concurrent `set_list` has not yet populated `live_cache`.
    fn can_skip_turn_end(&self, bot_id: &BotId) -> bool {
        let quick_state = self
            .live_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(bot_id)
            .map(|l| l.state);
        let has_lock = self
            .bot_locks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(bot_id);
        !has_lock
            && !matches!(
                quick_state,
                Some(TodoListState::Active | TodoListState::Completed)
            )
    }

    /// Handles `Signal::BotStatusChanged` lifecycle transitions (`Idle`, `Failed`, `Cancelled`, `Closed`).
    pub async fn on_bot_status_changed(&self, bot_id: &BotId, status: BotStatus) {
        match status {
            BotStatus::Idle | BotStatus::Failed | BotStatus::Cancelled => {
                self.on_bot_turn_ended(bot_id).await;
            }
            BotStatus::Closed => {
                self.reap_closed_bot(bot_id).await;
            }
            BotStatus::Running => {}
        }
    }

    async fn reap_closed_bot(&self, bot_id: &BotId) {
        let lock = self.bot_lock(bot_id);
        let guard = lock.lock().await;
        let now = now_ms();

        let archived_to_emit = match self
            .store
            .archive_and_delete_live(
                bot_id,
                ArchiveReason::BotClosed,
                SYSTEM_LIFECYCLE_ACTOR,
                None,
                now,
            )
            .await
        {
            Ok(archived) => {
                self.cache_remove(bot_id);
                archived
            }
            Err(err) => {
                warn!(bot_id = %bot_id, error = %err, "failed to reap closed bot todo list");
                None
            }
        };

        drop(guard);
        drop(lock);
        self.evict_bot_lock(bot_id);

        if let Some(archive) = archived_to_emit {
            self.emit_archived_signal(&archive).await;
        }
    }

    /// Returns the number of per-Bot mutex entries currently retained in memory.
    #[must_use]
    pub fn tracked_lock_count(&self) -> usize {
        self.bot_locks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Prunes archived snapshots older than the configured `archive_retention_days`.
    pub async fn prune_expired_history(&self) {
        let (cfg, _) = self.config_snapshot();
        let retention_ms = i64::from(cfg.archive_retention_days).saturating_mul(MS_PER_DAY);
        let cutoff_ms = now_ms().saturating_sub(retention_ms);
        match self.store.prune_history_before(cutoff_ms).await {
            Ok(deleted) if deleted > 0 => {
                debug!(deleted, "pruned expired todo_history rows");
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "failed to prune expired todo_history rows");
            }
        }
    }

    pub(super) fn bot_lock(&self, bot_id: &BotId) -> Arc<Mutex<()>> {
        if let Some(existing) = self
            .bot_locks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(bot_id)
            .cloned()
        {
            return existing;
        }
        let mut guard = self
            .bot_locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            guard
                .entry(bot_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub(super) fn evict_bot_lock(&self, bot_id: &BotId) {
        let mut guard = self
            .bot_locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.get(bot_id).is_some_and(|m| Arc::strong_count(m) == 1) {
            guard.remove(bot_id);
        }
    }

    pub(super) fn cache_insert(&self, list: TodoList) {
        self.live_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(list.bot_id.clone(), list);
    }

    pub(super) fn cache_remove(&self, bot_id: &BotId) {
        self.live_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bot_id);
    }

    pub(super) async fn emit_changed_signal(
        &self,
        list: &TodoList,
        change_kind: TodoChangeKind,
        changed_item_ids: Vec<u32>,
    ) {
        let signal = build_changed_signal(list, change_kind, changed_item_ids);
        match serde_json::to_value(&signal) {
            Ok(payload) => self.emit_custom_signal(SIGNAL_LIST_CHANGED, payload).await,
            Err(err) => debug!(error = %err, "failed to serialize todo.list.changed signal"),
        }
    }

    pub(super) async fn emit_archived_signal(&self, archive: &TodoArchiveRecord) {
        let signal = build_archived_signal(archive);
        match serde_json::to_value(&signal) {
            Ok(payload) => self.emit_custom_signal(SIGNAL_LIST_ARCHIVED, payload).await,
            Err(err) => debug!(error = %err, "failed to serialize todo.list.archived signal"),
        }
    }

    async fn emit_custom_signal(&self, name: &str, payload: serde_json::Value) {
        let req = SignalEmitRequest::new(name, payload);
        if let Err(err) = self.omachine.signals().emit(&req).await {
            debug!(signal = name, error = %err, "failed to emit todo custom signal");
        }
    }
}

/// Constructs a typed [`TodoListChangedSignal`], embedding the full `list` whenever its serialized
/// JSON fits safely under [`MAX_SIGNAL_EMBEDDED_LIST_BYTES`] (`48 KiB`).
#[must_use]
pub fn build_changed_signal(
    list: &TodoList,
    change_kind: TodoChangeKind,
    changed_item_ids: Vec<u32>,
) -> TodoListChangedSignal {
    let progress = list.progress();
    let embedded_list = serde_json::to_vec(list)
        .ok()
        .filter(|bytes| bytes.len() <= MAX_SIGNAL_EMBEDDED_LIST_BYTES)
        .map(|_| list.clone());

    TodoListChangedSignal {
        bot_id: list.bot_id.clone(),
        revision: list.revision,
        change_kind,
        state: list.state,
        updated_by: list.updated_by.clone(),
        goal: list.goal.clone(),
        done_count: progress.done,
        finished_count: progress.finished(),
        blocked_count: progress.blocked,
        has_blocked: progress.has_blocked(),
        total_count: progress.total,
        remaining_count: progress.remaining(),
        current_item: list.current_item_title().map(str::to_owned),
        changed_item_ids,
        list: embedded_list,
    }
}

/// Constructs a typed [`TodoListArchivedSignal`] from an archived snapshot.
#[must_use]
pub fn build_archived_signal(archive: &TodoArchiveRecord) -> TodoListArchivedSignal {
    let progress = archive.progress();
    TodoListArchivedSignal {
        archive_id: archive.archive_id.clone(),
        bot_id: archive.bot_id.clone(),
        revision: archive.revision,
        reason: archive.reason,
        updated_by: archive.updated_by.clone(),
        goal: archive.goal.clone(),
        done_count: progress.done,
        finished_count: progress.finished(),
        blocked_count: progress.blocked,
        total_count: progress.total,
    }
}

/// Returns current UTC epoch milliseconds (internal to `om-ext-todo`).
#[must_use]
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
