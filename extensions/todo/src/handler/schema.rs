// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative `CapabilityGroup`, `Hook`, `SignalSpec`, and `ControlServiceSpec` metadata for
//! [`crate::TodoManager`].

use proto::capability::{
    AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy, KERNEL_CAPABILITY_TALK,
};
use proto::hook::{HookFailurePolicy, HookMeta, HookPoint};
use proto::signal::SignalSpec;
use proto::{ControlActionSpec, ControlServiceSpec, Value};
use serde_json::json;

use crate::contract::{
    CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY_GET, CONTROL_HISTORY_LIST,
    CONTROL_LIST, CONTROL_SET, CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_UPDATE,
    HOOK_TODO_AWARENESS, MAX_BATCH_BOT_IDS, MAX_GOAL_CHARS, MAX_NOTE_CHARS, MAX_REF_CHARS,
    MAX_REFS_PER_ITEM, MAX_TITLE_CHARS, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED,
    TODO_CONTROL_INTERFACE, TODO_CONTROL_NAMESPACE, TODO_GROUP, TOOL_SET, TOOL_UPDATE,
};

const BEFORE_INFER_HOOK_PRIORITY: i32 = 20;
const BEFORE_INFER_HOOK_TIMEOUT_MS: u64 = 100;

/// Declares the single Bot-only capability group `"todo"` (`set` + `update`).
///
/// Foreground receives zero tools from this group (seeing only the concise `claim` when
/// selecting capability groups for newly spawned Bots).
#[must_use]
pub(super) fn build_capability_groups() -> Vec<CapabilityGroup> {
    vec![CapabilityGroup {
        name: TODO_GROUP.to_owned(),
        exposure: AgentExposure::Bot,
        interface: proto::InterfaceContract::parse("todo@1.0").ok(),
        claim: Some(
            "Single-Bot structured task checklist: track multi-step progress, per-step outcome notes, and artifact refs across long tool chains, context compaction, and sleep/wake cycles."
                .to_owned(),
        ),
        instructions: Some(format!(
            "Use `{{{{tool:{TOOL_SET}}}}}` and `{{{{tool:{TOOL_UPDATE}}}}}` for non-trivial multi-step work (3+ distinct steps, long tool chains, or tasks spanning pauses); skip them for quick 1-2 step lookups.\n\
             - Call `{{{{tool:{TOOL_SET}}}}}` once to establish a concise ordered checklist (or pass `items: []` to clear), then prefer `{{{{tool:{TOOL_UPDATE}}}}}` for routine progress updates so earlier step notes and artifact refs are always preserved.\n\
             - When marking a step `done` or `blocked`, record key findings or the blocker reason in `note` and attach produced file paths or `blob:<id>` handles in `refs` so results survive compaction and pauses.\n\
             - Prefer keeping one item `in_progress` at a time unless genuinely running steps in parallel. Mark obsolete steps `skipped` with a brief reason in `note` rather than dropping provenance.\n\
             - On delegated tasks, close the final step with `{{{{tool:{TOOL_UPDATE}}}}}` in the same step as `{{{{builtin:{KERNEL_CAPABILITY_TALK}}}}}` rather than leaving completed work open."
        )),
        entries: vec![build_set_spec(), build_update_spec()],
requires: Vec::new(),
    }]
}

fn item_status_enum() -> Value {
    json!(["pending", "in_progress", "blocked", "done", "skipped"])
}

fn item_refs_schema(description: &str) -> Value {
    json!({
        "type": "array",
        "maxItems": MAX_REFS_PER_ITEM,
        "items": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_REF_CHARS,
            "description": "Concise artifact or evidence handle such as a workspace file path, 'blob:<id>', or URL."
        },
        "description": description
    })
}

fn item_draft_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_TITLE_CHARS,
                "description": "Concise one-line description of this step."
            },
            "status": {
                "type": "string",
                "enum": item_status_enum(),
                "default": "pending",
                "description": "Initial step status (defaults to 'pending')."
            },
            "note": {
                "type": "string",
                "maxLength": MAX_NOTE_CHARS,
                "description": "Optional concise outcome summary, finding, or blocker note."
            },
            "refs": item_refs_schema("Optional artifact or evidence references produced or used by this step (up to 5).")
        },
        "required": ["title"],
        "additionalProperties": false
    })
}

fn item_patch_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {
                "type": "integer",
                "minimum": 1,
                "description": "Numeric item ID shown as #N in the current todo list."
            },
            "status": {
                "type": "string",
                "enum": item_status_enum(),
                "description": "Replacement step status."
            },
            "title": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_TITLE_CHARS,
                "description": "Replacement concise one-line step title."
            },
            "note": {
                "type": "string",
                "maxLength": MAX_NOTE_CHARS,
                "description": "Replacement concise finding, outcome summary, or blocker note (pass '' to clear)."
            },
            "refs": item_refs_schema("Replacement artifact/evidence references (pass [] to clear; omit to preserve existing refs).")
        },
        "required": ["id"],
        "additionalProperties": false
    })
}

fn item_insertion_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_TITLE_CHARS,
                "description": "Concise one-line description of the new step."
            },
            "after_id": {
                "type": "integer",
                "minimum": 1,
                "description": "Optional existing item ID to insert immediately after (omit to append at the end)."
            },
            "status": {
                "type": "string",
                "enum": item_status_enum(),
                "default": "pending",
                "description": "Initial status for the new step (defaults to 'pending')."
            },
            "note": {
                "type": "string",
                "maxLength": MAX_NOTE_CHARS,
                "description": "Optional initial note for the new step."
            },
            "refs": item_refs_schema("Optional initial artifact/evidence references for the new step (up to 5).")
        },
        "required": ["title"],
        "additionalProperties": false
    })
}

fn build_set_spec() -> CapabilitySpec {
    CapabilitySpec {
        name: TOOL_SET.to_owned(),
        description: "Create or replace your task todo list with a fresh ordered set of steps (pass `items: []` to clear and archive the current list). Archives any prior active list before replacing."
            .to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": {
                "goal": {
                    "type": "string",
                    "maxLength": MAX_GOAL_CHARS,
                    "description": "Optional concise one-line summary of the overall task goal."
                },
                "items": {
                    "type": "array",
                    "description": "Ordered checklist items (assigns IDs #1..#N; pass an empty array [] to clear and archive the current list).",
                    "items": item_draft_schema()
                }
            },
            "required": ["items"],
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Atomic,
        effect: proto::capability::CapabilityEffect::default(),
surface: proto::InvocationSurface::Direct,
    }
}

fn build_update_spec() -> CapabilitySpec {
    CapabilitySpec {
        name: TOOL_UPDATE.to_owned(),
        description: "Update existing todo items in place by numeric ID (omitted fields are preserved verbatim) and optionally append or insert newly discovered items. Requires an active list created via {{tool:set}}."
            .to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": {
                "goal": {
                    "type": "string",
                    "maxLength": MAX_GOAL_CHARS,
                    "description": "Optional replacement one-line task goal (pass empty string '' to clear; omit to keep unchanged)."
                },
                "updates": {
                    "type": "array",
                    "description": "Batch of in-place updates for existing items identified by numeric id; omitted fields remain untouched.",
                    "items": item_patch_schema()
                },
                "add": {
                    "type": "array",
                    "description": "Optional newly discovered items to append at the end or insert right after an existing item ID.",
                    "items": item_insertion_schema()
                }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Atomic,
        effect: proto::capability::CapabilityEffect::default(),
surface: proto::InvocationSurface::Direct,
    }
}

/// Declares the single `FailOpen` `BeforeInfer` awareness hook (`todo_awareness`).
#[must_use]
pub(super) fn build_hooks() -> Vec<HookMeta> {
    vec![
        HookMeta::new(HOOK_TODO_AWARENESS, HookPoint::BeforeInfer)
            .with_priority(BEFORE_INFER_HOOK_PRIORITY)
            .with_timeout_ms(BEFORE_INFER_HOOK_TIMEOUT_MS)
            .with_on_error(HookFailurePolicy::FailOpen),
    ]
}

/// Declares the two custom `SignalBus` schemas emitted by `oms-ext-todo`.
#[must_use]
pub(super) fn build_signal_specs() -> Vec<SignalSpec> {
    let contract =
        proto::SignalContract::new(TODO_CONTROL_INTERFACE, proto::ContractVersion::new(1, 0)).ok();
    let specs = vec![
        SignalSpec::new(SIGNAL_LIST_CHANGED)
            .with_description(
                "Emitted when a Bot todo list is created, replaced, updated, paused, or completed (embeds full list when <= 48 KiB for zero-N+1 UI updates)",
            )
            .with_payload_schema(json!({
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string" },
                    "revision": { "type": "integer" },
                    "change_kind": { "type": "string", "enum": ["created", "replaced", "updated", "paused", "completed"] },
                    "state": { "type": "string", "enum": ["active", "paused", "completed"] },
                    "updated_by": { "type": "string" },
                    "goal": { "type": ["string", "null"] },
                    "done_count": { "type": "integer" },
                    "finished_count": { "type": "integer" },
                    "blocked_count": { "type": "integer" },
                    "has_blocked": { "type": "boolean" },
                    "total_count": { "type": "integer" },
                    "remaining_count": { "type": "integer" },
                    "current_item": { "type": ["string", "null"] },
                    "changed_item_ids": { "type": "array", "items": { "type": "integer" } },
                    "list": { "type": ["object", "null"] }
                },
                "required": [
                    "bot_id",
                    "revision",
                    "change_kind",
                    "state",
                    "updated_by",
                    "done_count",
                    "finished_count",
                    "blocked_count",
                    "has_blocked",
                    "total_count",
                    "remaining_count"
                ]
            })),
        SignalSpec::new(SIGNAL_LIST_ARCHIVED)
            .with_description(
                "Emitted when a Bot todo list is archived (completed, replaced, cleared, operator_cleared, or bot_closed)",
            )
            .with_payload_schema(json!({
                "type": "object",
                "properties": {
                    "archive_id": { "type": "string" },
                    "bot_id": { "type": "string" },
                    "revision": { "type": "integer" },
                    "reason": { "type": "string", "enum": ["completed", "replaced", "cleared", "bot_closed", "operator_cleared"] },
                    "updated_by": { "type": "string" },
                    "goal": { "type": ["string", "null"] },
                    "done_count": { "type": "integer" },
                    "finished_count": { "type": "integer" },
                    "blocked_count": { "type": "integer" },
                    "total_count": { "type": "integer" }
                },
                "required": [
                    "archive_id",
                    "bot_id",
                    "revision",
                    "reason",
                    "updated_by",
                    "done_count",
                    "finished_count",
                    "blocked_count",
                    "total_count"
                ]
            })),
    ];
    specs
        .into_iter()
        .map(|mut s| {
            s.contract.clone_from(&contract);
            s
        })
        .collect()
}

/// Declares the self-described `todo.*` Control Plane service (`interface = "todo"`, 10 actions).
#[must_use]
pub(super) fn build_control_services() -> Vec<ControlServiceSpec> {
    let mut actions = read_control_actions();
    actions.extend(write_control_actions());
    actions.extend(history_and_export_control_actions());

    let mut spec = ControlServiceSpec::new(TODO_CONTROL_NAMESPACE)
        .with_description(
            "Inspect, mutate (with optimistic CAS), export, and archive single-Bot todo lists and immutable history",
        )
        .with_actions(actions);
    spec.interface =
        proto::InterfaceContract::new(TODO_CONTROL_INTERFACE, proto::ContractVersion::new(1, 0))
            .ok();
    vec![spec]
}

fn read_control_actions() -> Vec<ControlActionSpec> {
    vec![
        ControlActionSpec::new(
            CONTROL_STATUS,
            "Return live/paused/completed/archived counts, active config, and todo.db diagnostics",
        )
        .with_input_schema(json!({
            "type": "object",
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_TEST_CONFIG,
            "Validate runtime or draft configuration and probe todo.db health (backs ext.config.test)",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "values": { "type": "object" }
            },
            "additionalProperties": true
        })),
        ControlActionSpec::new(
            CONTROL_LIST,
            "List live todo lists across Bots with optional state/bot_id/bot_ids/has_blocked filters, optional inline items, and cursor pagination",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "state": { "type": "string", "enum": ["active", "paused", "completed"] },
                "bot_id": { "type": "string" },
                "bot_ids": { "type": "array", "maxItems": MAX_BATCH_BOT_IDS, "items": { "type": "string" } },
                "has_blocked": { "type": "boolean" },
                "include_items": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                "cursor": { "type": "string" }
            },
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_GET,
            "Fetch one Bot's live todo list (items, notes, refs) and optional most recent archived snapshot when no live list exists",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "include_last_archive": { "type": "boolean", "default": true }
            },
            "required": ["bot_id"],
            "additionalProperties": false
        })),
    ]
}

fn write_control_actions() -> Vec<ControlActionSpec> {
    vec![
        ControlActionSpec::new(
            CONTROL_SET,
            "Create, replace, or clear (items: []) one Bot's todo list with optional optimistic CAS expected_revision",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "expected_revision": { "type": "integer", "minimum": 0 },
                "goal": { "type": "string", "maxLength": MAX_GOAL_CHARS },
                "items": { "type": "array", "items": item_draft_schema() }
            },
            "required": ["bot_id", "items"],
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_UPDATE,
            "Update existing items in place or insert new items for one Bot with optional optimistic CAS expected_revision",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "expected_revision": { "type": "integer", "minimum": 1 },
                "goal": { "type": "string", "maxLength": MAX_GOAL_CHARS },
                "updates": { "type": "array", "items": item_patch_schema() },
                "add": { "type": "array", "items": item_insertion_schema() }
            },
            "required": ["bot_id"],
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_CLEAR,
            "Archive and clear one Bot's live todo list administratively with optional expected_revision",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "expected_revision": { "type": "integer", "minimum": 0 }
            },
            "required": ["bot_id"],
            "additionalProperties": false
        })),
    ]
}

fn history_and_export_control_actions() -> Vec<ControlActionSpec> {
    vec![
        ControlActionSpec::new(
            CONTROL_HISTORY_LIST,
            "List immutable archived todo snapshots newest-first with optional bot_id/reason filters and cursor pagination",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "reason": { "type": "string", "enum": ["completed", "replaced", "cleared", "bot_closed", "operator_cleared"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                "cursor": { "type": "string" }
            },
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_HISTORY_GET,
            "Fetch one immutable archived todo snapshot in full by archive_id",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": { "archive_id": { "type": "string" } },
            "required": ["archive_id"],
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_EXPORT,
            "Export live and optionally archived Bot todo lists as JSON or Markdown with explicit truncation reporting",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "include_history": { "type": "boolean" },
                "format": { "type": "string", "enum": ["json", "markdown"] }
            },
            "additionalProperties": false
        })),
    ]
}
