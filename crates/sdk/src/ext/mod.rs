// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level ergonomic [`ExtensionClient`] runtime built on [`OMachineClient`] and
//! [`ResilientExtensionConnection`], featuring bounded concurrency with non-blocking overload
//! shedding, 3-worker isolated tri-channel FIFO `Signal` delivery (`Fact`, `Custom`, `Stream`)
//! with overflow folding, panic-isolated Upcall handlers, non-blocking `on_registered`,
//! cooperative cancellation (`*Cancel` + signal shutdown), and liveness heartbeats (`*Progress`).

mod config;
mod context;
mod dispatch;
mod signal;

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use gateway::{
    CancelToken, ExtensionEvent, ExtensionSender, OMachineClient, ResilientExtensionConnection,
    Result,
};
use proto::capability::CapabilityGroup;
use proto::hook::{HookInput, HookOutput};
use proto::signal::{Signal, SignalChannel, SignalFilter};
use proto::skill::RemoteSkillSpec;
use proto::wire::{ExtensionRegistration, ExtensionServerFrame};
use proto::{CapabilityOutput, ExtensionConfigSnapshot, Value};

use config::ConfigSyncWorker;
pub use config::LiveExtensionConfig;
pub use context::{ExtensionCallContext, ExtensionSignalContext};
use dispatch::UpcallDispatcher;
use signal::SignalDispatcher;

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

    /// Creates a `"temporarily_unavailable"` handler error (safe for callers to retry shortly).
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("temporarily_unavailable", message)
    }

    /// Creates a `"timeout"` handler error.
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new("timeout", message)
    }

    /// Creates a general `"internal_error"` handler error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal_error", message)
    }
}

impl std::fmt::Display for ExtensionHandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for ExtensionHandlerError {}

/// Trait implemented by Rust extensions and bidirectional device nodes to serve any subset of the
/// 5 Extension Plane Upcalls (`#1 Capability`, `#2 Skill` via `sync_skills`, `#3 Hook`,
/// `#4 Signal`, `#5 Control`).
#[async_trait]
pub trait ExtensionHandler: Send + Sync + 'static {
    /// Called synchronously in-order on the transport receive loop right before spawning
    /// [`Self::on_registered`] whenever a `Registered` handshake completes, exposing the
    /// negotiated optional [`proto::ExtensionFeature`] wire names supported by the live host.
    ///
    /// Extensions whose behavior adapts to host capabilities (such as `slot_quota_16k`) can
    /// record the negotiated feature set here before `on_registered` reconciliation begins.
    async fn on_session_features(&self, _epoch: u64, _features: &BTreeSet<String>) {}

    /// Called asynchronously off the transport receive loop after each `Registered` handshake
    /// (ideal for reconciling Upcall #2 ephemeral remote skills via `sync_skills`).
    async fn on_registered(&self, _epoch: u64, _reconnected: bool) {}

    /// Called synchronously in-order on the transport receive loop whenever the Extension Plane
    /// transport disconnects or closes, strictly before any subsequent `on_registered` callback.
    ///
    /// Extensions running host-bound background loops (such as schedulers or pollers) should pause
    /// dispatching immediately until the next [`Self::on_registered`] reconciliation completes.
    async fn on_disconnected(&self, _will_retry: bool) {}

    /// Called asynchronously off the transport receive loop whenever host-managed declarative
    /// configuration is initially loaded or advances to a higher `revision`.
    async fn on_config_changed(&self, _config: Arc<ExtensionConfigSnapshot>) {}

    /// Upcall #1: executes a model-invoked capability within `(group, name)`, returning
    /// multimodal [`CapabilityOutput`] (`parts` + domain `is_error` flag) or an [`ExtensionHandlerError`].
    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        _args: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        Err(ExtensionHandlerError::not_found(format!(
            "unhandled capability '{group}.{name}'"
        )))
    }

    /// Upcall #3: executes a synchronous boundary hook for `hook_id`.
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

    /// Upcall #4: receives a post-commit fact, custom broadcast, or live-stream [`Signal`]
    /// on its channel's isolated FIFO worker (`Fact`, `Custom`, `Stream`).
    async fn on_signal(&self, _signal: Signal, _ctx: ExtensionSignalContext) {}

    /// Upcall #4: notified when the server ring or client signal queue on `channel` skipped `skipped` signals.
    async fn on_signal_lagged(&self, _channel: SignalChannel, _skipped: u64) {}

    /// Upcall #5: handles an authenticated `<namespace>.<action>` Control Plane RPC.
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
/// [`ResilientExtensionConnection`] (5 Upcalls), bounded panic-safe Upcall dispatcher, and
/// 3-worker isolated `SignalDispatcher`.
pub struct ExtensionClient {
    omachine: OMachineClient,
    conn: ResilientExtensionConnection,
    config: ExtensionClientConfig,
    live_config: LiveExtensionConfig,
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
        let live_config =
            LiveExtensionConfig::new(omachine.clone(), ExtensionConfigSnapshot::default());
        Self {
            omachine,
            conn,
            config,
            live_config,
        }
    }

    /// Seeds the cached [`LiveExtensionConfig`] with a snapshot pre-fetched prior to connecting,
    /// avoiding redundant `on_config_changed` delivery for the already-applied revision.
    #[must_use]
    pub fn with_initial_config(self, snapshot: ExtensionConfigSnapshot) -> Self {
        let _ = self.live_config.apply_if_newer(snapshot);
        self
    }

    /// Returns the underlying [`OMachineClient`] for invoking host Syscalls and Control Plane APIs.
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Returns a cloneable, lock-free [`LiveExtensionConfig`] handle updated automatically on
    /// registration, reconnect reconciliation, and `ConfigChanged` pushes.
    #[inline]
    #[must_use]
    pub fn config(&self) -> LiveExtensionConfig {
        self.live_config.clone()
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

    /// Runs the bounded Upcall dispatcher and 3-worker isolated FIFO `SignalDispatcher` against
    /// `handler` until `shutdown` fires or the connection permanently closes.
    pub async fn run<H: ExtensionHandler>(mut self, handler: Arc<H>, shutdown: CancelToken) {
        let dispatcher = UpcallDispatcher::new(
            Arc::clone(&handler),
            self.omachine.clone(),
            self.conn.sender(),
            self.live_config.clone(),
            self.config.max_concurrency,
        );
        let worker_cancel = shutdown.child();
        let signal_dispatcher = SignalDispatcher::spawn(
            &handler,
            &self.omachine,
            &self.live_config,
            self.config.signal_queue_capacity.max(1),
            &worker_cancel,
        );
        let config_worker =
            ConfigSyncWorker::spawn(&handler, &self.omachine, &self.live_config, &worker_cancel);

        loop {
            let Some(maybe_event) = shutdown.run_until_cancelled(self.conn.recv()).await else {
                break;
            };
            let Some(event) = maybe_event else {
                break;
            };
            match event {
                ExtensionEvent::Registered {
                    epoch,
                    reconnected,
                    features,
                } => {
                    // Record negotiated host features before config sync and `on_registered`
                    // reconciliation run so handlers observe live host capabilities immediately.
                    handler.on_session_features(epoch, &features).await;
                    // Reconcile host-managed config on initial connect and after every reconnect.
                    config_worker.request_sync();
                    // Run `on_registered` off the transport recv loop so handlers invoking
                    // `sync_capabilities`, `sync_skills`, or `subscribe_signals` cannot deadlock.
                    let h = Arc::clone(&handler);
                    tokio::spawn(async move {
                        h.on_registered(epoch, reconnected).await;
                    });
                }
                ExtensionEvent::ConfigChanged { revision } => {
                    if revision > self.live_config.revision()
                        || self.live_config.current().extension_id.is_empty()
                    {
                        config_worker.request_sync();
                    }
                }
                ExtensionEvent::Disconnected { will_retry, .. } => {
                    dispatcher.cancel_all();
                    handler.on_disconnected(will_retry).await;
                    if !will_retry {
                        break;
                    }
                }
                ExtensionEvent::Closed => {
                    dispatcher.cancel_all();
                    handler.on_disconnected(false).await;
                    break;
                }
                ExtensionEvent::Frame(frame) => match *frame {
                    ExtensionServerFrame::Signal { signal } => {
                        signal_dispatcher.enqueue_signal(signal);
                    }
                    ExtensionServerFrame::SignalLagged { channel, skipped } => {
                        signal_dispatcher.enqueue_lagged(channel, skipped);
                    }
                    other => dispatcher.dispatch_frame(other),
                },
            }
        }

        // Immediately cancel in-flight upcalls, config sync worker, and all 3 signal workers
        // (including on server `Shutdown` frames where the caller's `shutdown` token is still live).
        worker_cancel.cancel();
        dispatcher.cancel_all();
        self.conn.close();
        tokio::join!(signal_dispatcher.shutdown(), config_worker.shutdown());
    }
}
