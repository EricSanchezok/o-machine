// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durable persistence boundary (`TodoStore`) and default SWMR WAL SQLite backend
//! (`SqliteTodoStore`).

mod migrations;
mod sqlite;

use async_trait::async_trait;
use proto::BotId;

use crate::contract::{
    ArchiveReason, Result, TodoArchiveRecord, TodoCounts, TodoHistoryListRequest, TodoList,
    TodoListRequest, TodoListState,
};

pub use sqlite::SqliteTodoStore;

/// Paginated page of live [`TodoList`]s returned by [`TodoStore::list_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoListPage {
    /// Matching live lists ordered newest-first `(updated_at_ms DESC, bot_id DESC)`.
    pub items: Vec<TodoList>,
    /// Opaque continuation cursor when more pages remain.
    pub next_cursor: Option<String>,
}

/// Paginated page of [`TodoArchiveRecord`]s returned by [`TodoStore::list_history`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoHistoryPage {
    /// Matching archived snapshots ordered newest-first `(archived_at_ms DESC, archive_id DESC)`.
    pub items: Vec<TodoArchiveRecord>,
    /// Opaque continuation cursor when more pages remain.
    pub next_cursor: Option<String>,
}

/// Low-level SQLite storage health telemetry surfaced in `todo.status` and `todo.test_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreDiagnostics {
    /// Active `PRAGMA user_version` schema version.
    pub schema_version: u32,
    /// Current on-disk size of `todo.db` in bytes.
    pub db_size_bytes: u64,
}

/// Outcome of atomically archiving and removing a Bot's live todo list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLiveOutcome {
    /// Archived record written to `todo_history`, or `None` if no live list existed.
    pub archived: Option<TodoArchiveRecord>,
}

/// Outcome of atomically saving a newly created/replaced list while archiving any predecessor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceLiveOutcome {
    /// Persisted active/completed list with its assigned monotonic `revision`.
    pub list: TodoList,
    /// Previously active list archived under `ArchiveReason::Replaced`, if one existed.
    pub archived_previous: Option<TodoArchiveRecord>,
}

/// Async storage abstraction owning `todo_lists`, `bot_revisions`, and `todo_history`.
#[async_trait]
pub trait TodoStore: Send + Sync {
    /// Loads every currently persisted live list (used once at startup to warm the `<1ms` cache).
    async fn load_all_live(&self) -> Result<Vec<TodoList>>;

    /// Fetches the current live list for `bot_id`, if any.
    async fn get_live(&self, bot_id: &BotId) -> Result<Option<TodoList>>;

    /// Atomically verifies optional `expected_revision` CAS (`Some(0)` = expect absent),
    /// allocates the next monotonic per-Bot `revision`, archives any prior live list under
    /// `ArchiveReason::Replaced`, and persists `list`.
    async fn replace_live(
        &self,
        list: TodoList,
        expected_revision: Option<u64>,
        now_ms: i64,
    ) -> Result<ReplaceLiveOutcome>;

    /// Atomically verifies optional `expected_revision` CAS and updates an existing live list
    /// in place, advancing its per-Bot `revision`.
    async fn update_live(&self, list: TodoList, expected_revision: Option<u64>)
    -> Result<TodoList>;

    /// Transitions a live list's `state` (e.g. `Active -> Paused`) without bumping `revision` or
    /// mutating items, returning the updated list if the transition applied.
    async fn transition_live_state(
        &self,
        bot_id: &BotId,
        expected: TodoListState,
        next: TodoListState,
        updated_by: &str,
        now_ms: i64,
    ) -> Result<Option<TodoList>>;

    /// Atomically verifies optional `expected_revision` CAS, removes `bot_id`'s live list
    /// (if present), and writes an immutable archive row.
    async fn archive_and_delete_live(
        &self,
        bot_id: &BotId,
        reason: ArchiveReason,
        updated_by: &str,
        expected_revision: Option<u64>,
        now_ms: i64,
    ) -> Result<ArchiveLiveOutcome>;

    /// Queries live lists with filtering (`state`, `bot_id`, `bot_ids`, `has_blocked`) and cursor pagination.
    async fn list_live(&self, req: &TodoListRequest) -> Result<TodoListPage>;

    /// Queries immutable archived history newest-first with cursor pagination.
    async fn list_history(&self, req: &TodoHistoryListRequest) -> Result<TodoHistoryPage>;

    /// Fetches one archived snapshot by `archive_id`.
    async fn get_history(&self, archive_id: &str) -> Result<Option<TodoArchiveRecord>>;

    /// Fetches the single most recent archived snapshot for `bot_id`.
    async fn get_latest_history(&self, bot_id: &BotId) -> Result<Option<TodoArchiveRecord>>;

    /// Counts live lists by state plus total archived snapshots.
    async fn counts(&self) -> Result<TodoCounts>;

    /// Deletes archived history rows older than `cutoff_ms`, returning the deleted row count.
    async fn prune_history_before(&self, cutoff_ms: i64) -> Result<u64>;

    /// Probes storage readability and reports schema version + file size.
    async fn diagnostics(&self) -> Result<StoreDiagnostics>;
}
