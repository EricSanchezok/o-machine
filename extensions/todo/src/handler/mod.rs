// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`TodoManager`] implementing [`sdk::ExtensionHandler`] across:
//! - Upcall #1 (`Capability`): single Bot-only group `"todo"` (`set` + `update`, zero Foreground tools)
//! - Upcall #3 (`Hook`): sub-millisecond in-memory `BeforeInfer` hook `"todo_awareness"` (empty for Foreground)
//! - Upcall #4 (`Signal`): `SignalTopic::{Bots, Turns}` for honest `Paused` turn-end, completion archival, and `Closed` reaping
//! - Upcall #5 (`Control`): self-described `todo.*` service (`interface = "todo"`) with 10 RPCs
//! - Live hot configuration reconciliation via `on_config_changed`.

mod schema;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use proto::actor::Actor;
use proto::capability::{CapabilityGroup, namespace_remote_group};
use proto::event::Source;
use proto::hook::{BeforeInferOutput, HookInput, HookMeta, HookOutput};
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalSpec, SignalTopic};
use proto::wire::ExtensionRegistration;
use proto::{CapabilityOutput, ControlServiceSpec, ExtensionConfigSnapshot, SourceId, Value};
use sdk::{
    ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext,
    OMachineClient,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{debug, warn};

use crate::config::TodoRuntimeConfig;
use crate::contract::{
    CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY_GET, CONTROL_HISTORY_LIST,
    CONTROL_LIST, CONTROL_SET, CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_UPDATE,
    HOOK_TODO_AWARENESS, Result, TODO_CONTROL_NAMESPACE, TODO_GROUP, TOOL_SET, TOOL_UPDATE,
    TodoClearRequest, TodoError, TodoExportRequest, TodoGetRequest, TodoHistoryGetRequest,
    TodoHistoryListRequest, TodoListRequest, TodoSetInput, TodoSetRequest, TodoUpdateInput,
    TodoUpdateRequest,
};
use crate::render::{render_cleared_receipt, render_tool_receipt};
use crate::service::{TodoService, TodoSetOutcome};
use crate::store::TodoStore;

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
            .with_description(env!("CARGO_PKG_DESCRIPTION"))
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
    #[must_use]
    pub fn capability_groups() -> Vec<CapabilityGroup> {
        schema::build_capability_groups()
    }

    /// Declares the `FailOpen` `BeforeInfer` awareness hook (`todo_awareness`).
    #[must_use]
    pub fn hooks() -> Vec<HookMeta> {
        schema::build_hooks()
    }

    /// Declares the two custom `SignalBus` schemas emitted by `oms-ext-todo`.
    #[must_use]
    pub fn signal_specs() -> Vec<SignalSpec> {
        schema::build_signal_specs()
    }

    /// Declares the self-described `todo.*` Control Plane service (`interface = "todo"`, 10 actions).
    #[must_use]
    pub fn control_services() -> Vec<ControlServiceSpec> {
        schema::build_control_services()
    }

    /// Dispatches one Control Plane action with explicit allowlist actor enforcement
    /// (`Actor::Control` or `Actor::Extension` only).
    pub async fn handle_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        actor: Option<&Actor>,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != TODO_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown control namespace '{namespace}'"
            )));
        }
        let Some(actor @ (Actor::Control { .. } | Actor::Extension { .. })) = actor else {
            return Err(ExtensionHandlerError::unauthorized(
                "todo.* Control Plane RPCs require an authenticated control or extension actor",
            ));
        };
        let caller_label = actor.label();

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
            CONTROL_SET => {
                let req: TodoSetRequest =
                    decode_args(CONTROL_SET, payload).map_err(into_handler_error)?;
                self.service
                    .control_set(req, &caller_label)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_UPDATE => {
                let req: TodoUpdateRequest =
                    decode_args(CONTROL_UPDATE, payload).map_err(into_handler_error)?;
                self.service
                    .control_update(req, &caller_label)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_CLEAR => {
                let req: TodoClearRequest =
                    decode_args(CONTROL_CLEAR, payload).map_err(into_handler_error)?;
                self.service
                    .clear_live(&req, &caller_label)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_HISTORY_LIST => {
                let req: TodoHistoryListRequest =
                    decode_args(CONTROL_HISTORY_LIST, payload).map_err(into_handler_error)?;
                self.service
                    .list_history(&req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_HISTORY_GET => {
                let req: TodoHistoryGetRequest =
                    decode_args(CONTROL_HISTORY_GET, payload).map_err(into_handler_error)?;
                self.service
                    .get_history(&req)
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

        let Some(actor @ Actor::Bot { id: bot_id, .. }) = ctx.actor() else {
            let ns = namespace_remote_group(self.service.own_source_id(), TODO_GROUP);
            return Err(ExtensionHandlerError::unauthorized(format!(
                "{ns}__* capabilities are restricted strictly to specialist Bots"
            )));
        };
        let bot_id = bot_id.clone();
        let updated_by = actor.label();

        let output = match name {
            TOOL_SET => {
                let input: TodoSetInput =
                    decode_args(TOOL_SET, args).map_err(into_handler_error)?;
                let outcome = self
                    .service
                    .set_list(&bot_id, input, &updated_by, None)
                    .await
                    .map_err(into_handler_error)?;
                match outcome {
                    TodoSetOutcome::Saved { list, .. } => {
                        CapabilityOutput::text(render_tool_receipt(&list))
                    }
                    TodoSetOutcome::Cleared {
                        archived_revision, ..
                    } => CapabilityOutput::text(render_cleared_receipt(archived_revision)),
                }
            }
            TOOL_UPDATE => {
                let input: TodoUpdateInput =
                    decode_args(TOOL_UPDATE, args).map_err(into_handler_error)?;
                let list = self
                    .service
                    .update_list(&bot_id, input, &updated_by, None)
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
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        self.handle_control(namespace, action, payload, ctx.actor())
            .await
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
