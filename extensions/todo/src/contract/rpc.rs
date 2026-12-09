// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lossless Control Plane RPC DTOs (`todo.*`) and strongly typed `SignalBus` event payloads
//! (`todo.list.changed`, `todo.list.archived`) shared symmetrically by `oms-ext-todo`, `om-todo`,
//! sibling extensions, and GUI clients.

use proto::BotId;
use serde::{Deserialize, Serialize};

use super::{
    ArchiveReason, TodoArchiveRecord, TodoItem, TodoItemDraft, TodoItemInsertion, TodoItemPatch,
    TodoList, TodoListState, TodoProgress,
};

/// Export serialization format supported by `todo.export`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Structured JSON document.
    #[default]
    Json,
    /// Human-readable Markdown report.
    Markdown,
}

/// Granular reason emitted in [`TodoListChangedSignal`] so UIs and `scheduler` signal watches
/// can react to exact transitions without fetching extra state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoChangeKind {
    /// First live list created for this Bot (no prior live list existed).
    Created,
    /// Existing live list replaced via `set`.
    Replaced,
    /// Existing live list updated in place via `update`.
    Updated,
    /// Active unfinished list transitioned to `paused` at turn end.
    Paused,
    /// Mutation caused every item to reach a terminal state (`done` / `skipped`).
    Completed,
}

impl TodoChangeKind {
    /// Stable lowercase wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Replaced => "replaced",
            Self::Updated => "updated",
            Self::Paused => "paused",
            Self::Completed => "completed",
        }
    }
}

/// Aggregate live and archived counts returned by `todo.status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoCounts {
    /// Live lists in [`TodoListState::Active`].
    pub active: u64,
    /// Live lists in [`TodoListState::Paused`].
    pub paused: u64,
    /// Live lists in [`TodoListState::Completed`] (awaiting turn-end archival).
    pub completed: u64,
    /// Total archived snapshots stored in `todo_history`.
    pub archived: u64,
}

/// Response payload for `todo.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoStatusReport {
    /// Current live and archived list counts.
    pub counts: TodoCounts,
    /// Effective hot-reloaded `max_items` ceiling.
    pub max_items: usize,
    /// Effective hot-reloaded `max_inject_bytes` ceiling.
    pub max_inject_bytes: usize,
    /// Effective hot-reloaded `archive_retention_days` window.
    pub archive_retention_days: u32,
    /// Active host declarative configuration revision (`0` when running on standalone fallback).
    pub config_revision: u64,
    /// SQLite schema version of `todo.db`.
    pub schema_version: u32,
    /// Current on-disk size of `todo.db` in bytes.
    pub db_size_bytes: u64,
}

/// Response payload for `todo.test_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoConfigTestReport {
    /// Whether configuration and SQLite storage passed all checks.
    pub ok: bool,
    /// Concise summary suitable for `om ext config todo test`.
    pub summary: String,
    /// Validated `max_items` value.
    pub max_items: usize,
    /// Validated `max_inject_bytes` value.
    pub max_inject_bytes: usize,
    /// Validated `archive_retention_days` value.
    pub archive_retention_days: u32,
    /// Active SQLite schema version.
    pub schema_version: u32,
}

/// Request payload for `todo.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoListRequest {
    /// Optional lifecycle state filter (`active`, `paused`, or `completed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<TodoListState>,
    /// Optional exact `BotId` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Optional batch `BotId` filter (up to `100` IDs) for grouped Bot dashboards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_ids: Vec<BotId>,
    /// Optional filter selecting lists with (`true`) or without (`false`) any blocked items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_blocked: Option<bool>,
    /// When `true`, embeds full `items` inside each summary for single-RPC expanded dashboards.
    #[serde(default)]
    pub include_items: bool,
    /// Maximum number of lists to return (`1..=100`, default `20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Opaque pagination cursor from a previous response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Summary view of one live todo list returned by `todo.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoListSummary {
    /// Owning `BotId`.
    pub bot_id: BotId,
    /// Optional one-line goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Current monotonic revision.
    pub revision: u64,
    /// Current lifecycle state.
    pub state: TodoListState,
    /// Canonical actor label that performed the latest mutation.
    pub updated_by: String,
    /// Aggregate item counts.
    pub progress: TodoProgress,
    /// Title of the active/next unfinished item, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_item: Option<String>,
    /// Embedded checklist items when `include_items == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<TodoItem>>,
    /// Creation timestamp in UTC epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in UTC epoch milliseconds.
    pub updated_at_ms: i64,
}

impl TodoListSummary {
    /// Projects a [`TodoList`] into a summary row, optionally embedding its full `items`.
    #[must_use]
    pub fn from_list(list: &TodoList, include_items: bool) -> Self {
        Self {
            bot_id: list.bot_id.clone(),
            goal: list.goal.clone(),
            revision: list.revision,
            state: list.state,
            updated_by: list.updated_by.clone(),
            progress: list.progress(),
            current_item: list.current_item_title().map(str::to_owned),
            items: include_items.then(|| list.items.clone()),
            created_at_ms: list.created_at_ms,
            updated_at_ms: list.updated_at_ms,
        }
    }
}

impl From<&TodoList> for TodoListSummary {
    fn from(list: &TodoList) -> Self {
        Self::from_list(list, false)
    }
}

/// Response payload for `todo.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoListResponse {
    /// Matching live todo lists ordered by `(updated_at_ms DESC, bot_id DESC)`.
    pub lists: Vec<TodoListSummary>,
    /// Opaque cursor for the next page, if more lists exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

const fn default_true() -> bool {
    true
}

/// Request payload for `todo.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoGetRequest {
    /// Target `BotId`.
    pub bot_id: BotId,
    /// When `true` (default) and no live list exists, also returns the Bot's most recent archived snapshot.
    #[serde(default = "default_true")]
    pub include_last_archive: bool,
}

impl TodoGetRequest {
    /// Creates a `todo.get` request with `include_last_archive = true`.
    #[must_use]
    pub const fn new(bot_id: BotId) -> Self {
        Self {
            bot_id,
            include_last_archive: true,
        }
    }
}

/// Response payload for `todo.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoGetResponse {
    /// Live todo list for `bot_id`, or `None` when the Bot currently has no live list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<TodoList>,
    /// Most recent archived snapshot for `bot_id` (populated when `list` is `None` and
    /// `include_last_archive == true`) so UIs smoothly display just-completed runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_archive: Option<TodoArchiveRecord>,
}

/// Request payload for `todo.set` (Control Plane write with optional optimistic CAS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoSetRequest {
    /// Target `BotId`.
    pub bot_id: BotId,
    /// Optional optimistic concurrency guard: fails with `conflict` unless current live revision
    /// equals `expected_revision` (pass `Some(0)` to require no existing live list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    /// Optional one-line overarching task goal (`<= 200` chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Ordered checklist items (`[]` clears and archives any live list).
    pub items: Vec<TodoItemDraft>,
}

/// Response payload for `todo.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoSetResponse {
    /// Newly persisted live list, or `None` when `items` was empty (`cleared == true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<TodoList>,
    /// `true` when `items` was empty and any live list was cleared.
    pub cleared: bool,
    /// Archive ID of the replaced or cleared predecessor list, if one existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_previous_id: Option<String>,
}

/// Request payload for `todo.update` (Control Plane partial update with optional optimistic CAS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoUpdateRequest {
    /// Target `BotId`.
    pub bot_id: BotId,
    /// Optional optimistic concurrency guard: fails with `conflict` unless current live revision
    /// equals `expected_revision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    /// Optional replacement goal (`""` clears; omit to preserve).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Batch of in-place item patches keyed by `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<TodoItemPatch>,
    /// Optional new items to append or insert after an existing item ID.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<TodoItemInsertion>,
}

/// Response payload for `todo.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoUpdateResponse {
    /// Updated authoritative live list.
    pub list: TodoList,
}

/// Request payload for `todo.clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoClearRequest {
    /// Target `BotId` whose live list should be archived and cleared.
    pub bot_id: BotId,
    /// Optional optimistic concurrency guard: fails with `conflict` unless current live revision
    /// equals `expected_revision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// Response payload for `todo.clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoClearResponse {
    /// Target `BotId`.
    pub bot_id: BotId,
    /// `true` when a live list existed and was archived; `false` when already empty.
    pub cleared: bool,
    /// Archive identifier when `cleared == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_id: Option<String>,
}

/// Request payload for `todo.history.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoHistoryListRequest {
    /// Optional exact `BotId` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Optional archival reason filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ArchiveReason>,
    /// Maximum archived snapshots to return (`1..=100`, default `20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Opaque pagination cursor from a previous response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Response payload for `todo.history.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoHistoryListResponse {
    /// Archived snapshots ordered by `(archived_at_ms DESC, archive_id DESC)`.
    pub archives: Vec<TodoArchiveRecord>,
    /// Opaque cursor for the next page, if more snapshots exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Request payload for `todo.history.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoHistoryGetRequest {
    /// Target archive identifier (`tda_<hex>`).
    pub archive_id: String,
}

/// Response payload for `todo.history.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoHistoryGetResponse {
    /// Matching archived snapshot, or `None` if expired or unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<TodoArchiveRecord>,
}

/// Request payload for `todo.export`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoExportRequest {
    /// Optional exact `BotId` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Include archived history snapshots in addition to live lists (default `false`).
    #[serde(default)]
    pub include_history: bool,
    /// Output format (`json` or `markdown`).
    #[serde(default)]
    pub format: ExportFormat,
}

/// Response payload for `todo.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoExportResponse {
    /// Format used to encode `content`.
    pub format: ExportFormat,
    /// Number of live lists included.
    pub live_count: usize,
    /// Number of archived lists included.
    pub history_count: usize,
    /// `true` when either live or history records exceeded `MAX_EXPORT_RECORDS` (`1000`).
    pub truncated: bool,
    /// Rendered JSON or Markdown document.
    pub content: String,
}

// ============================================================================
// Strongly Typed `SignalBus` Payloads (`todo.list.changed`, `todo.list.archived`)
// ============================================================================

/// Typed payload emitted on `todo.list.changed`.
///
/// Designed simultaneously for zero-N+1 GUI rendering (via embedded `list`) and shallow dot-path
/// `extensions/scheduler` `payload_match` watches (`has_blocked`, `state`, `change_kind`, `bot_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoListChangedSignal {
    /// Owning `BotId`.
    pub bot_id: BotId,
    /// Current monotonic revision.
    pub revision: u64,
    /// Exact transition kind (`created`, `replaced`, `updated`, `paused`, or `completed`).
    pub change_kind: TodoChangeKind,
    /// Current lifecycle state (`active`, `paused`, or `completed`).
    pub state: TodoListState,
    /// Actor label that triggered this change (enables sibling extensions to ignore self-echoes).
    pub updated_by: String,
    /// Optional overarching task goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Count of `done` items.
    pub done_count: usize,
    /// Count of terminal (`done` + `skipped`) items.
    pub finished_count: usize,
    /// Count of `blocked` items.
    pub blocked_count: usize,
    /// `true` when `blocked_count > 0` (direct `payload_match` target for alerting/watches).
    pub has_blocked: bool,
    /// Total item count.
    pub total_count: usize,
    /// Remaining unfinished (`pending` + `in_progress` + `blocked`) item count.
    pub remaining_count: usize,
    /// Title of the active/next unfinished item, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_item: Option<String>,
    /// Specific item IDs touched or inserted by this mutation (empty on `paused`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_item_ids: Vec<u32>,
    /// Full live [`TodoList`] for zero-round-trip UI updates (omitted only if payload > 48 KiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<TodoList>,
}

/// Typed payload emitted on `todo.list.archived`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoListArchivedSignal {
    /// Unique archive identifier (`tda_<hex>`), queryable via `todo.history.get`.
    pub archive_id: String,
    /// Owning `BotId`.
    pub bot_id: BotId,
    /// Final revision number of the archived list.
    pub revision: u64,
    /// Archival reason.
    pub reason: ArchiveReason,
    /// Actor label that triggered archival.
    pub updated_by: String,
    /// Optional overarching task goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Count of `done` items.
    pub done_count: usize,
    /// Count of terminal (`done` + `skipped`) items.
    pub finished_count: usize,
    /// Count of `blocked` items.
    pub blocked_count: usize,
    /// Total item count.
    pub total_count: usize,
}
