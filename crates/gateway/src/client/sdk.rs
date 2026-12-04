// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level ergonomic [`ExtensionClient`] SDK built on [`OMachineClient`] and
//! [`ResilientExtensionConnection`], handling concurrent per-call dispatch, cooperative
//! cancellation (`*Cancel`), liveness heartbeats (`*Progress`), and full 5-Syscall access.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use kernel::CancelToken;
use proto::Value;
use proto::capability::CapabilityGroup;
use proto::event::Part;
use proto::hook::{HookInput, HookOutput};
use proto::observe::{ObserveEvent, ObserveFilter};
use proto::wire::{ExtensionRegistration, ExtensionServerFrame};

use super::OMachineClient;
use super::extension::{ExtensionEvent, ExtensionSender, ResilientExtensionConnection};
use crate::error::Result;

/// Machine-readable error returned by an [`ExtensionHandler`] callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionHandlerError {
    /// Stable `snake_case` code (e.g. `"invalid_argument"`, `"not_found"`, `"unauthorized"`).
    pub code: String,
    /// Human-readable error explanation.
    pub message: String,
}

impl ExtensionHandlerError {
    /// Creates an error with an explicit machine-readable `code` and `message`.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// Creates an `"invalid_argument"` handler error.
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", message)
    }

    /// Creates a `"not_found"` handler error.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    /// Creates an `"unauthorized"` handler error.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new("unauthorized", message)
    }

    /// Creates a general `"capability_failed"` handler error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("capability_failed", message)
    }
}

impl std::fmt::Display for ExtensionHandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for ExtensionHandlerError {}

#[derive(Clone, Copy)]
enum CallKind {
    Capability,
    Hook,
    Control,
}

/// Execution context supplied to [`ExtensionHandler`] callbacks for a single invocation.
#[derive(Clone)]
pub struct ExtensionCallContext {
    call_id: String,
    kind: CallKind,
    cancel: CancelToken,
    sender: ExtensionSender,
    omachine: OMachineClient,
}

impl ExtensionCallContext {
    /// Returns the server-assigned correlation `call_id`.
    #[inline]
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Returns the cooperative [`CancelToken`] fired when the server sends `*Cancel` or disconnects.
    #[inline]
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// Returns the authenticated [`OMachineClient`] for invoking host Syscalls and blob uploads.
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Emits a liveness heartbeat resetting the server's sliding idle timeout for this invocation.
    pub async fn progress(&self, message: Option<String>) -> Result<()> {
        match self.kind {
            CallKind::Capability => {
                self.sender
                    .send_capability_progress(self.call_id.clone(), message)
                    .await
            }
            CallKind::Hook => {
                self.sender
                    .send_hook_progress(self.call_id.clone(), message)
                    .await
            }
            CallKind::Control => Ok(()),
        }
    }
}

/// Trait implemented by Rust extensions (local or remote) to serve any subset of the 4 Upcalls.
#[async_trait]
pub trait ExtensionHandler: Send + Sync + 'static {
    /// Called after each successful `Register` / reconnect confirmation with the server's `epoch`.
    async fn on_registered(&self, _epoch: u64, _reconnected: bool) {}

    /// Upcall #1: executes a model-invoked capability within `(group, name)`.
    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        _args: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Vec<Part>, ExtensionHandlerError> {
        Err(ExtensionHandlerError::not_found(format!(
            "unhandled capability '{group}.{name}'"
        )))
    }

    /// Upcall #2: executes a synchronous boundary hook for `hook_id`.
    async fn invoke_hook(
        &self,
        hook_id: &str,
        _input: HookInput,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        Err(ExtensionHandlerError::not_found(format!(
            "unhandled hook '{hook_id}'"
        )))
    }

    /// Upcall #3: receives an asynchronous post-commit or live-stream [`ObserveEvent`].
    async fn on_observe(&self, _event: ObserveEvent) {}

    /// Upcall #3: notified when the server's bounded `ObserveBus` ring skipped `skipped` events.
    async fn on_observe_lagged(&self, _skipped: u64) {}

    /// Upcall #4: handles an authenticated `<namespace>.<action>` Control Plane RPC.
    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        _payload: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        Err(ExtensionHandlerError::not_found(format!(
            "unhandled control operation '{namespace}.{action}'"
        )))
    }
}

/// High-level Extension Plane client bundling an [`OMachineClient`] (5 Syscalls) with a
/// self-healing [`ResilientExtensionConnection`] (4 Upcalls) and concurrent call dispatcher.
pub struct ExtensionClient {
    omachine: OMachineClient,
    conn: ResilientExtensionConnection,
}

impl ExtensionClient {
    /// Spawns an [`ExtensionClient`] targeting `omachine` with initial `registration`.
    pub fn connect(omachine: OMachineClient, registration: ExtensionRegistration) -> Self {
        let conn = omachine.connect_extension_resilient(registration);
        Self { omachine, conn }
    }

    /// Returns the underlying [`OMachineClient`] for invoking host Syscalls (`state.*`, `secret.*`,
    /// `timeline.*`, `slot.*`, `inference.generate`, `/v1/blobs`).
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Returns a cloneable [`ExtensionSender`] for out-of-band `sync_capabilities` or `subscribe_observe`.
    #[inline]
    pub fn sender(&self) -> ExtensionSender {
        self.conn.sender()
    }

    /// Atomically replaces this extension's exposed [`CapabilityGroup`]s without reconnecting.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.conn.sync_capabilities(groups).await
    }

    /// Dynamically updates or disables (`None`) this extension's live `ObserveFilter`.
    pub async fn subscribe_observe(&self, filter: Option<ObserveFilter>) -> Result<()> {
        self.conn.subscribe_observe(filter).await
    }

    /// Runs the concurrent Upcall dispatch loop against `handler` until `shutdown` fires or the
    /// connection permanently closes.
    pub async fn run<H: ExtensionHandler>(mut self, handler: Arc<H>, shutdown: CancelToken) {
        let inflight: Arc<RwLock<HashMap<String, CancelToken>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let sender = self.conn.sender();

        loop {
            let Some(maybe_event) = shutdown.run_until_cancelled(self.conn.recv()).await else {
                break;
            };
            let Some(event) = maybe_event else {
                break;
            };
            match event {
                ExtensionEvent::Registered { epoch, reconnected } => {
                    handler.on_registered(epoch, reconnected).await;
                }
                ExtensionEvent::Disconnected { will_retry, .. } => {
                    cancel_all_inflight(&inflight);
                    if !will_retry {
                        break;
                    }
                }
                ExtensionEvent::Closed => {
                    cancel_all_inflight(&inflight);
                    break;
                }
                ExtensionEvent::Inbound(frame) => {
                    dispatch_inbound_frame(frame, &handler, &self.omachine, &sender, &inflight);
                }
            }
        }

        cancel_all_inflight(&inflight);
        self.conn.close();
    }
}

fn dispatch_inbound_frame<H: ExtensionHandler>(
    frame: ExtensionServerFrame,
    handler: &Arc<H>,
    omachine: &OMachineClient,
    sender: &ExtensionSender,
    inflight: &Arc<RwLock<HashMap<String, CancelToken>>>,
) {
    match frame {
        ExtensionServerFrame::Registered { .. } => {}
        ExtensionServerFrame::CapabilityInvoke {
            call_id,
            group,
            name,
            args,
        } => {
            spawn_capability_task(
                call_id,
                group,
                name,
                args,
                Arc::clone(handler),
                omachine.clone(),
                sender.clone(),
                Arc::clone(inflight),
            );
        }
        ExtensionServerFrame::HookInvoke {
            call_id,
            hook_id,
            input,
        } => {
            spawn_hook_task(
                call_id,
                hook_id,
                input,
                Arc::clone(handler),
                omachine.clone(),
                sender.clone(),
                Arc::clone(inflight),
            );
        }
        ExtensionServerFrame::ControlInvoke {
            call_id,
            namespace,
            action,
            payload,
        } => {
            spawn_control_task(
                call_id,
                namespace,
                action,
                payload,
                Arc::clone(handler),
                omachine.clone(),
                sender.clone(),
                Arc::clone(inflight),
            );
        }
        ExtensionServerFrame::CapabilityCancel { call_id }
        | ExtensionServerFrame::HookCancel { call_id }
        | ExtensionServerFrame::ControlCancel { call_id } => {
            if let Some(tok) = inflight
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&call_id)
            {
                tok.cancel();
            }
        }
        ExtensionServerFrame::ObserveEvent { event } => {
            let handler = Arc::clone(handler);
            tokio::spawn(async move {
                handler.on_observe(event).await;
            });
        }
        ExtensionServerFrame::ObserveLagged { skipped } => {
            let handler = Arc::clone(handler);
            tokio::spawn(async move {
                handler.on_observe_lagged(skipped).await;
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_capability_task<H: ExtensionHandler>(
    call_id: String,
    group: String,
    name: String,
    args: Value,
    handler: Arc<H>,
    omachine: OMachineClient,
    sender: ExtensionSender,
    inflight: Arc<RwLock<HashMap<String, CancelToken>>>,
) {
    let cancel = register_inflight(&inflight, &call_id);
    let ctx = ExtensionCallContext {
        call_id: call_id.clone(),
        kind: CallKind::Capability,
        cancel,
        sender: sender.clone(),
        omachine,
    };
    tokio::spawn(async move {
        let res = handler.invoke_capability(&group, &name, args, ctx).await;
        remove_inflight(&inflight, &call_id);
        match res {
            Ok(parts) => {
                let _ = sender.send_capability_result(call_id, parts, false).await;
            }
            Err(err) => {
                let _ = sender
                    .send_capability_result(call_id, vec![Part::text(err.message)], true)
                    .await;
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_hook_task<H: ExtensionHandler>(
    call_id: String,
    hook_id: String,
    input: HookInput,
    handler: Arc<H>,
    omachine: OMachineClient,
    sender: ExtensionSender,
    inflight: Arc<RwLock<HashMap<String, CancelToken>>>,
) {
    let cancel = register_inflight(&inflight, &call_id);
    let ctx = ExtensionCallContext {
        call_id: call_id.clone(),
        kind: CallKind::Hook,
        cancel,
        sender: sender.clone(),
        omachine,
    };
    tokio::spawn(async move {
        let res = handler.invoke_hook(&hook_id, input, ctx).await;
        remove_inflight(&inflight, &call_id);
        match res {
            Ok(output) => {
                let _ = sender.send_hook_result(call_id, Some(output), None).await;
            }
            Err(err) => {
                let _ = sender
                    .send_hook_result(call_id, None, Some(err.message))
                    .await;
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_control_task<H: ExtensionHandler>(
    call_id: String,
    namespace: String,
    action: String,
    payload: Value,
    handler: Arc<H>,
    omachine: OMachineClient,
    sender: ExtensionSender,
    inflight: Arc<RwLock<HashMap<String, CancelToken>>>,
) {
    let cancel = register_inflight(&inflight, &call_id);
    let ctx = ExtensionCallContext {
        call_id: call_id.clone(),
        kind: CallKind::Control,
        cancel,
        sender: sender.clone(),
        omachine,
    };
    tokio::spawn(async move {
        let res = handler
            .invoke_control(&namespace, &action, payload, ctx)
            .await;
        remove_inflight(&inflight, &call_id);
        match res {
            Ok(val) => {
                let _ = sender.send_control_result(call_id, val).await;
            }
            Err(err) => {
                let _ = sender
                    .send_control_error(call_id, &err.code, err.message)
                    .await;
            }
        }
    });
}

fn register_inflight(
    inflight: &Arc<RwLock<HashMap<String, CancelToken>>>,
    call_id: &str,
) -> CancelToken {
    let tok = CancelToken::new();
    inflight
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(call_id.to_owned(), tok.clone());
    tok
}

fn remove_inflight(inflight: &Arc<RwLock<HashMap<String, CancelToken>>>, call_id: &str) {
    inflight
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(call_id);
}

fn cancel_all_inflight(inflight: &Arc<RwLock<HashMap<String, CancelToken>>>) {
    let tokens: Vec<CancelToken> = inflight
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain()
        .map(|(_, tok)| tok)
        .collect();
    for tok in tokens {
        tok.cancel();
    }
}
