// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Core single-Bot todo state machine (`TodoService`), `<1ms` in-memory `BeforeInfer` cache,
//! per-Bot mutation serialization, lifecycle archival, and periodic retention pruning.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proto::capability::encode_remote_capability_name;
use proto::store::BotStatus;
use proto::{BotId, ExtensionConfigSnapshot, SourceId};
use sdk::{CancelToken, OMachineClient, SignalEmitRequest};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::config::TodoRuntimeConfig;
use crate::contract::{
    ArchiveReason, ExportFormat, Result, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED, SetTodoInput,
    TODO_GROUP, TOOL_SET, TOOL_UPDATE, TodoArchiveRecord, TodoClearRequest, TodoClearResponse,
    TodoConfigTestReport, TodoError, TodoExportRequest, TodoExportResponse, TodoGetRequest,
    TodoGetResponse, TodoHistoryRequest, TodoHistoryResponse, TodoItem, TodoList, TodoListRequest,
    TodoListResponse, TodoListState, TodoListSummary, TodoProgress, TodoStatusReport,
    UpdateTodoInput, normalize_goal, normalize_note, normalize_refs, normalize_title,
};
use crate::render::{render_before_infer_block, render_markdown_export};
use crate::store::TodoStore;

const PRUNE_INTERVAL: Duration = Duration::from_hours(6);
const MS_PER_DAY: i64 = 86_400_000;

/// Outcome of a Bot calling `set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetListOutcome {
    /// A non-empty list was created or replaced.
    Saved(TodoList),
    /// The list was cleared (`items: []`); contains the archived revision if a list existed.
    Cleared { archived_revision: Option<u64> },
}

/// Thread-safe domain service owning Bot todo state, cache coherence, archival, and signals.
pub struct TodoService {
    store: Arc<dyn TodoStore>,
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

    /// Replaces or clears (`items: []`) the calling Bot's todo list.
    pub async fn set_list(&self, bot_id: &BotId, input: SetTodoInput) -> Result<SetListOutcome> {
        let (cfg, _) = self.config_snapshot();
        if input.items.len() > cfg.max_items {
            return Err(TodoError::InvalidArgument(format!(
                "todo list cannot exceed {} items (got {}; configure max_items if needed)",
                cfg.max_items,
                input.items.len()
            )));
        }
        let goal = match input.goal.as_deref() {
            Some(raw) => normalize_goal(raw)?,
            None => None,
        };
        let now = now_ms();

        let lock = self.bot_lock(bot_id);
        let _guard = lock.lock().await;

        if input.items.is_empty() {
            let outcome = self
                .store
                .archive_and_delete_live(bot_id, ArchiveReason::Cleared, now)
                .await?;
            self.cache_remove(bot_id);
            let archived_revision = if let Some(archive) = outcome.archived {
                let rev = archive.revision;
                self.emit_archived_signal(&archive).await;
                Some(rev)
            } else {
                None
            };
            return Ok(SetListOutcome::Cleared { archived_revision });
        }

        let mut items = Vec::with_capacity(input.items.len());
        for (idx, draft) in input.items.into_iter().enumerate() {
            let id = u32::try_from(idx + 1).map_err(|_| {
                TodoError::InvalidArgument("item count exceeds u32 range".to_owned())
            })?;
            let title = normalize_title(&draft.title)?;
            let note = match draft.note.as_deref() {
                Some(raw) => normalize_note(raw)?,
                None => None,
            };
            let refs = normalize_refs(&draft.refs)?;
            items.push(TodoItem {
                id,
                title,
                status: draft.status,
                note,
                refs,
                updated_at_ms: now,
            });
        }

        let state = derive_active_state(&items);
        let next_item_id = u32::try_from(items.len() + 1).unwrap_or(u32::MAX);
        let candidate = TodoList {
            bot_id: bot_id.clone(),
            goal,
            revision: 0,
            state,
            next_item_id,
            items,
            created_at_ms: now,
            updated_at_ms: now,
        };

        let saved = self.store.replace_live(candidate, now).await?;
        self.cache_insert(saved.list.clone());

        if let Some(archived) = saved.archived_previous {
            self.emit_archived_signal(&archived).await;
        }
        self.emit_changed_signal(&saved.list).await;

        Ok(SetListOutcome::Saved(saved.list))
    }

    /// Updates existing items in place (preserving omitted fields) and optionally appends or
    /// inserts new items.
    pub async fn update_list(&self, bot_id: &BotId, input: UpdateTodoInput) -> Result<TodoList> {
        if input.goal.is_none() && input.updates.is_empty() && input.add.is_empty() {
            return Err(TodoError::InvalidArgument(
                "provide at least one of 'goal', 'updates', or 'add'".to_owned(),
            ));
        }

        let (cfg, _) = self.config_snapshot();
        let wire_set = self.wire_tool_name(TOOL_SET);
        let now = now_ms();

        let lock = self.bot_lock(bot_id);
        let _guard = lock.lock().await;

        let mut list = self.store.get_live(bot_id).await?.ok_or_else(|| {
            TodoError::NotFound(format!(
                "no active todo list exists yet; call `{wire_set}` first to create one"
            ))
        })?;

        // Validate updates first for duplicate and unknown IDs before mutating.
        let mut seen_ids = HashSet::with_capacity(input.updates.len());
        for patch in &input.updates {
            if !seen_ids.insert(patch.id) {
                return Err(TodoError::InvalidArgument(format!(
                    "duplicate item id #{} in updates",
                    patch.id
                )));
            }
            if !list.items.iter().any(|item| item.id == patch.id) {
                return Err(TodoError::NotFound(format!(
                    "item #{} does not exist ({}); pass valid IDs or call `{wire_set}` to replace the list",
                    patch.id,
                    format_valid_ids(&list.items)
                )));
            }
        }

        if list.items.len() + input.add.len() > cfg.max_items {
            return Err(TodoError::InvalidArgument(format!(
                "adding {} item(s) to {} existing item(s) exceeds max_items ({})",
                input.add.len(),
                list.items.len(),
                cfg.max_items
            )));
        }

        if let Some(ref raw_goal) = input.goal {
            list.goal = normalize_goal(raw_goal)?;
        }

        for patch in input.updates {
            if let Some(item) = list.items.iter_mut().find(|it| it.id == patch.id) {
                if let Some(status) = patch.status {
                    item.status = status;
                }
                if let Some(ref raw_title) = patch.title {
                    item.title = normalize_title(raw_title)?;
                }
                if let Some(ref raw_note) = patch.note {
                    item.note = normalize_note(raw_note)?;
                }
                if let Some(ref raw_refs) = patch.refs {
                    item.refs = normalize_refs(raw_refs)?;
                }
                item.updated_at_ms = now;
            }
        }

        for addition in input.add {
            let title = normalize_title(&addition.title)?;
            let note = match addition.note.as_deref() {
                Some(raw) => normalize_note(raw)?,
                None => None,
            };
            let refs = normalize_refs(&addition.refs)?;
            let new_id = list.next_item_id;
            list.next_item_id = list.next_item_id.saturating_add(1);
            let new_item = TodoItem {
                id: new_id,
                title,
                status: addition.status,
                note,
                refs,
                updated_at_ms: now,
            };
            if let Some(after_id) = addition.after_id {
                let pos = list
                    .items
                    .iter()
                    .position(|it| it.id == after_id)
                    .ok_or_else(|| {
                        TodoError::NotFound(format!(
                            "after_id #{after_id} does not exist ({})",
                            format_valid_ids(&list.items)
                        ))
                    })?;
                list.items.insert(pos + 1, new_item);
            } else {
                list.items.push(new_item);
            }
        }

        list.state = derive_active_state(&list.items);
        list.updated_at_ms = now;

        let persisted = self.store.update_live(list).await?;
        self.cache_insert(persisted.clone());
        self.emit_changed_signal(&persisted).await;
        Ok(persisted)
    }

    /// Idempotent turn-end lifecycle hook (`Signal::TurnFinished` or `BotStatus::Idle`).
    ///
    /// - `Completed` → archives (`ArchiveReason::Completed`) and clears live state.
    /// - `Active` → transitions list state to `Paused` without mutating individual item statuses.
    /// - `Paused` / absent → no-op.
    pub async fn on_bot_turn_ended(&self, bot_id: &BotId) {
        let quick_state = {
            let guard = self
                .live_cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(bot_id).map(|l| l.state)
        };
        if !matches!(
            quick_state,
            Some(TodoListState::Active | TodoListState::Completed)
        ) {
            return;
        }

        let lock = self.bot_lock(bot_id);
        let _guard = lock.lock().await;
        let now = now_ms();

        let current = match self.store.get_live(bot_id).await {
            Ok(Some(list)) => list,
            Ok(None) => {
                self.cache_remove(bot_id);
                return;
            }
            Err(err) => {
                warn!(bot_id = %bot_id, error = %err, "failed to load todo list on turn end");
                return;
            }
        };

        match current.state {
            TodoListState::Completed => {
                match self
                    .store
                    .archive_and_delete_live(bot_id, ArchiveReason::Completed, now)
                    .await
                {
                    Ok(outcome) => {
                        self.cache_remove(bot_id);
                        if let Some(archive) = outcome.archived {
                            self.emit_archived_signal(&archive).await;
                        }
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
                        now,
                    )
                    .await
                {
                    Ok(Some(paused)) => {
                        self.cache_insert(paused.clone());
                        self.emit_changed_signal(&paused).await;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(bot_id = %bot_id, error = %err, "failed to pause todo list on turn end");
                    }
                }
            }
            TodoListState::Paused => {}
        }
    }

    /// Handles `Signal::BotStatusChanged` lifecycle transitions (`Idle` and `Closed`).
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

        match self
            .store
            .archive_and_delete_live(bot_id, ArchiveReason::BotClosed, now)
            .await
        {
            Ok(outcome) => {
                self.cache_remove(bot_id);
                if let Some(archive) = outcome.archived {
                    self.emit_archived_signal(&archive).await;
                }
            }
            Err(err) => {
                warn!(bot_id = %bot_id, error = %err, "failed to reap closed bot todo list");
            }
        }
        drop(guard);
        self.evict_bot_lock(bot_id);
    }

    // ========================================================================
    // Control Plane Operations (`todo.*`)
    // ========================================================================

    /// Serves `todo.status`.
    pub async fn status(&self) -> Result<TodoStatusReport> {
        let (cfg, config_revision) = self.config_snapshot();
        let counts = self.store.counts().await?;
        let diag = self.store.diagnostics().await?;
        Ok(TodoStatusReport {
            counts,
            max_items: cfg.max_items,
            max_inject_bytes: cfg.max_inject_bytes,
            archive_retention_days: cfg.archive_retention_days,
            config_revision,
            schema_version: diag.schema_version,
            db_size_bytes: diag.db_size_bytes,
        })
    }

    /// Serves `todo.test_config` (accepts optional draft `{ "values": { ... } }` overlay).
    pub async fn test_config(&self, payload: &Value) -> Result<TodoConfigTestReport> {
        let (active_cfg, _) = self.config_snapshot();
        let candidate = if let Some(values) = payload.get("values").and_then(Value::as_object) {
            TodoRuntimeConfig::from_values(values, &active_cfg)?
        } else {
            active_cfg.validate()?;
            active_cfg
        };
        let diag = self.store.diagnostics().await?;
        Ok(TodoConfigTestReport {
            ok: true,
            summary: format!(
                "todo.db v{} healthy; max_items={}, max_inject_bytes={}, archive_retention_days={}d",
                diag.schema_version,
                candidate.max_items,
                candidate.max_inject_bytes,
                candidate.archive_retention_days,
            ),
            max_items: candidate.max_items,
            max_inject_bytes: candidate.max_inject_bytes,
            archive_retention_days: candidate.archive_retention_days,
            schema_version: diag.schema_version,
        })
    }

    /// Serves `todo.list`.
    pub async fn list_live(&self, req: &TodoListRequest) -> Result<TodoListResponse> {
        let page = self.store.list_live(req).await?;
        Ok(TodoListResponse {
            lists: page.items.iter().map(TodoListSummary::from).collect(),
            next_cursor: page.next_cursor,
        })
    }

    /// Serves `todo.get`.
    pub async fn get_live(&self, req: &TodoGetRequest) -> Result<TodoGetResponse> {
        let list = self.store.get_live(&req.bot_id).await?;
        Ok(TodoGetResponse { list })
    }

    /// Serves `todo.history`.
    pub async fn list_history(&self, req: &TodoHistoryRequest) -> Result<TodoHistoryResponse> {
        let page = self.store.list_history(req).await?;
        Ok(TodoHistoryResponse {
            archives: page.items,
            next_cursor: page.next_cursor,
        })
    }

    /// Serves `todo.clear` (operator administrative archive + clear).
    pub async fn clear_live(&self, req: &TodoClearRequest) -> Result<TodoClearResponse> {
        let lock = self.bot_lock(&req.bot_id);
        let _guard = lock.lock().await;
        let now = now_ms();

        let outcome = self
            .store
            .archive_and_delete_live(&req.bot_id, ArchiveReason::OperatorCleared, now)
            .await?;
        self.cache_remove(&req.bot_id);

        let (cleared, archive_id) = if let Some(archive) = outcome.archived {
            let id = archive.archive_id.clone();
            self.emit_archived_signal(&archive).await;
            (true, Some(id))
        } else {
            (false, None)
        };
        Ok(TodoClearResponse {
            bot_id: req.bot_id.clone(),
            cleared,
            archive_id,
        })
    }

    /// Serves `todo.export`.
    pub async fn export(&self, req: &TodoExportRequest) -> Result<TodoExportResponse> {
        let live_page = self
            .store
            .list_live(&TodoListRequest {
                state: None,
                bot_id: req.bot_id.clone(),
                limit: Some(crate::contract::MAX_LIST_LIMIT),
                cursor: None,
            })
            .await?;
        let history_items = if req.include_history {
            self.store
                .list_history(&TodoHistoryRequest {
                    bot_id: req.bot_id.clone(),
                    reason: None,
                    limit: Some(crate::contract::MAX_LIST_LIMIT),
                    cursor: None,
                })
                .await?
                .items
        } else {
            Vec::new()
        };

        let content = match req.format {
            ExportFormat::Json => serde_json::to_string_pretty(&json!({
                "live": live_page.items,
                "history": history_items,
            }))
            .map_err(|err| TodoError::Internal(format!("serialize todo export: {err}")))?,
            ExportFormat::Markdown => {
                render_markdown_export(&live_page.items, &history_items, req.include_history)
            }
        };

        Ok(TodoExportResponse {
            format: req.format,
            live_count: live_page.items.len(),
            history_count: history_items.len(),
            content,
        })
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

    // ========================================================================
    // Internal Cache, Locks, & Signals
    // ========================================================================

    fn bot_lock(&self, bot_id: &BotId) -> Arc<Mutex<()>> {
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

    fn evict_bot_lock(&self, bot_id: &BotId) {
        let mut guard = self
            .bot_locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.get(bot_id).is_some_and(|m| Arc::strong_count(m) == 1) {
            guard.remove(bot_id);
        }
    }

    fn cache_insert(&self, list: TodoList) {
        self.live_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(list.bot_id.clone(), list);
    }

    fn cache_remove(&self, bot_id: &BotId) {
        self.live_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bot_id);
    }

    async fn emit_changed_signal(&self, list: &TodoList) {
        let progress = list.progress();
        let payload = json!({
            "bot_id": list.bot_id,
            "revision": list.revision,
            "state": list.state,
            "goal": list.goal,
            "done_count": progress.done,
            "finished_count": progress.finished(),
            "total_count": progress.total,
            "remaining_count": progress.remaining(),
            "current_item": list.current_item_title(),
        });
        self.emit_custom_signal(SIGNAL_LIST_CHANGED, payload).await;
    }

    async fn emit_archived_signal(&self, archive: &TodoArchiveRecord) {
        let progress = archive.progress();
        let payload = json!({
            "archive_id": archive.archive_id,
            "bot_id": archive.bot_id,
            "revision": archive.revision,
            "reason": archive.reason,
            "goal": archive.goal,
            "done_count": progress.done,
            "finished_count": progress.finished(),
            "total_count": progress.total,
        });
        self.emit_custom_signal(SIGNAL_LIST_ARCHIVED, payload).await;
    }

    async fn emit_custom_signal(&self, name: &str, payload: Value) {
        let req = SignalEmitRequest::new(name, payload);
        if let Err(err) = self.omachine.signals().emit(&req).await {
            debug!(signal = name, error = %err, "failed to emit todo custom signal");
        }
    }
}

fn derive_active_state(items: &[TodoItem]) -> TodoListState {
    if TodoProgress::from_items(items).is_all_terminal() {
        TodoListState::Completed
    } else {
        TodoListState::Active
    }
}

fn format_valid_ids(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "list is empty".to_owned();
    }
    let ids = items
        .iter()
        .map(|it| format!("#{}", it.id))
        .collect::<Vec<_>>()
        .join(", ");
    format!("valid IDs: {ids}")
}

/// Returns current UTC epoch milliseconds.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
