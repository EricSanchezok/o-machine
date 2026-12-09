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
//!   completion/close archival, and 7 `todo.*` Control Plane RPCs.
//! - `om-todo` (`client` feature): companion CLI automatically dispatched by `om todo ...`.

pub mod config;
pub mod contract;
pub mod env;
pub mod render;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
pub mod service;
#[cfg(feature = "host")]
pub mod store;

#[cfg(feature = "client")]
pub use client::TodoControlClient;
pub use config::{
    DEFAULT_ARCHIVE_RETENTION_DAYS, DEFAULT_MAX_INJECT_BYTES, DEFAULT_MAX_ITEMS,
    MAX_ARCHIVE_RETENTION_DAYS, MAX_MAX_INJECT_BYTES, MAX_MAX_ITEMS, MIN_ARCHIVE_RETENTION_DAYS,
    MIN_MAX_INJECT_BYTES, MIN_MAX_ITEMS, TodoRuntimeConfig,
};
pub use contract::{
    ArchiveReason, CONFIG_KEY_ARCHIVE_RETENTION_DAYS, CONFIG_KEY_MAX_INJECT_BYTES,
    CONFIG_KEY_MAX_ITEMS, CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY,
    CONTROL_LIST, CONTROL_STATUS, CONTROL_TEST_CONFIG, DEFAULT_LIST_LIMIT, ExportFormat,
    HOOK_TODO_AWARENESS, MAX_GOAL_CHARS, MAX_LIST_LIMIT, MAX_NOTE_CHARS, MAX_REF_CHARS,
    MAX_REFS_PER_ITEM, MAX_TITLE_CHARS, Result, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED,
    SetTodoInput, TODO_CONTROL_INTERFACE, TODO_CONTROL_NAMESPACE, TODO_EXTENSION_ID, TODO_GROUP,
    TOOL_SET, TOOL_UPDATE, TodoArchiveRecord, TodoClearRequest, TodoClearResponse,
    TodoConfigTestReport, TodoCounts, TodoError, TodoExportRequest, TodoExportResponse,
    TodoGetRequest, TodoGetResponse, TodoHistoryRequest, TodoHistoryResponse, TodoItem,
    TodoItemAdd, TodoItemDraft, TodoItemPatch, TodoItemStatus, TodoList, TodoListRequest,
    TodoListResponse, TodoListState, TodoListSummary, TodoProgress, TodoStatusReport,
    UpdateTodoInput, clamp_list_limit, normalize_goal, normalize_note, normalize_refs,
    normalize_title,
};
#[cfg(feature = "host")]
pub use handler::TodoManager;
#[cfg(feature = "host")]
pub use service::{SetListOutcome, TodoService, now_ms};
#[cfg(feature = "host")]
pub use store::{
    ArchiveOutcome, SaveListOutcome, SqliteTodoStore, StoreDiagnostics, TodoHistoryPage,
    TodoListPage, TodoStore,
};
