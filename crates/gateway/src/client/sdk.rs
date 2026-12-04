// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level ergonomic [`ExtensionClient`] SDK built on [`OMachineClient`] and
//! [`ResilientExtensionConnection`], featuring bounded concurrency, strict FIFO single-consumer
//! `Observe` delivery with overflow folding, panic-isolated Upcall handlers, non-blocking
//! `on_registered`, cooperative cancellation (`*Cancel`), and liveness heartbeats (`*Progress`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::Value;
use proto::cancel::CancelToken;
use proto::capability::CapabilityGroup;
use proto::event::Part;
use proto::hook::{HookInput, HookOutput};
use proto::observe::{ObserveChannel, ObserveEvent, ObserveFilter};
use proto::wire::{ExtensionRegistration, ExtensionServerFrame};
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tokio::sync::{Semaphore, mpsc};

use super::OMachineClient;
use super::extension::{ExtensionEvent, ExtensionSender, ResilientExtensionConnection};
use crate::error::Result;

/// Operational backpressure and concurrency limits for [`ExtensionClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtensionClientConfig {
    /// Maximum concurrent in-flight Upcall invocations (`Capability` + `Hook` + `Control`; default `64`).
    pub max_concurrency: usize,
    /// Bounded FIFO queue depth for `Observe` events before folding overflow into `ObserveLagged` (default `512`).
    pub observe_queue_capacity: usize,
}

impl Default for ExtensionClientConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 64,
            observe_queue_capacity: 512,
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

    /// Upcall #3: receives an asynchronous post-commit or live-stream [`ObserveEvent`] in strict FIFO order.
    async fn on_observe(&self, _event: ObserveEvent) {}

    /// Upcall #3: notified when the server ring or client observe queue on `channel` skipped `skipped` events.
    async fn on_observe_lagged(&self, _channel: ObserveChannel, _skipped: u64) {}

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

    /// Returns a cloneable [`ExtensionSender`] for out-of-band `sync_capabilities` or `subscribe_observe`.
    #[inline]
    pub fn sender(&self) -> ExtensionSender {
        self.conn.sender()
    }

    /// Atomically replaces this extension's exposed [`CapabilityGroup`]s without reconnecting.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.conn.sender().sync_capabilities(groups).await
    }

    /// Dynamically updates or disables (`None`) this extension's live `ObserveFilter`.
    pub async fn subscribe_observe(&self, filter: Option<ObserveFilter>) -> Result<()> {
        self.conn.sender().subscribe_observe(filter).await
    }

    /// Runs the bounded Upcall dispatch loop and sequential FIFO `Observe` worker against `handler`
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
        let observe_queue = ObserveQueue::spawn(
            Arc::clone(&handler),
            self.config.observe_queue_capacity.max(1),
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
                    // `sync_capabilities` or `subscribe_observe` cannot deadlock the socket pump.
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
                    dispatch_inbound_frame(frame, &dispatch_ctx, &observe_queue);
                }
            }
        }

        cancel_all_inflight(&inflight);
        self.conn.close();
        observe_queue.shutdown().await;
    }
}

enum ObserveItem {
    Event(ObserveEvent),
    Lagged {
        channel: ObserveChannel,
        skipped: u64,
    },
}

struct ChannelPipe {
    tx: Option<mpsc::Sender<ObserveItem>>,
    dropped: Arc<AtomicU64>,
    channel: ObserveChannel,
}

impl ChannelPipe {
    fn enqueue_event(&self, event: ObserveEvent) {
        let Some(tx) = &self.tx else {
            return;
        };
        let overflow = self.dropped.swap(0, Ordering::AcqRel);
        if overflow > 0 {
            let lagged = ObserveItem::Lagged {
                channel: self.channel,
                skipped: overflow,
            };
            match tx.try_send(lagged) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.dropped
                        .fetch_add(overflow.saturating_add(1), Ordering::AcqRel);
                    return;
                }
                Err(TrySendError::Closed(_)) => return,
            }
        }
        if matches!(
            tx.try_send(ObserveItem::Event(event)),
            Err(TrySendError::Full(_))
        ) {
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn enqueue_lagged(&self, skipped: u64) {
        let Some(tx) = &self.tx else {
            return;
        };
        let total = self
            .dropped
            .swap(0, Ordering::AcqRel)
            .saturating_add(skipped);
        if total == 0 {
            return;
        }
        let lagged = ObserveItem::Lagged {
            channel: self.channel,
            skipped: total,
        };
        if matches!(tx.try_send(lagged), Err(TrySendError::Full(_))) {
            self.dropped.fetch_add(total, Ordering::AcqRel);
        }
    }
}

struct ObserveQueue {
    fact: ChannelPipe,
    stream: ChannelPipe,
    worker: tokio::task::JoinHandle<()>,
}

impl ObserveQueue {
    fn spawn<H: ExtensionHandler>(handler: Arc<H>, capacity: usize, shutdown: CancelToken) -> Self {
        let (fact_tx, mut fact_rx) = mpsc::channel::<ObserveItem>(capacity.max(16));
        let (stream_tx, mut stream_rx) = mpsc::channel::<ObserveItem>(capacity.max(16));
        let fact_dropped = Arc::new(AtomicU64::new(0));
        let stream_dropped = Arc::new(AtomicU64::new(0));
        let worker_fact_dropped = Arc::clone(&fact_dropped);
        let worker_stream_dropped = Arc::clone(&stream_dropped);

        let worker = tokio::spawn(async move {
            let mut fact_open = true;
            let mut stream_open = true;
            while fact_open || stream_open {
                let Some(item) = next_observe_item(
                    &mut fact_rx,
                    &mut stream_rx,
                    &mut fact_open,
                    &mut stream_open,
                    &worker_fact_dropped,
                    &worker_stream_dropped,
                    &shutdown,
                )
                .await
                else {
                    break;
                };
                // Isolate handler panics while preserving strict sequential FIFO delivery.
                let h = Arc::clone(&handler);
                if let Err(err) = tokio::spawn(async move {
                    match item {
                        ObserveItem::Event(ev) => h.on_observe(ev).await,
                        ObserveItem::Lagged { channel, skipped } => {
                            h.on_observe_lagged(channel, skipped).await;
                        }
                    }
                })
                .await
                {
                    tracing::error!(error = %err, "extension observe handler panicked");
                }
            }
        });
        Self {
            fact: ChannelPipe {
                tx: Some(fact_tx),
                dropped: fact_dropped,
                channel: ObserveChannel::Fact,
            },
            stream: ChannelPipe {
                tx: Some(stream_tx),
                dropped: stream_dropped,
                channel: ObserveChannel::Stream,
            },
            worker,
        }
    }

    fn enqueue_event(&self, event: ObserveEvent) {
        match event.topic().channel() {
            ObserveChannel::Fact => self.fact.enqueue_event(event),
            ObserveChannel::Stream => self.stream.enqueue_event(event),
        }
    }

    fn enqueue_lagged(&self, channel: ObserveChannel, skipped: u64) {
        match channel {
            ObserveChannel::Fact => self.fact.enqueue_lagged(skipped),
            ObserveChannel::Stream => self.stream.enqueue_lagged(skipped),
        }
    }

    async fn shutdown(mut self) {
        drop(self.fact.tx.take());
        drop(self.stream.tx.take());
        let _ = self.worker.await;
    }
}

fn try_pop_channel(
    rx: &mut mpsc::Receiver<ObserveItem>,
    open: &mut bool,
    dropped: &AtomicU64,
    channel: ObserveChannel,
) -> Option<ObserveItem> {
    if !*open {
        return None;
    }
    match rx.try_recv() {
        Ok(item) => Some(item),
        Err(TryRecvError::Empty) => {
            let trailing = dropped.swap(0, Ordering::AcqRel);
            (trailing > 0).then_some(ObserveItem::Lagged {
                channel,
                skipped: trailing,
            })
        }
        Err(TryRecvError::Disconnected) => {
            *open = false;
            let trailing = dropped.swap(0, Ordering::AcqRel);
            (trailing > 0).then_some(ObserveItem::Lagged {
                channel,
                skipped: trailing,
            })
        }
    }
}

async fn next_observe_item(
    fact_rx: &mut mpsc::Receiver<ObserveItem>,
    stream_rx: &mut mpsc::Receiver<ObserveItem>,
    fact_open: &mut bool,
    stream_open: &mut bool,
    fact_dropped: &AtomicU64,
    stream_dropped: &AtomicU64,
    shutdown: &CancelToken,
) -> Option<ObserveItem> {
    loop {
        // Biased priority: always drain durable facts before ephemeral stream slices.
        if let Some(item) = try_pop_channel(fact_rx, fact_open, fact_dropped, ObserveChannel::Fact)
        {
            return Some(item);
        }
        if let Some(item) = try_pop_channel(
            stream_rx,
            stream_open,
            stream_dropped,
            ObserveChannel::Stream,
        ) {
            return Some(item);
        }
        if !*fact_open && !*stream_open {
            return None;
        }
        let recv_fut = async {
            tokio::select! {
                biased;
                res = fact_rx.recv(), if *fact_open => (ObserveChannel::Fact, res),
                res = stream_rx.recv(), if *stream_open => (ObserveChannel::Stream, res),
            }
        };
        let (ch, maybe_item) = shutdown.run_until_cancelled(recv_fut).await?;
        match maybe_item {
            Some(item) => return Some(item),
            None => match ch {
                ObserveChannel::Fact => *fact_open = false,
                ObserveChannel::Stream => *stream_open = false,
            },
        }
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
    observe: &ObserveQueue,
) {
    match frame {
        ExtensionServerFrame::Registered { .. } | ExtensionServerFrame::Shutdown { .. } => {}
        ExtensionServerFrame::CapabilityInvoke {
            call_id,
            group,
            name,
            args,
        } => {
            spawn_upcall_task(
                ctx,
                UpcallJob::Capability {
                    call_id,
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
            namespace,
            action,
            payload,
        } => {
            spawn_upcall_task(
                ctx,
                UpcallJob::Control {
                    call_id,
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
        ExtensionServerFrame::ObserveEvent { event } => observe.enqueue_event(event),
        ExtensionServerFrame::ObserveLagged { channel, skipped } => {
            observe.enqueue_lagged(channel, skipped);
        }
    }
}

fn spawn_upcall_task<H: ExtensionHandler>(ctx: &UpcallDispatchCtx<H>, job: UpcallJob) {
    let call_id = job.call_id().to_owned();
    let kind = job.kind();
    let cancel = register_inflight(&ctx.inflight, &call_id);
    let call_ctx = ExtensionCallContext {
        call_id: call_id.clone(),
        kind,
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
