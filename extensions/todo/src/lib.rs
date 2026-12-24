// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party zero-syscall single-Bot todo list and working-state extension for O-Machine
//! (`om-ext-todo`), built exclusively on [`sdk`], [`host`], and [`proto`] with zero direct
//! production dependency on `kernel` or `gateway`.
//!
//! Delivered as two decoupled out-of-process binaries:
//! - `oms-ext-todo` (`host` feature): supervised extension daemon serving durable WAL SQLite
//!   working checklists (`todo.db`), Bot-only `set` + `update` tools, `<1 ms` in-memory
//!   `BeforeInfer` `<todo_list>` awareness, honest `Paused` turn-end semantics, automatic
//!   completion/close archival, strongly typed zero-N+1 signals, and 10 `todo.*` Control Plane RPCs.
//! - `om-todo` (`client` feature): companion CLI automatically dispatched by `om todo ...`.

pub mod config;
pub mod contract;
#[cfg(any(feature = "host", feature = "client"))]
pub mod env;
pub mod render;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "control")]
pub mod client;
#[cfg(feature = "control")]
pub mod completion;

#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
mod service;
#[cfg(feature = "host")]
pub mod store;

#[cfg(feature = "control")]
pub use client::TodoControlClient;
pub use config::{
    DEFAULT_ARCHIVE_RETENTION_DAYS, DEFAULT_MAX_INJECT_BYTES, DEFAULT_MAX_ITEMS,
    MAX_ARCHIVE_RETENTION_DAYS, MAX_MAX_INJECT_BYTES, MAX_MAX_ITEMS, MIN_ARCHIVE_RETENTION_DAYS,
    MIN_MAX_INJECT_BYTES, MIN_MAX_ITEMS, TodoRuntimeConfig,
};
pub use contract::{
    ArchiveReason, CONFIG_KEY_ARCHIVE_RETENTION_DAYS, CONFIG_KEY_MAX_INJECT_BYTES,
    CONFIG_KEY_MAX_ITEMS, CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY_GET,
    CONTROL_HISTORY_LIST, CONTROL_LIST, CONTROL_SET, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    CONTROL_UPDATE, DEFAULT_LIST_LIMIT, ExportFormat, HOOK_TODO_AWARENESS, MAX_BATCH_BOT_IDS,
    MAX_EXPORT_RECORDS, MAX_GOAL_CHARS, MAX_LIST_LIMIT, MAX_NOTE_CHARS, MAX_REF_CHARS,
    MAX_REFS_PER_ITEM, MAX_SIGNAL_EMBEDDED_LIST_BYTES, MAX_TITLE_CHARS, Result,
    SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED, TODO_CONTROL_INTERFACE, TODO_CONTROL_NAMESPACE,
    TODO_EXTENSION_ID, TODO_GROUP, TOOL_SET, TOOL_UPDATE, TodoArchiveRecord, TodoChangeKind,
    TodoClearRequest, TodoClearResponse, TodoConfigTestReport, TodoCounts, TodoError,
    TodoExportRequest, TodoExportResponse, TodoGetRequest, TodoGetResponse, TodoHistoryGetRequest,
    TodoHistoryGetResponse, TodoHistoryListRequest, TodoHistoryListResponse, TodoItem,
    TodoItemDraft, TodoItemInsertion, TodoItemPatch, TodoItemStatus, TodoList,
    TodoListArchivedSignal, TodoListChangedSignal, TodoListRequest, TodoListResponse,
    TodoListState, TodoListSummary, TodoProgress, TodoSetInput, TodoSetRequest, TodoSetResponse,
    TodoStatusReport, TodoUpdateInput, TodoUpdateRequest, TodoUpdateResponse, clamp_list_limit,
    normalize_goal, normalize_note, normalize_refs, normalize_title,
};
#[cfg(feature = "host")]
pub use handler::TodoManager;
#[cfg(feature = "host")]
pub use service::{TodoService, TodoSetOutcome, build_archived_signal, build_changed_signal};
#[cfg(feature = "host")]
pub use store::{
    ReplaceLiveOutcome, SqliteTodoStore, StoreDiagnostics, TodoHistoryPage, TodoListPage, TodoStore,
};
