// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable domain contracts, constants, validators, Control Plane DTOs, and error types
//! shared symmetrically between `oms-ext-todo` (`host`), `om-todo` (`client`), and external SDK
//! consumers.

use std::collections::HashSet;
use std::fmt;

use proto::BotId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical extension identifier (`extensions/todo/extension.toml`).
pub const TODO_EXTENSION_ID: &str = "todo";
/// Canonical Bot-only capability group name (`ext_todo_todo__*` under default `ext:todo` source).
pub const TODO_GROUP: &str = "todo";
/// Raw capability name for replacing or clearing a Bot's todo list.
pub const TOOL_SET: &str = "set";
/// Raw capability name for updating existing items and optionally adding new items.
pub const TOOL_UPDATE: &str = "update";
/// Canonical `BeforeInfer` hook identifier.
pub const HOOK_TODO_AWARENESS: &str = "todo_awareness";

/// Control Plane namespace and protocol interface name (`todo.*`).
pub const TODO_CONTROL_NAMESPACE: &str = "todo";
/// Control Plane protocol interface identifier (`ControlServiceSpec.interface`).
pub const TODO_CONTROL_INTERFACE: &str = "todo";

/// Control action: daemon status, active/paused/archived counts, and SQLite diagnostics.
pub const CONTROL_STATUS: &str = "status";
/// Control action: configuration and SQLite health probe (`om ext config todo test`).
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// Control action: list active/paused todo lists across Bots.
pub const CONTROL_LIST: &str = "list";
/// Control action: fetch a single Bot's active/paused/completed todo list.
pub const CONTROL_GET: &str = "get";
/// Control action: list archived todo lists newest-first with cursor pagination.
pub const CONTROL_HISTORY: &str = "history";
/// Control action: operator-initiated clear and archival of one Bot's active list.
pub const CONTROL_CLEAR: &str = "clear";
/// Control action: export active and optionally archived lists as JSON or Markdown.
pub const CONTROL_EXPORT: &str = "export";

/// Custom signal emitted whenever a Bot's active todo list is created, updated, or paused.
pub const SIGNAL_LIST_CHANGED: &str = "todo.list.changed";
/// Custom signal emitted whenever a Bot's todo list is archived (completed, replaced, cleared, or reaped).
pub const SIGNAL_LIST_ARCHIVED: &str = "todo.list.archived";

/// Declarative `[config]` key: maximum items allowed per Bot list (`1..=50`, default `15`).
pub const CONFIG_KEY_MAX_ITEMS: &str = "max_items";
/// Declarative `[config]` key: maximum UTF-8 bytes injected into `<todo_list>` (`512..=16384`, default `4096`).
pub const CONFIG_KEY_MAX_INJECT_BYTES: &str = "max_inject_bytes";
/// Declarative `[config]` key: days to retain archived todo history (`1..=365`, default `30`).
pub const CONFIG_KEY_ARCHIVE_RETENTION_DAYS: &str = "archive_retention_days";

/// Maximum Unicode scalar characters allowed in a list `goal`.
pub const MAX_GOAL_CHARS: usize = 200;
/// Maximum Unicode scalar characters allowed in an item `title`.
pub const MAX_TITLE_CHARS: usize = 160;
/// Maximum Unicode scalar characters allowed in an item `note`.
pub const MAX_NOTE_CHARS: usize = 400;
/// Maximum artifact/evidence references attached to one item.
pub const MAX_REFS_PER_ITEM: usize = 5;
/// Maximum Unicode scalar characters allowed in a single item reference string.
pub const MAX_REF_CHARS: usize = 256;
/// Default page size for Control Plane listing queries.
pub const DEFAULT_LIST_LIMIT: usize = 20;
/// Maximum page size for Control Plane listing queries.
pub const MAX_LIST_LIMIT: usize = 100;

/// Typed result alias for `om-ext-todo`.
pub type Result<T> = std::result::Result<T, TodoError>;

/// Structured domain and runtime errors produced by `om-ext-todo`.
#[derive(Debug, Error)]
pub enum TodoError {
    /// Caller supplied an invalid parameter, bound violation, or malformed payload.
    #[error("{0}")]
    InvalidArgument(String),
    /// Requested Bot list or item ID does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Caller tier is not authorized to invoke this operation.
    #[error("{0}")]
    Unauthorized(String),
    /// Persistent SQLite storage failure.
    #[error("storage error: {0}")]
    Storage(String),
    /// Transport or O-Machine client error.
    #[error("transport error: {0}")]
    Transport(String),
    /// Unexpected internal error.
    #[error("internal error: {0}")]
    Internal(String),
}

impl TodoError {
    /// Returns the stable machine-readable `snake_case` error code.
    #[inline]
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Unauthorized(_) => "unauthorized",
            Self::Storage(_) => "storage_error",
            Self::Transport(_) => "transport_error",
            Self::Internal(_) => "internal_error",
        }
    }
}

/// Execution status of one step in a Bot's todo list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoItemStatus {
    /// Not started yet.
    #[default]
    Pending,
    /// Currently being worked on.
    InProgress,
    /// Blocked on an external dependency, input, or unresolved failure.
    Blocked,
    /// Finished successfully.
    Done,
    /// Intentionally skipped or superseded.
    Skipped,
}

impl TodoItemStatus {
    /// Stable lowercase wire/SQLite representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Skipped => "skipped",
        }
    }

    /// Parses a status from its canonical `snake_case` string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "in_progress" => Ok(Self::InProgress),
            "blocked" => Ok(Self::Blocked),
            "done" => Ok(Self::Done),
            "skipped" => Ok(Self::Skipped),
            other => Err(TodoError::InvalidArgument(format!(
                "invalid item status '{other}' (expected pending, in_progress, blocked, done, or skipped)"
            ))),
        }
    }

    /// Returns `true` when this item is in a terminal state (`Done` or `Skipped`).
    #[inline]
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Skipped)
    }

    /// Compact ASCII status glyph rendered in Agent-Native projections and Markdown exports.
    #[inline]
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[>]",
            Self::Blocked => "[!]",
            Self::Done => "[x]",
            Self::Skipped => "[-]",
        }
    }
}

impl fmt::Display for TodoItemStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of a Bot's live todo list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoListState {
    /// Bot is actively working on this list with unfinished items remaining.
    Active,
    /// Bot finished a turn while unfinished items remained (honest sleep/idle state).
    Paused,
    /// Every item reached a terminal state (`done` or `skipped`); pending turn-end archival.
    Completed,
}

impl TodoListState {
    /// Stable lowercase wire/SQLite representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
        }
    }

    /// Parses a list state from its canonical `snake_case` string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "completed" => Ok(Self::Completed),
            other => Err(TodoError::InvalidArgument(format!(
                "invalid todo list state '{other}' (expected active, paused, or completed)"
            ))),
        }
    }
}

impl fmt::Display for TodoListState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reason a live todo list was moved into immutable `todo_history`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveReason {
    /// Every item finished (`done`/`skipped`) and the Bot's turn completed.
    Completed,
    /// Bot replaced the list with a fresh list via `set`.
    Replaced,
    /// Bot explicitly cleared the list via `set(items: [])`.
    Cleared,
    /// Owning Bot transitioned to `BotStatus::Closed`.
    BotClosed,
    /// Operator or Control Plane client cleared the list via `todo.clear`.
    OperatorCleared,
}

impl ArchiveReason {
    /// Stable lowercase wire/SQLite representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Replaced => "replaced",
            Self::Cleared => "cleared",
            Self::BotClosed => "bot_closed",
            Self::OperatorCleared => "operator_cleared",
        }
    }

    /// Parses an archive reason from its canonical `snake_case` string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "completed" => Ok(Self::Completed),
            "replaced" => Ok(Self::Replaced),
            "cleared" => Ok(Self::Cleared),
            "bot_closed" => Ok(Self::BotClosed),
            "operator_cleared" => Ok(Self::OperatorCleared),
            other => Err(TodoError::InvalidArgument(format!(
                "invalid archive reason '{other}' (expected completed, replaced, cleared, bot_closed, or operator_cleared)"
            ))),
        }
    }
}

impl fmt::Display for ArchiveReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One structured step inside a Bot's todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Short monotonic positive integer identifier scoped to this list (`1, 2, 3...`).
    pub id: u32,
    /// Concise single-line task description (`1..=160` chars).
    pub title: String,
    /// Current step execution status.
    pub status: TodoItemStatus,
    /// Optional concise finding, outcome summary, or blocker note (`<= 400` chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Optional artifact or evidence references (paths, `blob:<id>`, URLs; `<= 5`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// Last modification timestamp in UTC epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Aggregate progress counters derived deterministically from a slice of [`TodoItem`]s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoProgress {
    /// Total number of items.
    pub total: usize,
    /// Items in [`TodoItemStatus::Pending`].
    pub pending: usize,
    /// Items in [`TodoItemStatus::InProgress`].
    pub in_progress: usize,
    /// Items in [`TodoItemStatus::Blocked`].
    pub blocked: usize,
    /// Items in [`TodoItemStatus::Done`].
    pub done: usize,
    /// Items in [`TodoItemStatus::Skipped`].
    pub skipped: usize,
}

impl TodoProgress {
    /// Computes aggregate counts from `items`.
    #[must_use]
    pub fn from_items(items: &[TodoItem]) -> Self {
        let mut counts = Self {
            total: items.len(),
            ..Self::default()
        };
        for item in items {
            match item.status {
                TodoItemStatus::Pending => counts.pending += 1,
                TodoItemStatus::InProgress => counts.in_progress += 1,
                TodoItemStatus::Blocked => counts.blocked += 1,
                TodoItemStatus::Done => counts.done += 1,
                TodoItemStatus::Skipped => counts.skipped += 1,
            }
        }
        counts
    }

    /// Count of terminal items (`done + skipped`).
    #[inline]
    #[must_use]
    pub const fn finished(self) -> usize {
        self.done + self.skipped
    }

    /// Count of unfinished items (`pending + in_progress + blocked`).
    #[inline]
    #[must_use]
    pub const fn remaining(self) -> usize {
        self.pending + self.in_progress + self.blocked
    }

    /// Returns `true` when the list is non-empty and every item is `done` or `skipped`.
    #[inline]
    #[must_use]
    pub const fn is_all_terminal(self) -> bool {
        self.total > 0 && self.remaining() == 0
    }
}

/// Authoritative live todo list owned by one specialist `Bot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoList {
    /// Owning specialist `BotId`.
    pub bot_id: BotId,
    /// Optional one-line overarching task goal (`<= 200` chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Strictly monotonic per-Bot revision number across mutations and replacements.
    pub revision: u64,
    /// Current lifecycle state (`active`, `paused`, or `completed`).
    pub state: TodoListState,
    /// Next positive integer item ID to assign on `add`.
    pub next_item_id: u32,
    /// Ordered checklist items.
    pub items: Vec<TodoItem>,
    /// Creation timestamp of this list in UTC epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in UTC epoch milliseconds.
    pub updated_at_ms: i64,
}

impl TodoList {
    /// Returns derived item status counters for this list.
    #[must_use]
    pub fn progress(&self) -> TodoProgress {
        TodoProgress::from_items(&self.items)
    }

    /// Returns the title of the first `in_progress`, `blocked`, or `pending` item, if any.
    #[must_use]
    pub fn current_item_title(&self) -> Option<&str> {
        self.items
            .iter()
            .find(|item| item.status == TodoItemStatus::InProgress)
            .or_else(|| {
                self.items
                    .iter()
                    .find(|item| item.status == TodoItemStatus::Blocked)
            })
            .or_else(|| {
                self.items
                    .iter()
                    .find(|item| item.status == TodoItemStatus::Pending)
            })
            .map(|item| item.title.as_str())
    }
}

/// Immutable archived snapshot persisted in `todo_history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoArchiveRecord {
    /// Unique archive identifier (`tda_<hex>`).
    pub archive_id: String,
    /// Owning specialist `BotId`.
    pub bot_id: BotId,
    /// Why this snapshot was archived.
    pub reason: ArchiveReason,
    /// Optional overarching task goal preserved from the archived list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Final revision number of the archived list.
    pub revision: u64,
    /// Final ordered checklist items with their notes and refs.
    pub items: Vec<TodoItem>,
    /// Original creation timestamp in UTC epoch milliseconds.
    pub created_at_ms: i64,
    /// Archival timestamp in UTC epoch milliseconds.
    pub archived_at_ms: i64,
}

impl TodoArchiveRecord {
    /// Returns derived item status counters for this archived list.
    #[must_use]
    pub fn progress(&self) -> TodoProgress {
        TodoProgress::from_items(&self.items)
    }
}

/// Input specification for one item passed to `set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoItemDraft {
    /// Concise single-line task title (`1..=160` chars).
    pub title: String,
    /// Initial item status (defaults to `pending`).
    #[serde(default)]
    pub status: TodoItemStatus,
    /// Optional concise finding, outcome summary, or blocker note (`<= 400` chars).
    #[serde(default)]
    pub note: Option<String>,
    /// Optional artifact or evidence references (`<= 5`).
    #[serde(default)]
    pub refs: Vec<String>,
}

/// Input payload for the Bot `set` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTodoInput {
    /// Optional one-line overarching task goal (`<= 200` chars).
    #[serde(default)]
    pub goal: Option<String>,
    /// Ordered checklist items (`[]` clears and archives any active list).
    pub items: Vec<TodoItemDraft>,
}

/// Partial in-place patch for one existing item inside `update`.
///
/// Omitted fields are preserved verbatim so prior `note` and `refs` are never lost accidentally.
/// Passing `note: ""` clears `note`; passing `refs: []` clears `refs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoItemPatch {
    /// Existing item ID (`1, 2, 3...`).
    pub id: u32,
    /// Optional replacement status.
    #[serde(default)]
    pub status: Option<TodoItemStatus>,
    /// Optional replacement single-line title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional replacement note (`""` clears the existing note).
    #[serde(default)]
    pub note: Option<String>,
    /// Optional replacement artifact references (`[]` clears existing refs).
    #[serde(default)]
    pub refs: Option<Vec<String>>,
}

/// Input specification for one newly appended or inserted item inside `update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoItemAdd {
    /// Concise single-line task title (`1..=160` chars).
    pub title: String,
    /// Optional existing item ID to insert immediately after (omit to append at the end).
    #[serde(default)]
    pub after_id: Option<u32>,
    /// Initial item status (defaults to `pending`).
    #[serde(default)]
    pub status: TodoItemStatus,
    /// Optional initial note (`<= 400` chars).
    #[serde(default)]
    pub note: Option<String>,
    /// Optional initial artifact references (`<= 5`).
    #[serde(default)]
    pub refs: Vec<String>,
}

/// Input payload for the Bot `update` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateTodoInput {
    /// Optional updated one-line goal (`""` clears the goal; omit to preserve).
    #[serde(default)]
    pub goal: Option<String>,
    /// Batch of in-place item patches keyed by `id`.
    #[serde(default)]
    pub updates: Vec<TodoItemPatch>,
    /// Optional new items to append or insert after an existing item ID.
    #[serde(default)]
    pub add: Vec<TodoItemAdd>,
}

// ============================================================================
// Control Plane DTOs (`todo.*`)
// ============================================================================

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
    /// Aggregate item counts.
    pub progress: TodoProgress,
    /// Title of the active/next unfinished item, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_item: Option<String>,
    /// Creation timestamp in UTC epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in UTC epoch milliseconds.
    pub updated_at_ms: i64,
}

impl From<&TodoList> for TodoListSummary {
    fn from(list: &TodoList) -> Self {
        Self {
            bot_id: list.bot_id.clone(),
            goal: list.goal.clone(),
            revision: list.revision,
            state: list.state,
            progress: list.progress(),
            current_item: list.current_item_title().map(str::to_owned),
            created_at_ms: list.created_at_ms,
            updated_at_ms: list.updated_at_ms,
        }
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

/// Request payload for `todo.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoGetRequest {
    /// Target `BotId`.
    pub bot_id: BotId,
}

/// Response payload for `todo.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoGetResponse {
    /// Live todo list for `bot_id`, or `None` when the Bot currently has no live list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<TodoList>,
}

/// Request payload for `todo.history`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoHistoryRequest {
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

/// Response payload for `todo.history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoHistoryResponse {
    /// Archived snapshots ordered by `(archived_at_ms DESC, archive_id DESC)`.
    pub archives: Vec<TodoArchiveRecord>,
    /// Opaque cursor for the next page, if more snapshots exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Request payload for `todo.clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoClearRequest {
    /// Target `BotId` whose live list should be archived and cleared.
    pub bot_id: BotId,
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
    /// Rendered JSON or Markdown document.
    pub content: String,
}

// ============================================================================
// Pure Validators & Normalizers
// ============================================================================

/// Normalizes and validates an optional single-line list `goal` (`<= 200` chars).
///
/// Empty or whitespace-only input normalizes to `Ok(None)`.
pub fn normalize_goal(raw: &str) -> Result<Option<String>> {
    let normalized = collapse_whitespace(raw);
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.chars().count() > MAX_GOAL_CHARS {
        return Err(TodoError::InvalidArgument(format!(
            "goal exceeds {MAX_GOAL_CHARS} characters"
        )));
    }
    Ok(Some(normalized))
}

/// Normalizes and validates a required single-line item `title` (`1..=160` chars).
pub fn normalize_title(raw: &str) -> Result<String> {
    let normalized = collapse_whitespace(raw);
    if normalized.is_empty() {
        return Err(TodoError::InvalidArgument(
            "item title cannot be empty".to_owned(),
        ));
    }
    if normalized.chars().count() > MAX_TITLE_CHARS {
        return Err(TodoError::InvalidArgument(format!(
            "item title exceeds {MAX_TITLE_CHARS} characters"
        )));
    }
    Ok(normalized)
}

/// Normalizes and validates an optional single-line item `note` (`<= 400` chars).
///
/// Empty or whitespace-only input normalizes to `Ok(None)`.
pub fn normalize_note(raw: &str) -> Result<Option<String>> {
    let normalized = collapse_whitespace(raw);
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.chars().count() > MAX_NOTE_CHARS {
        return Err(TodoError::InvalidArgument(format!(
            "item note exceeds {MAX_NOTE_CHARS} characters"
        )));
    }
    Ok(Some(normalized))
}

/// Validates and deduplicates item artifact `refs` (`<= 5` entries, each `1..=256` chars).
pub fn normalize_refs(raw_refs: &[String]) -> Result<Vec<String>> {
    if raw_refs.len() > MAX_REFS_PER_ITEM {
        return Err(TodoError::InvalidArgument(format!(
            "item refs cannot exceed {MAX_REFS_PER_ITEM} entries"
        )));
    }
    let mut seen = HashSet::with_capacity(raw_refs.len());
    let mut out = Vec::with_capacity(raw_refs.len());
    for raw in raw_refs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(TodoError::InvalidArgument(
                "item ref entry cannot be empty".to_owned(),
            ));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(TodoError::InvalidArgument(
                "item ref entry cannot contain control characters or newlines".to_owned(),
            ));
        }
        if trimmed.chars().count() > MAX_REF_CHARS {
            return Err(TodoError::InvalidArgument(format!(
                "item ref entry exceeds {MAX_REF_CHARS} characters"
            )));
        }
        if seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

/// Normalizes a Control Plane page limit to `1..=MAX_LIST_LIMIT` (default `DEFAULT_LIST_LIMIT`).
#[inline]
#[must_use]
pub fn clamp_list_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT)
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
