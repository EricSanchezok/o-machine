// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`TodoManager`] implementing [`sdk::ExtensionHandler`] across:
//! - Upcall #1 (`Capability`): single Bot-only group `"todo"` (`set` + `update`, zero Foreground tools)
//! - Upcall #3 (`Hook`): sub-millisecond in-memory `BeforeInfer` hook `"todo_awareness"` (empty for Foreground)
//! - Upcall #4 (`Signal`): `SignalTopic::{Bots, Turns}` for honest `Paused` turn-end, completion archival, and `Closed` reaping
//! - Upcall #5 (`Control`): self-described `todo.*` service (`interface = "todo"`) with 7 RPCs
//! - Live hot configuration reconciliation via `on_config_changed`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use proto::actor::Actor;
use proto::capability::{
    AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy, KERNEL_CAPABILITY_TALK,
    namespace_remote_group,
};
use proto::event::Source;
use proto::hook::{
    BeforeInferOutput, HookFailurePolicy, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalSpec, SignalTopic};
use proto::wire::ExtensionRegistration;
use proto::{
    CapabilityOutput, ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot, SourceId,
    Value,
};
use sdk::{
    ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext,
    OMachineClient,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tracing::{debug, warn};

use crate::config::TodoRuntimeConfig;
use crate::contract::{
    CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY, CONTROL_LIST, CONTROL_STATUS,
    CONTROL_TEST_CONFIG, HOOK_TODO_AWARENESS, MAX_GOAL_CHARS, MAX_NOTE_CHARS, MAX_REF_CHARS,
    MAX_REFS_PER_ITEM, MAX_TITLE_CHARS, Result, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED,
    SetTodoInput, TODO_CONTROL_INTERFACE, TODO_CONTROL_NAMESPACE, TODO_GROUP, TOOL_SET,
    TOOL_UPDATE, TodoClearRequest, TodoError, TodoExportRequest, TodoGetRequest,
    TodoHistoryRequest, TodoListRequest, UpdateTodoInput,
};
use crate::render::{render_cleared_receipt, render_tool_receipt};
use crate::service::{SetListOutcome, TodoService};
use crate::store::TodoStore;

const BEFORE_INFER_HOOK_PRIORITY: i32 = 20;
const BEFORE_INFER_HOOK_TIMEOUT_MS: u64 = 100;

/// Top-level single-Bot todo extension runtime implementing [`sdk::ExtensionHandler`].
pub struct TodoManager {
    service: Arc<TodoService>,
    registered_epoch: AtomicU64,
}

impl std::fmt::Debug for TodoManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TodoManager")
            .field("service", &self.service)
            .field(
                "registered_epoch",
                &self.registered_epoch.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl TodoManager {
    /// Spawns a new [`TodoManager`] backed by `store` and connected via `omachine`.
    pub async fn spawn(
        store: Arc<dyn TodoStore>,
        omachine: OMachineClient,
        own_source_id: SourceId,
        fallback_config: TodoRuntimeConfig,
    ) -> Result<Self> {
        let service = TodoService::spawn(store, omachine, own_source_id, fallback_config).await?;
        Ok(Self {
            service,
            registered_epoch: AtomicU64::new(0),
        })
    }

    /// Gracefully stops background maintenance tasks before closing `todo.db`.
    pub async fn shutdown(&self) {
        self.service.shutdown().await;
    }

    /// Returns the latest completed Extension Plane registration epoch (`0` before first handshake).
    #[inline]
    #[must_use]
    pub fn registered_epoch(&self) -> u64 {
        self.registered_epoch.load(Ordering::Acquire)
    }

    /// Builds the complete [`ExtensionRegistration`] handshake for `WS /v1/extension`.
    #[must_use]
    pub fn registration(source: Source) -> ExtensionRegistration {
        ExtensionRegistration::new(source)
            .with_name("Bot Todo List")
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_capability_groups(Self::capability_groups())
            .with_hooks(Self::hooks())
            .with_signal_filter(SignalFilter::topics([
                SignalTopic::Bots,
                SignalTopic::Turns,
            ]))
            .with_signal_specs(Self::signal_specs())
            .with_control_services(Self::control_services())
    }

    /// Declares the single Bot-only capability group `"todo"` (`set` + `update`).
    ///
    /// Foreground receives zero tools from this group (seeing only the concise `claim` when
    /// selecting capability groups for newly spawned Bots).
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn capability_groups() -> Vec<CapabilityGroup> {
        let status_enum = json!(["pending", "in_progress", "blocked", "done", "skipped"]);
        let refs_schema = json!({
            "type": "array",
            "maxItems": MAX_REFS_PER_ITEM,
            "items": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_REF_CHARS,
                "description": "Concise artifact or evidence handle such as a workspace file path, 'blob:<id>', or URL."
            },
            "description": "Optional artifact or evidence references produced or used by this step (up to 5)."
        });

        vec![CapabilityGroup {
            name: TODO_GROUP.to_owned(),
            exposure: AgentExposure::Bot,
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
            entries: vec![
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
                                "items": {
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
                                            "enum": status_enum,
                                            "default": "pending",
                                            "description": "Initial step status (defaults to 'pending')."
                                        },
                                        "note": {
                                            "type": "string",
                                            "maxLength": MAX_NOTE_CHARS,
                                            "description": "Optional concise outcome summary, finding, or blocker note."
                                        },
                                        "refs": refs_schema
                                    },
                                    "required": ["title"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "required": ["items"],
                        "additionalProperties": false
                    }),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Atomic,
                },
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
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "id": {
                                            "type": "integer",
                                            "minimum": 1,
                                            "description": "Numeric item ID shown as #N in the current todo list."
                                        },
                                        "status": {
                                            "type": "string",
                                            "enum": status_enum,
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
                                        "refs": {
                                            "type": "array",
                                            "maxItems": MAX_REFS_PER_ITEM,
                                            "items": {
                                                "type": "string",
                                                "minLength": 1,
                                                "maxLength": MAX_REF_CHARS,
                                                "description": "Artifact or evidence handle such as a workspace path, 'blob:<id>', or URL."
                                            },
                                            "description": "Replacement artifact/evidence references (pass [] to clear; omit to preserve existing refs)."
                                        }
                                    },
                                    "required": ["id"],
                                    "additionalProperties": false
                                }
                            },
                            "add": {
                                "type": "array",
                                "description": "Optional newly discovered items to append at the end or insert right after an existing item ID.",
                                "items": {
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
                                            "enum": status_enum,
                                            "default": "pending",
                                            "description": "Initial status for the new step (defaults to 'pending')."
                                        },
                                        "note": {
                                            "type": "string",
                                            "maxLength": MAX_NOTE_CHARS,
                                            "description": "Optional initial note for the new step."
                                        },
                                        "refs": refs_schema
                                    },
                                    "required": ["title"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "additionalProperties": false
                    }),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Atomic,
                },
            ],
        }]
    }

    /// Declares the single `FailOpen` `BeforeInfer` awareness hook (`todo_awareness`).
    #[must_use]
    pub fn hooks() -> Vec<HookMeta> {
        vec![
            HookMeta::new(HOOK_TODO_AWARENESS, HookPoint::BeforeInfer)
                .with_priority(BEFORE_INFER_HOOK_PRIORITY)
                .with_timeout_ms(BEFORE_INFER_HOOK_TIMEOUT_MS)
                .with_on_error(HookFailurePolicy::FailOpen),
        ]
    }

    /// Declares the two custom `SignalBus` schemas emitted by `oms-ext-todo`.
    #[must_use]
    pub fn signal_specs() -> Vec<SignalSpec> {
        vec![
            SignalSpec::new(SIGNAL_LIST_CHANGED)
                .with_description(
                    "Emitted when a Bot creates, updates, or pauses its live todo list",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "properties": {
                        "bot_id": { "type": "string" },
                        "revision": { "type": "integer" },
                        "state": { "type": "string", "enum": ["active", "paused", "completed"] },
                        "goal": { "type": ["string", "null"] },
                        "done_count": { "type": "integer" },
                        "finished_count": { "type": "integer" },
                        "total_count": { "type": "integer" },
                        "remaining_count": { "type": "integer" },
                        "current_item": { "type": ["string", "null"] }
                    },
                    "required": ["bot_id", "revision", "state", "done_count", "finished_count", "total_count", "remaining_count"]
                })),
            SignalSpec::new(SIGNAL_LIST_ARCHIVED)
                .with_description(
                    "Emitted when a Bot todo list is archived (completed, replaced, cleared, or reaped on Bot close)",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "properties": {
                        "archive_id": { "type": "string" },
                        "bot_id": { "type": "string" },
                        "revision": { "type": "integer" },
                        "reason": { "type": "string", "enum": ["completed", "replaced", "cleared", "bot_closed", "operator_cleared"] },
                        "goal": { "type": ["string", "null"] },
                        "done_count": { "type": "integer" },
                        "finished_count": { "type": "integer" },
                        "total_count": { "type": "integer" }
                    },
                    "required": ["archive_id", "bot_id", "revision", "reason", "done_count", "finished_count", "total_count"]
                })),
        ]
    }

    /// Declares the self-described `todo.*` Control Plane service (`interface = "todo"`).
    #[must_use]
    pub fn control_services() -> Vec<ControlServiceSpec> {
        vec![
            ControlServiceSpec::new(TODO_CONTROL_NAMESPACE)
                .with_interface(TODO_CONTROL_INTERFACE)
                .with_description(
                    "Inspect, export, and clear single-Bot todo lists and immutable archived history",
                )
                .with_actions(vec![
                    ControlActionSpec::new(
                        CONTROL_STATUS,
                        "Return live/paused/completed/archived counts, active config, and todo.db diagnostics",
                    ),
                    ControlActionSpec::new(
                        CONTROL_TEST_CONFIG,
                        "Validate runtime or draft configuration and probe todo.db health (backs ext.config.test)",
                    ),
                    ControlActionSpec::new(
                        CONTROL_LIST,
                        "List live todo lists across Bots with optional state/bot_id filters and cursor pagination",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "state": { "type": "string", "enum": ["active", "paused", "completed"] },
                            "bot_id": { "type": "string" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                            "cursor": { "type": "string" }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_GET,
                        "Fetch the full live todo list (items, notes, refs) for one Bot",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": { "bot_id": { "type": "string" } },
                        "required": ["bot_id"],
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_HISTORY,
                        "List immutable archived todo snapshots newest-first with optional bot_id/reason filters",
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
                        CONTROL_CLEAR,
                        "Archive and clear one Bot's live todo list administratively",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": { "bot_id": { "type": "string" } },
                        "required": ["bot_id"],
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_EXPORT,
                        "Export live and optionally archived Bot todo lists as JSON or Markdown",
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
                ]),
        ]
    }
}

#[async_trait]
impl ExtensionHandler for TodoManager {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.registered_epoch.store(epoch, Ordering::Release);
        debug!(epoch, reconnected, "todo extension registered");
    }

    async fn on_config_changed(&self, config: Arc<ExtensionConfigSnapshot>) {
        self.service.apply_config_snapshot(&config);
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        if group != TODO_GROUP {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown todo capability group '{group}'"
            )));
        }

        let Some(Actor::Bot { id: bot_id, .. }) = ctx.actor() else {
            let ns = namespace_remote_group(self.service.own_source_id(), TODO_GROUP);
            return Err(ExtensionHandlerError::unauthorized(format!(
                "{ns}__* capabilities are restricted strictly to specialist Bots"
            )));
        };
        let bot_id = bot_id.clone();

        let output = match name {
            TOOL_SET => {
                let input: SetTodoInput =
                    decode_args(TOOL_SET, args).map_err(into_handler_error)?;
                let outcome = self
                    .service
                    .set_list(&bot_id, input)
                    .await
                    .map_err(into_handler_error)?;
                match outcome {
                    SetListOutcome::Saved(list) => {
                        CapabilityOutput::text(render_tool_receipt(&list))
                    }
                    SetListOutcome::Cleared { archived_revision } => {
                        CapabilityOutput::text(render_cleared_receipt(archived_revision))
                    }
                }
            }
            TOOL_UPDATE => {
                let input: UpdateTodoInput =
                    decode_args(TOOL_UPDATE, args).map_err(into_handler_error)?;
                let list = self
                    .service
                    .update_list(&bot_id, input)
                    .await
                    .map_err(into_handler_error)?;
                CapabilityOutput::text(render_tool_receipt(&list))
            }
            _ => {
                return Err(ExtensionHandlerError::not_found(format!(
                    "unknown todo capability '{group}.{name}'"
                )));
            }
        };

        Ok(output)
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        if hook_id != HOOK_TODO_AWARENESS {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown todo hook '{hook_id}'"
            )));
        }
        let HookInput::BeforeInfer(payload) = input else {
            return Err(ExtensionHandlerError::invalid_argument(format!(
                "hook '{HOOK_TODO_AWARENESS}' supports before_infer only"
            )));
        };

        // Strictly single-Bot awareness: return empty (0 bytes) for Foreground.
        let Actor::Bot { id, .. } = &payload.actor else {
            return Ok(HookOutput::BeforeInfer(BeforeInferOutput {
                inject_texts: Vec::new(),
            }));
        };

        let inject_texts = self
            .service
            .render_bot_awareness(id, payload.remaining_bytes)
            .into_iter()
            .collect();

        Ok(HookOutput::BeforeInfer(BeforeInferOutput { inject_texts }))
    }

    async fn on_signal(&self, signal: Signal, _ctx: ExtensionSignalContext) {
        match signal {
            Signal::TurnFinished {
                actor: Actor::Bot { id, .. },
                ..
            } => {
                self.service.on_bot_turn_ended(&id).await;
            }
            Signal::BotStatusChanged { bot_id, status, .. } => {
                self.service.on_bot_status_changed(&bot_id, status).await;
            }
            _ => {}
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        if channel == SignalChannel::Fact {
            warn!(
                skipped,
                "Fact SignalChannel lagged in todo extension; active lists remain durable in todo.db"
            );
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != TODO_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown control namespace '{namespace}'"
            )));
        }

        let res = match action {
            CONTROL_STATUS => self.service.status().await.and_then(|r| encode_json(&r)),
            CONTROL_TEST_CONFIG => self
                .service
                .test_config(&payload)
                .await
                .and_then(|r| encode_json(&r)),
            CONTROL_LIST => {
                let req: TodoListRequest =
                    decode_args(CONTROL_LIST, payload).map_err(into_handler_error)?;
                self.service
                    .list_live(&req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_GET => {
                let req: TodoGetRequest =
                    decode_args(CONTROL_GET, payload).map_err(into_handler_error)?;
                self.service
                    .get_live(&req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_HISTORY => {
                let req: TodoHistoryRequest =
                    decode_args(CONTROL_HISTORY, payload).map_err(into_handler_error)?;
                self.service
                    .list_history(&req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_CLEAR => {
                let req: TodoClearRequest =
                    decode_args(CONTROL_CLEAR, payload).map_err(into_handler_error)?;
                self.service
                    .clear_live(&req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_EXPORT => {
                let req: TodoExportRequest =
                    decode_args(CONTROL_EXPORT, payload).map_err(into_handler_error)?;
                self.service
                    .export(&req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            _ => {
                return Err(ExtensionHandlerError::not_found(format!(
                    "unknown todo control action '{namespace}.{action}'"
                )));
            }
        };

        res.map_err(into_handler_error)
    }
}

fn decode_args<T: DeserializeOwned>(action: &str, value: Value) -> Result<T> {
    let normalized = if value.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        value
    };
    serde_json::from_value(normalized).map_err(|err| {
        TodoError::InvalidArgument(format!("invalid arguments for '{action}': {err}"))
    })
}

fn encode_json<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|err| TodoError::Internal(format!("encode todo control response: {err}")))
}

#[allow(clippy::needless_pass_by_value)]
fn into_handler_error(err: TodoError) -> ExtensionHandlerError {
    ExtensionHandlerError::new(err.code(), err.to_string())
}
