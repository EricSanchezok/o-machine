// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level ergonomic [`ExtensionClient`] runtime built on [`OMachineClient`] and
//! [`ResilientExtensionConnection`], featuring bounded concurrency, strict FIFO single-consumer
//! tri-channel `Signal` delivery (`Fact > Custom > Stream`) with overflow folding,
//! panic-isolated Upcall handlers, non-blocking `on_registered`, cooperative cancellation
//! (`*Cancel`), and liveness heartbeats (`*Progress`).

mod signal;

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use gateway::{
    CancelToken, ExtensionEvent, ExtensionSender, OMachineClient, ResilientExtensionConnection,
    Result, SignalEmitReceipt, SignalEmitRequest,
};
use proto::capability::CapabilityGroup;
use proto::event::Part;
use proto::hook::{HookInput, HookOutput};
use proto::signal::{Signal, SignalChannel, SignalFilter};
use proto::skill::RemoteSkillSpec;
use proto::wire::{ExtensionRegistration, ExtensionServerFrame};
use proto::{Actor, BotId, Value};
use tokio::sync::Semaphore;

use signal::SignalQueue;

/// Operational backpressure and concurrency limits for [`ExtensionClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtensionClientConfig {
    /// Maximum concurrent in-flight Upcall invocations (`Capability` + `Hook` + `Control`; default `64`).
    pub max_concurrency: usize,
    /// Bounded FIFO queue depth per `SignalChannel` before folding overflow into `SignalLagged` (default `512`).
    pub signal_queue_capacity: usize,
}

impl Default for ExtensionClientConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 64,
            signal_queue_capacity: 512,
        }
    }
}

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

    /// Creates a `"cancelled"` handler error.
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new("cancelled", message)
    }

    /// Creates a general `"control_failed"` / `"capability_failed"` handler error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("control_failed", message)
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
    actor: Option<Actor>,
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

    /// Returns the unforgeable calling [`Actor`] injected by the kernel:
    /// - `Some(&Actor::Foreground | &Actor::Bot { .. })` for Upcall #1 (`Capability`).
    /// - `Some(&Actor::Control { .. } | &Actor::Extension { .. })` for Upcall #4 (`Control`).
    /// - `Some(&Actor)` for `BeforeInfer` / `BeforeCapability` / `AfterCapability` hooks, and
    ///   `None` for external channel ingestion (`BeforeInput`).
    #[inline]
    #[must_use]
    pub const fn actor(&self) -> Option<&Actor> {
        self.actor.as_ref()
    }

    /// Returns the invoking specialist [`BotId`] when this call originated from an [`Actor::Bot`].
    #[inline]
    #[must_use]
    pub const fn bot_id(&self) -> Option<&BotId> {
        match self.actor.as_ref() {
            Some(actor) => actor.bot_id(),
            None => None,
        }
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

    /// Invokes a Control Plane RPC (including another extension's `<namespace>.<action>`),
    /// automatically propagating this invocation's `call_id` as `parent_call_id` when running
    /// inside an active `Control` Upcall for `<1ms` cycle detection and hop enforcement.
    pub async fn call_control(&self, op: &str, payload: Value) -> Result<Value> {
        let parent_call_id = matches!(self.kind, CallKind::Control).then(|| self.call_id.clone());
        self.omachine
            .control_ok_with_parent(op, payload, parent_call_id)
            .await
    }

    /// Emits a custom broadcast signal on the unified `SignalBus` via Control Plane `signal.emit`.
    ///
    /// Requires the extension's `signal_emit` manifest permission to authorize the signal namespace.
    pub async fn emit_signal(
        &self,
        name: impl Into<String>,
        payload: Value,
    ) -> Result<SignalEmitReceipt> {
        self.omachine.signals().emit_simple(name, payload).await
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

/// Execution context supplied to [`ExtensionHandler::on_signal`] callbacks.
///
/// Automatically tracks the triggering [`Signal::Custom`] ID so calling
/// [`Self::emit_signal`] propagates `parent_signal_id` for hop-limit and causal-chain tracking.
#[derive(Clone)]
pub struct ExtensionSignalContext {
    omachine: OMachineClient,
    parent_signal_id: Option<String>,
}

impl ExtensionSignalContext {
    pub(super) const fn new(omachine: OMachineClient, parent_signal_id: Option<String>) -> Self {
        Self {
            omachine,
            parent_signal_id,
        }
    }

    /// Returns the authenticated [`OMachineClient`] for host Syscalls and Control Plane APIs.
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Returns the triggering custom signal's server-assigned ID when reacting to [`Signal::Custom`].
    #[inline]
    #[must_use]
    pub fn parent_signal_id(&self) -> Option<&str> {
        self.parent_signal_id.as_deref()
    }

    /// Emits a custom signal, automatically propagating `parent_signal_id` when reacting to
    /// [`Signal::Custom`].
    pub async fn emit_signal(
        &self,
        name: impl Into<String>,
        payload: Value,
    ) -> Result<SignalEmitReceipt> {
        self.omachine
            .signals()
            .emit(&SignalEmitRequest {
                name: name.into(),
                payload,
                parent_signal_id: self.parent_signal_id.clone(),
            })
            .await
    }

    /// Invokes any Control Plane RPC (including another extension's `<namespace>.<action>`)
    /// from within a signal handler.
    pub async fn call_control(&self, op: &str, payload: Value) -> Result<Value> {
        self.omachine.control_ok(op, payload).await
    }
}

/// Trait implemented by Rust extensions and bidirectional device nodes to serve any subset of the 4 Upcalls.
#[async_trait]
pub trait ExtensionHandler: Send + Sync + 'static {
    /// Called asynchronously off the transport receive loop after each `Registered` handshake.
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

    /// Upcall #3: receives a post-commit fact, custom broadcast, or live-stream [`Signal`]
    /// in strict per-channel FIFO order (`Fact > Custom > Stream`).
    async fn on_signal(&self, _signal: Signal, _ctx: ExtensionSignalContext) {}

    /// Upcall #3: notified when the server ring or client signal queue on `channel` skipped `skipped` signals.
    async fn on_signal_lagged(&self, _channel: SignalChannel, _skipped: u64) {}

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

/// High-level Extension Plane client bundling an [`OMachineClient`] (Syscalls) with a self-healing
/// [`ResilientExtensionConnection`] (4 Upcalls) and bounded panic-safe concurrent dispatcher.
pub struct ExtensionClient {
    omachine: OMachineClient,
    conn: ResilientExtensionConnection,
    config: ExtensionClientConfig,
}

impl ExtensionClient {
    /// Spawns an [`ExtensionClient`] targeting `omachine` with default concurrency/queue limits.
    pub fn connect(omachine: OMachineClient, registration: ExtensionRegistration) -> Self {
        Self::connect_with_config(omachine, registration, ExtensionClientConfig::default())
    }

    /// Spawns an [`ExtensionClient`] targeting `omachine` with explicit [`ExtensionClientConfig`].
    pub fn connect_with_config(
        omachine: OMachineClient,
        registration: ExtensionRegistration,
        config: ExtensionClientConfig,
    ) -> Self {
        let conn = omachine.connect_extension_resilient(registration);
        Self {
            omachine,
            conn,
            config,
        }
    }

    /// Returns the underlying [`OMachineClient`] for invoking host Syscalls and Control Plane APIs.
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Returns a cloneable [`ExtensionSender`] for out-of-band `sync_capabilities` or `subscribe_signals`.
    #[inline]
    pub fn sender(&self) -> ExtensionSender {
        self.conn.sender()
    }

    /// Atomically replaces this extension's exposed [`CapabilityGroup`]s without reconnecting.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.conn.sender().sync_capabilities(groups).await
    }

    /// Atomically replaces this extension's mounted ephemeral [`RemoteSkillSpec`] trees without reconnecting.
    pub async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()> {
        self.conn.sender().sync_skills(skills).await
    }

    /// Dynamically updates or disables (`None`) this extension's live [`SignalFilter`].
    pub async fn subscribe_signals(&self, filter: Option<SignalFilter>) -> Result<()> {
        self.conn.sender().subscribe_signals(filter).await
    }

    /// Runs the bounded Upcall dispatch loop and sequential FIFO `Signal` worker against `handler`
    /// until `shutdown` fires or the connection permanently closes.
    pub async fn run<H: ExtensionHandler>(mut self, handler: Arc<H>, shutdown: CancelToken) {
        let inflight: Arc<RwLock<HashMap<String, CancelToken>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let sender = self.conn.sender();
        let dispatch_ctx = UpcallDispatchCtx {
            handler: Arc::clone(&handler),
            omachine: self.omachine.clone(),
            sender,
            inflight: Arc::clone(&inflight),
            semaphore: Arc::new(Semaphore::new(self.config.max_concurrency.max(1))),
        };
        let signal_queue = SignalQueue::spawn(
            Arc::clone(&handler),
            self.omachine.clone(),
            self.config.signal_queue_capacity.max(1),
            shutdown.clone(),
        );

        loop {
            let Some(maybe_event) = shutdown.run_until_cancelled(self.conn.recv()).await else {
                break;
            };
            let Some(event) = maybe_event else {
                break;
            };
            match event {
                ExtensionEvent::Registered { epoch, reconnected } => {
                    // H7: Run `on_registered` off the transport recv loop so handlers invoking
                    // `sync_capabilities` or `subscribe_signals` cannot deadlock the socket pump.
                    let h = Arc::clone(&handler);
                    tokio::spawn(async move {
                        h.on_registered(epoch, reconnected).await;
                    });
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
                ExtensionEvent::Frame(frame) => {
                    dispatch_inbound_frame(frame, &dispatch_ctx, &signal_queue);
                }
            }
        }

        cancel_all_inflight(&inflight);
        self.conn.close();
        signal_queue.shutdown().await;
    }
}

struct UpcallDispatchCtx<H> {
    handler: Arc<H>,
    omachine: OMachineClient,
    sender: ExtensionSender,
    inflight: Arc<RwLock<HashMap<String, CancelToken>>>,
    semaphore: Arc<Semaphore>,
}

enum UpcallJob {
    Capability {
        call_id: String,
        actor: Actor,
        group: String,
        name: String,
        args: Value,
    },
    Hook {
        call_id: String,
        hook_id: String,
        input: HookInput,
    },
    Control {
        call_id: String,
        actor: Actor,
        namespace: String,
        action: String,
        payload: Value,
    },
}

impl UpcallJob {
    fn call_id(&self) -> &str {
        match self {
            Self::Capability { call_id, .. }
            | Self::Hook { call_id, .. }
            | Self::Control { call_id, .. } => call_id,
        }
    }

    const fn kind(&self) -> CallKind {
        match self {
            Self::Capability { .. } => CallKind::Capability,
            Self::Hook { .. } => CallKind::Hook,
            Self::Control { .. } => CallKind::Control,
        }
    }

    fn actor(&self) -> Option<Actor> {
        match self {
            Self::Capability { actor, .. } | Self::Control { actor, .. } => Some(actor.clone()),
            Self::Hook { input, .. } => input.actor().cloned(),
        }
    }
}

struct InflightGuard {
    inflight: Arc<RwLock<HashMap<String, CancelToken>>>,
    call_id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.inflight
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.call_id);
    }
}

fn dispatch_inbound_frame<H: ExtensionHandler>(
    frame: ExtensionServerFrame,
    ctx: &UpcallDispatchCtx<H>,
    signals: &SignalQueue,
) {
    match frame {
        ExtensionServerFrame::Registered { .. } | ExtensionServerFrame::Shutdown { .. } => {}
        ExtensionServerFrame::CapabilityInvoke {
            call_id,
            actor,
            group,
            name,
            args,
        } => {
            spawn_upcall_task(
                ctx,
                UpcallJob::Capability {
                    call_id,
                    actor,
                    group,
                    name,
                    args,
                },
            );
        }
        ExtensionServerFrame::HookInvoke {
            call_id,
            hook_id,
            input,
        } => {
            spawn_upcall_task(
                ctx,
                UpcallJob::Hook {
                    call_id,
                    hook_id,
                    input,
                },
            );
        }
        ExtensionServerFrame::ControlInvoke {
            call_id,
            actor,
            namespace,
            action,
            payload,
        } => {
            spawn_upcall_task(
                ctx,
                UpcallJob::Control {
                    call_id,
                    actor,
                    namespace,
                    action,
                    payload,
                },
            );
        }
        ExtensionServerFrame::CapabilityCancel { call_id }
        | ExtensionServerFrame::HookCancel { call_id }
        | ExtensionServerFrame::ControlCancel { call_id } => {
            if let Some(tok) = ctx
                .inflight
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&call_id)
            {
                tok.cancel();
            }
        }
        ExtensionServerFrame::Signal { signal } => signals.enqueue_signal(signal),
        ExtensionServerFrame::SignalLagged { channel, skipped } => {
            signals.enqueue_lagged(channel, skipped);
        }
    }
}

fn spawn_upcall_task<H: ExtensionHandler>(ctx: &UpcallDispatchCtx<H>, job: UpcallJob) {
    let call_id = job.call_id().to_owned();
    let kind = job.kind();
    let actor = job.actor();
    let cancel = register_inflight(&ctx.inflight, &call_id);
    let call_ctx = ExtensionCallContext {
        call_id: call_id.clone(),
        kind,
        actor,
        cancel: cancel.clone(),
        sender: ctx.sender.clone(),
        omachine: ctx.omachine.clone(),
    };
    let handler = Arc::clone(&ctx.handler);
    let sender = ctx.sender.clone();
    let inflight = Arc::clone(&ctx.inflight);
    let semaphore = Arc::clone(&ctx.semaphore);

    tokio::spawn(async move {
        let _guard = InflightGuard {
            inflight,
            call_id: call_id.clone(),
        };
        let Some(Ok(_permit)) = cancel.run_until_cancelled(semaphore.acquire_owned()).await else {
            return;
        };

        let send_res = execute_upcall_job(job, handler, call_ctx, &sender).await;

        if let Err(err) = send_res {
            tracing::warn!(
                call_id = %call_id,
                error = %err,
                "failed to deliver extension upcall response"
            );
        }
    });
}

async fn execute_upcall_job<H: ExtensionHandler>(
    job: UpcallJob,
    handler: Arc<H>,
    call_ctx: ExtensionCallContext,
    sender: &ExtensionSender,
) -> Result<()> {
    match job {
        UpcallJob::Capability {
            call_id,
            actor: _,
            group,
            name,
            args,
        } => {
            let res = tokio::spawn(async move {
                handler
                    .invoke_capability(&group, &name, args, call_ctx)
                    .await
            })
            .await;
            match res {
                Ok(Ok(parts)) => sender.send_capability_result(call_id, parts, false).await,
                Ok(Err(err)) => {
                    sender
                        .send_capability_result(call_id, vec![Part::text(err.message)], true)
                        .await
                }
                Err(join_err) => {
                    tracing::error!(call_id = %call_id, error = %join_err, "capability handler panicked");
                    sender
                        .send_capability_result(
                            call_id,
                            vec![Part::text("extension capability handler panicked")],
                            true,
                        )
                        .await
                }
            }
        }
        UpcallJob::Hook {
            call_id,
            hook_id,
            input,
        } => {
            let res =
                tokio::spawn(async move { handler.invoke_hook(&hook_id, input, call_ctx).await })
                    .await;
            match res {
                Ok(Ok(output)) => sender.send_hook_result(call_id, Some(output), None).await,
                Ok(Err(err)) => {
                    sender
                        .send_hook_result(call_id, None, Some(err.message))
                        .await
                }
                Err(join_err) => {
                    tracing::error!(call_id = %call_id, error = %join_err, "hook handler panicked");
                    sender
                        .send_hook_result(
                            call_id,
                            None,
                            Some("extension hook handler panicked".to_owned()),
                        )
                        .await
                }
            }
        }
        UpcallJob::Control {
            call_id,
            actor: _,
            namespace,
            action,
            payload,
        } => {
            let res = tokio::spawn(async move {
                handler
                    .invoke_control(&namespace, &action, payload, call_ctx)
                    .await
            })
            .await;
            match res {
                Ok(Ok(val)) => sender.send_control_result(call_id, val).await,
                Ok(Err(err)) => {
                    sender
                        .send_control_error(call_id, &err.code, err.message)
                        .await
                }
                Err(join_err) => {
                    tracing::error!(call_id = %call_id, error = %join_err, "control handler panicked");
                    sender
                        .send_control_error(
                            call_id,
                            "control_failed",
                            "extension control handler panicked",
                        )
                        .await
                }
            }
        }
    }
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
