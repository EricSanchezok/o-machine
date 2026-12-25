// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Extension Plane direct connection ([`ExtensionConnection`]) and self-healing client
//! ([`ResilientExtensionConnection`]) sharing a single [`ExtensionSender`] handle, automatic
//! re-registration, stale-epoch outbound queue draining on reconnect, and monotonic `epoch` takeover.

use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};

use proto::Value;
use proto::cancel::CancelToken;
use proto::capability::CapabilityGroup;
use proto::event::Part;
use proto::hook::HookOutput;
use proto::signal::SignalFilter;
use proto::skill::RemoteSkillSpec;
use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;
use tokio::sync::mpsc;

use super::endpoints::EndpointPool;
use super::resilient::{
    SessionOutcome, connect_ws_with_failover, notify_disconnect_and_wait, send_event_cancellable,
};
use super::ws::{ClientWsSender, ClientWsSession};
use super::{ClientConfig, OMachineClient};
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_EXTENSION;

struct TrackedRegistration {
    inner: ExtensionRegistration,
    capabilities_gen: u64,
    signal_gen: u64,
}

#[derive(Clone)]
enum ExtensionSenderInner {
    Direct(ClientWsSender<ExtensionClientFrame>),
    Resilient {
        outbound_tx: mpsc::Sender<ExtensionClientFrame>,
        registration: Arc<RwLock<TrackedRegistration>>,
    },
}

/// Cloneable sender handle shared by both [`ExtensionConnection`] and [`ResilientExtensionConnection`].
#[derive(Clone)]
pub struct ExtensionSender {
    inner: ExtensionSenderInner,
}

impl ExtensionSender {
    /// Sends a raw [`ExtensionClientFrame`] over the active connection.
    pub async fn send_frame(&self, frame: ExtensionClientFrame) -> Result<()> {
        match &self.inner {
            ExtensionSenderInner::Direct(ws) => ws.send(&frame).await,
            ExtensionSenderInner::Resilient { outbound_tx, .. } => {
                outbound_tx.send(frame).await.map_err(|_| {
                    GatewayError::Closed("ResilientExtensionConnection is closed".to_owned())
                })
            }
        }
    }

    /// Atomically updates tracked capability groups (when resilient) and transmits `CapabilitiesSync`.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        if let ExtensionSenderInner::Resilient { registration, .. } = &self.inner {
            let mut guard = registration
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.inner.capability_groups.clone_from(&groups);
            guard.capabilities_gen = guard.capabilities_gen.wrapping_add(1);
        }
        self.send_frame(ExtensionClientFrame::CapabilitiesSync { groups })
            .await
    }

    /// Atomically replaces this extension's mounted ephemeral remote skills (`SkillsSync`).
    ///
    /// Deliberately does not persist ephemeral `BlobId` references into resilient reconnect
    /// `Register` snapshots so long outages past `ephemeral_blob_ttl` cannot wedge reconnection;
    /// resilient extensions reconcile and re-publish remote skills inside `on_registered`.
    pub async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()> {
        self.send_frame(ExtensionClientFrame::SkillsSync { skills })
            .await
    }

    /// Sends a capability liveness heartbeat resetting the kernel's `capability_idle_timeout`.
    pub async fn send_capability_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.send_frame(ExtensionClientFrame::CapabilityProgress {
            call_id: call_id.into(),
            message,
        })
        .await
    }

    /// Sends the final execution result for an in-flight capability `call_id`.
    pub async fn send_capability_result(
        &self,
        call_id: impl Into<String>,
        parts: Vec<Part>,
        is_error: bool,
    ) -> Result<()> {
        self.send_frame(ExtensionClientFrame::CapabilityResult {
            call_id: call_id.into(),
            parts,
            is_error,
        })
        .await
    }

    /// Sends a hook liveness heartbeat extending a `BeforeCapability` hook with `allow_heartbeat`.
    pub async fn send_hook_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.send_frame(ExtensionClientFrame::HookProgress {
            call_id: call_id.into(),
            message,
        })
        .await
    }

    /// Sends the synchronous outcome for an in-flight hook `call_id`.
    pub async fn send_hook_result(
        &self,
        call_id: impl Into<String>,
        output: Option<HookOutput>,
        error: Option<String>,
    ) -> Result<()> {
        self.send_frame(ExtensionClientFrame::HookResult {
            call_id: call_id.into(),
            output,
            error,
        })
        .await
    }

    /// Dynamically updates or clears (`None`) the live `SignalFilter` (persisted across reconnects).
    pub async fn subscribe_signals(&self, filter: Option<SignalFilter>) -> Result<()> {
        if let ExtensionSenderInner::Resilient { registration, .. } = &self.inner {
            let mut guard = registration
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.inner.signal_filter.clone_from(&filter);
            guard.signal_gen = guard.signal_gen.wrapping_add(1);
        }
        self.send_frame(ExtensionClientFrame::SignalSubscribe { filter })
            .await
    }

    /// Sends a successful Control Plane RPC payload for an in-flight `call_id`.
    pub async fn send_control_result(
        &self,
        call_id: impl Into<String>,
        payload: Value,
    ) -> Result<()> {
        self.send_frame(ExtensionClientFrame::ControlResult {
            call_id: call_id.into(),
            ok: true,
            payload,
        })
        .await
    }

    /// Sends a structured Control Plane RPC error for an in-flight `call_id`.
    pub async fn send_control_error(
        &self,
        call_id: impl Into<String>,
        code: &str,
        error: impl Into<String>,
    ) -> Result<()> {
        self.send_frame(ExtensionClientFrame::ControlResult {
            call_id: call_id.into(),
            ok: false,
            payload: json!({ "code": code, "error": error.into() }),
        })
        .await
    }
}

/// Direct single-session Extension Plane WebSocket connection (`WS /v1/extension`).
pub struct ExtensionConnection {
    ws: ClientWsSession<ExtensionClientFrame, ExtensionServerFrame>,
    protocol_version: String,
    api_level: u32,
    features: BTreeSet<String>,
    epoch: u64,
}

impl ExtensionConnection {
    pub(super) async fn connect(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        registration: ExtensionRegistration,
    ) -> Result<Self> {
        let mut ws = connect_ws_with_failover(&config, &endpoints, PATH_EXTENSION).await?;
        ws.send(&ExtensionClientFrame::Register(Box::new(registration)))
            .await?;

        let first = tokio::time::timeout(config.request_timeout, ws.recv())
            .await
            .map_err(|_| {
                GatewayError::Timeout("timed out awaiting extension registration ack".to_owned())
            })?;
        match first {
            Some(Ok(ExtensionServerFrame::Registered {
                protocol_version,
                api_level,
                features,
                epoch,
            })) => Ok(Self {
                ws,
                protocol_version,
                api_level,
                features,
                epoch,
            }),
            Some(Ok(other)) => {
                ws.close().await;
                Err(GatewayError::Codec(format!(
                    "expected Registered handshake ack, got {other:?}"
                )))
            }
            Some(Err(err)) => {
                ws.close().await;
                Err(err)
            }
            None => Err(GatewayError::Closed(
                "server closed extension connection during registration".to_owned(),
            )),
        }
    }

    /// Returns the negotiated [`CodecKind`] active on this connection.
    #[inline]
    pub const fn codec(&self) -> CodecKind {
        self.ws.codec()
    }

    #[inline]
    pub(super) const fn server_profile_version(&self) -> Option<u64> {
        self.ws.server_profile_version()
    }

    /// Returns the negotiated Extension Plane protocol version confirmed by the server.
    #[inline]
    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    /// Returns the negotiated Extension Plane `api_level` confirmed by the server.
    #[inline]
    pub const fn api_level(&self) -> u32 {
        self.api_level
    }

    /// Returns the negotiated optional Extension Plane `features` intersection.
    #[inline]
    pub fn features(&self) -> &BTreeSet<String> {
        &self.features
    }

    /// Returns the monotonic `epoch` assigned to this extension session.
    #[inline]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns a cloneable [`ExtensionSender`] handle backed by this direct connection.
    pub fn sender(&self) -> ExtensionSender {
        ExtensionSender {
            inner: ExtensionSenderInner::Direct(self.ws.sender()),
        }
    }

    /// Sends a raw [`ExtensionClientFrame`] over the active WebSocket.
    pub async fn send_frame(&self, frame: &ExtensionClientFrame) -> Result<()> {
        self.ws.send(frame).await
    }

    /// Receives the next server-dispatched [`ExtensionServerFrame`].
    pub async fn recv(&mut self) -> Option<Result<ExtensionServerFrame>> {
        self.ws.recv().await
    }

    /// Cleanly disconnects the extension session (atomically releasing all mounted registries).
    pub async fn close(&self) {
        self.ws.close().await;
    }
}

/// Lifecycle and dispatch events emitted by [`ResilientExtensionConnection`] (symmetric with [`super::DataEvent`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionEvent {
    /// Connected and received server `Registered` confirmation with monotonic `epoch` and the
    /// negotiated optional [`proto::ExtensionFeature`] wire names supported by the host.
    Registered {
        epoch: u64,
        reconnected: bool,
        features: BTreeSet<String>,
    },
    /// Host-managed declarative config advanced to `revision`; extension should pull `"ext.config.self"`.
    ConfigChanged { revision: u64 },
    /// Server dispatched a `Capability*`, `Hook*`, `Signal*`, or `Control*` frame.
    Frame(Box<ExtensionServerFrame>),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client permanently closed.
    Closed,
}

/// Self-healing Extension Plane client that automatically reconnects with Exponential Backoff +
/// Full Jitter and re-registers its latest capability groups, hooks, signal filter, and control namespaces.
pub struct ResilientExtensionConnection {
    sender: ExtensionSender,
    events_rx: mpsc::Receiver<ExtensionEvent>,
    shutdown: CancelToken,
}

impl ResilientExtensionConnection {
    pub(super) fn spawn(client: OMachineClient, registration: ExtensionRegistration) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<ExtensionClientFrame>(256);
        let (events_tx, events_rx) = mpsc::channel::<ExtensionEvent>(256);
        let registration = Arc::new(RwLock::new(TrackedRegistration {
            inner: registration,
            capabilities_gen: 0,
            signal_gen: 0,
        }));
        let shutdown = CancelToken::new();

        tokio::spawn(run_extension_reconnect_loop(
            client,
            Arc::clone(&registration),
            outbound_rx,
            events_tx,
            shutdown.clone(),
        ));

        Self {
            sender: ExtensionSender {
                inner: ExtensionSenderInner::Resilient {
                    outbound_tx,
                    registration,
                },
            },
            events_rx,
            shutdown,
        }
    }

    /// Returns a cloneable [`ExtensionSender`] handle usable from concurrent handler tasks.
    #[inline]
    pub fn sender(&self) -> ExtensionSender {
        self.sender.clone()
    }

    /// Receives the next lifecycle or server-dispatch [`ExtensionEvent`].
    pub async fn recv(&mut self) -> Option<ExtensionEvent> {
        self.events_rx.recv().await
    }

    /// Permanently shuts down this Extension Plane client.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ResilientExtensionConnection {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_extension_reconnect_loop(
    client: OMachineClient,
    registration: Arc<RwLock<TrackedRegistration>>,
    mut outbound_rx: mpsc::Receiver<ExtensionClientFrame>,
    events_tx: mpsc::Sender<ExtensionEvent>,
    shutdown: CancelToken,
) {
    let config = Arc::clone(&client.config);
    let endpoints = Arc::clone(&client.endpoints);
    let mut attempt: u32 = 0;
    let mut ever_connected = false;

    while !shutdown.is_cancelled() {
        if ever_connected {
            endpoints.invalidate_verified();
        }
        let Some(conn_res) = Box::pin(shutdown.run_until_cancelled(connect_and_prepare(
            &config,
            &endpoints,
            &registration,
            &mut outbound_rx,
        )))
        .await
        else {
            break;
        };

        let mut conn = match conn_res {
            Ok(conn) => conn,
            Err(err) => {
                let delay = config.reconnect.delay_for_error(attempt, &err);
                tracing::warn!(
                    plane = "extension",
                    attempt,
                    delay_ms = delay.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    error = %err,
                    "extension connection failed; scheduling reconnect"
                );
                if !notify_disconnect_and_wait(
                    &events_tx,
                    err.to_string(),
                    delay,
                    &shutdown,
                    |error, will_retry| ExtensionEvent::Disconnected { error, will_retry },
                )
                .await
                {
                    break;
                }
                attempt = attempt.saturating_add(1);
                continue;
            }
        };

        client
            .sync_identity_if_stale(conn.server_profile_version())
            .await;

        let reconnected = ever_connected;
        ever_connected = true;
        let connected_at = tokio::time::Instant::now();
        let registered_ev = ExtensionEvent::Registered {
            epoch: conn.epoch(),
            reconnected,
            features: conn.features().clone(),
        };
        if send_event_cancellable(&events_tx, registered_ev, &shutdown)
            .await
            .is_err()
        {
            conn.close().await;
            break;
        }

        let outcome = drive_extension_session(
            &mut conn,
            &mut outbound_rx,
            &events_tx,
            &shutdown,
            connected_at,
        )
        .await;
        if shutdown.is_cancelled() {
            conn.close().await;
            break;
        }

        if outcome.healthy {
            attempt = 0;
        }
        let delay = if outcome.retryable {
            config.reconnect.next_delay(attempt)
        } else {
            None
        };
        if !notify_disconnect_and_wait(
            &events_tx,
            outcome.reason,
            delay,
            &shutdown,
            |error, will_retry| ExtensionEvent::Disconnected { error, will_retry },
        )
        .await
        {
            break;
        }
        attempt = attempt.saturating_add(1);
    }

    let _ = events_tx.try_send(ExtensionEvent::Closed);
}

async fn connect_and_prepare(
    config: &Arc<ClientConfig>,
    endpoints: &Arc<EndpointPool>,
    registration: &Arc<RwLock<TrackedRegistration>>,
    outbound_rx: &mut mpsc::Receiver<ExtensionClientFrame>,
) -> Result<ExtensionConnection> {
    let (reg_snapshot, snap_caps_gen, snap_signal_gen) = {
        let guard = registration
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.inner.clone(),
            guard.capabilities_gen,
            guard.signal_gen,
        )
    };
    let conn =
        ExtensionConnection::connect(Arc::clone(config), Arc::clone(endpoints), reg_snapshot)
            .await?;

    // Drain any frames queued during the handshake (both initial connect and reconnect) before
    // reconciling authoritative per-upcall state deltas below, preventing duplicate or stale
    // epoch frames from overwriting newer state.
    let dropped = drain_stale_outbound(outbound_rx);
    if dropped > 0 {
        tracing::debug!(
            epoch = conn.epoch(),
            dropped,
            "drained queued pre-registration outbound frames before entering extension epoch"
        );
    }
    if let Err(err) =
        reconcile_mid_handshake_updates(&conn, registration, snap_caps_gen, snap_signal_gen).await
    {
        conn.close().await;
        return Err(err);
    }
    Ok(conn)
}

fn drain_stale_outbound(outbound_rx: &mut mpsc::Receiver<ExtensionClientFrame>) -> usize {
    let mut dropped = 0_usize;
    while outbound_rx.try_recv().is_ok() {
        dropped += 1;
    }
    dropped
}

async fn reconcile_mid_handshake_updates(
    conn: &ExtensionConnection,
    registration: &Arc<RwLock<TrackedRegistration>>,
    snap_caps_gen: u64,
    snap_signal_gen: u64,
) -> Result<()> {
    let (caps_update, signal_update) = {
        let guard = registration
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let caps = (guard.capabilities_gen != snap_caps_gen)
            .then(|| guard.inner.capability_groups.clone());
        let signal =
            (guard.signal_gen != snap_signal_gen).then(|| guard.inner.signal_filter.clone());
        (caps, signal)
    };
    if let Some(groups) = caps_update {
        conn.send_frame(&ExtensionClientFrame::CapabilitiesSync { groups })
            .await?;
    }
    if let Some(filter) = signal_update {
        conn.send_frame(&ExtensionClientFrame::SignalSubscribe { filter })
            .await?;
    }
    Ok(())
}

async fn drive_extension_session(
    conn: &mut ExtensionConnection,
    outbound_rx: &mut mpsc::Receiver<ExtensionClientFrame>,
    events_tx: &mpsc::Sender<ExtensionEvent>,
    shutdown: &CancelToken,
    connected_at: tokio::time::Instant,
) -> SessionOutcome {
    let mut received_any_cmd = false;
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                return SessionOutcome::shutdown("client shutting down", false);
            }
            maybe_out = outbound_rx.recv() => {
                let Some(frame) = maybe_out else {
                    shutdown.cancel();
                    return SessionOutcome::shutdown("outbound handle dropped", false);
                };
                if let Err(err) = conn.ws.send(&frame).await {
                    return SessionOutcome::from_error(&err, received_any_cmd, connected_at);
                }
            }
            maybe_in = conn.recv() => {
                match maybe_in {
                    Some(Ok(ExtensionServerFrame::Shutdown { reason })) => {
                        return SessionOutcome::shutdown(reason, true);
                    }
                    Some(Ok(ExtensionServerFrame::ConfigChanged { revision })) => {
                        received_any_cmd = true;
                        if send_event_cancellable(
                            events_tx,
                            ExtensionEvent::ConfigChanged { revision },
                            shutdown,
                        )
                        .await
                        .is_err()
                        {
                            shutdown.cancel();
                            return SessionOutcome::shutdown("event receiver dropped", true);
                        }
                    }
                    Some(Ok(cmd)) => {
                        received_any_cmd = true;
                        if send_event_cancellable(
                            events_tx,
                            ExtensionEvent::Frame(Box::new(cmd)),
                            shutdown,
                        )
                            .await
                            .is_err()
                        {
                            shutdown.cancel();
                            return SessionOutcome::shutdown("event receiver dropped", true);
                        }
                    }
                    Some(Err(err)) => {
                        return SessionOutcome::from_error(&err, received_any_cmd, connected_at);
                    }
                    None => {
                        return SessionOutcome::ended(received_any_cmd, connected_at);
                    }
                }
            }
        }
    }
}
