// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Extension Plane direct connection ([`ExtensionConnection`]) and self-healing client
//! ([`ResilientExtensionConnection`]) with automatic re-registration, live state tracking across
//! reconnects, and monotonic `epoch` takeover.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use kernel::CancelToken;
use proto::Value;
use proto::capability::CapabilityGroup;
use proto::event::Part;
use proto::hook::HookOutput;
use proto::observe::ObserveFilter;
use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;
use tokio::sync::mpsc;

use super::ClientConfig;
use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_EXTENSION;

/// Direct single-session Extension Plane WebSocket connection (`WS /v1/extension`).
pub struct ExtensionConnection {
    ws: ClientWsSession<ExtensionClientFrame, ExtensionServerFrame>,
    protocol_version: String,
    epoch: u64,
}

impl ExtensionConnection {
    pub(super) async fn connect(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        registration: ExtensionRegistration,
    ) -> Result<Self> {
        let active = endpoints.active_endpoint();
        let mut ws = match ClientWsSession::connect(&config, &active, PATH_EXTENSION).await {
            Ok(ws) => ws,
            Err(err) if err.is_retryable() && endpoints.len() > 1 => {
                let best = endpoints
                    .probe_and_select(config.expected_machine_id.as_ref(), config.connect_timeout)
                    .await?;
                ClientWsSession::connect(&config, &best, PATH_EXTENSION).await?
            }
            Err(err) => return Err(err),
        };
        ws.send(&ExtensionClientFrame::Register(registration))
            .await?;

        let first = tokio::time::timeout(config.request_timeout, ws.recv())
            .await
            .map_err(|_| {
                GatewayError::Timeout("timed out awaiting extension registration ack".to_owned())
            })?;
        match first {
            Some(Ok(ExtensionServerFrame::Registered {
                protocol_version,
                epoch,
            })) => Ok(Self {
                ws,
                protocol_version,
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

    /// Returns the negotiated Extension Plane protocol version confirmed by the server.
    #[inline]
    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    /// Returns the monotonic `epoch` assigned to this extension session.
    #[inline]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Sends a raw [`ExtensionClientFrame`] over the active WebSocket.
    pub async fn send_frame(&self, frame: &ExtensionClientFrame) -> Result<()> {
        self.ws.send(frame).await
    }

    /// Atomically replaces this extension's registered capability groups without reconnecting.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.ws
            .send(&ExtensionClientFrame::CapabilitiesSync { groups })
            .await
    }

    /// Sends a capability liveness heartbeat resetting the kernel's `capability_idle_timeout`.
    pub async fn send_capability_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.ws
            .send(&ExtensionClientFrame::CapabilityProgress {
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
        self.ws
            .send(&ExtensionClientFrame::CapabilityResult {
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
        self.ws
            .send(&ExtensionClientFrame::HookProgress {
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
        self.ws
            .send(&ExtensionClientFrame::HookResult {
                call_id: call_id.into(),
                output,
                error,
            })
            .await
    }

    /// Dynamically updates or clears (`None`) this session's `Observe` subscription filter.
    pub async fn subscribe_observe(&self, filter: Option<ObserveFilter>) -> Result<()> {
        self.ws
            .send(&ExtensionClientFrame::ObserveSubscribe { filter })
            .await
    }

    /// Sends a successful Control Plane RPC payload for an in-flight `call_id`.
    pub async fn send_control_result(
        &self,
        call_id: impl Into<String>,
        payload: Value,
    ) -> Result<()> {
        self.ws
            .send(&ExtensionClientFrame::ControlResult {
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
        self.ws
            .send(&ExtensionClientFrame::ControlResult {
                call_id: call_id.into(),
                ok: false,
                payload: json!({ "code": code, "error": error.into() }),
            })
            .await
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

/// Lifecycle and dispatch events emitted by [`ResilientExtensionConnection`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionEvent {
    /// Connected and received server `Registered` confirmation with monotonic `epoch`.
    Registered { epoch: u64, reconnected: bool },
    /// Server dispatched a `Capability*`, `Hook*`, `Observe*`, or `Control*` frame.
    Inbound(ExtensionServerFrame),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client permanently closed.
    Closed,
}

/// Cloneable sender handle for transmitting frames onto a [`ResilientExtensionConnection`].
#[derive(Clone)]
pub struct ExtensionSender {
    outbound_tx: mpsc::Sender<ExtensionClientFrame>,
    registration: Arc<RwLock<ExtensionRegistration>>,
}

impl ExtensionSender {
    /// Atomically updates the tracked capability groups and transmits `CapabilitiesSync` on the live socket.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.registration
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .capability_groups
            .clone_from(&groups);
        self.send_frame(ExtensionClientFrame::CapabilitiesSync { groups })
            .await
    }

    /// Sends a capability liveness heartbeat for `call_id`.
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

    /// Sends the final execution result for capability `call_id`.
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

    /// Sends a hook liveness heartbeat for `call_id`.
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

    /// Sends the synchronous outcome for hook `call_id`.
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

    /// Updates the tracked `ObserveFilter` and transmits `ObserveSubscribe` on the live socket.
    pub async fn subscribe_observe(&self, filter: Option<ObserveFilter>) -> Result<()> {
        self.registration
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observe
            .clone_from(&filter);
        self.send_frame(ExtensionClientFrame::ObserveSubscribe { filter })
            .await
    }

    /// Sends a successful Control Plane RPC payload for `call_id`.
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

    /// Sends a structured Control Plane RPC error for `call_id`.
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

    async fn send_frame(&self, frame: ExtensionClientFrame) -> Result<()> {
        self.outbound_tx
            .send(frame)
            .await
            .map_err(|_| GatewayError::Closed("ResilientExtensionConnection is closed".to_owned()))
    }
}

/// Self-healing Extension Plane client that automatically reconnects with Exponential Backoff +
/// Full Jitter and re-registers its latest capability groups, hooks, observe filter, and control namespaces.
pub struct ResilientExtensionConnection {
    sender: ExtensionSender,
    events_rx: mpsc::Receiver<ExtensionEvent>,
    shutdown: CancelToken,
}

impl ResilientExtensionConnection {
    pub(super) fn spawn(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        registration: ExtensionRegistration,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<ExtensionClientFrame>(256);
        let (events_tx, events_rx) = mpsc::channel::<ExtensionEvent>(256);
        let registration = Arc::new(RwLock::new(registration));
        let shutdown = CancelToken::new();

        tokio::spawn(run_extension_reconnect_loop(
            config,
            endpoints,
            Arc::clone(&registration),
            outbound_rx,
            events_tx,
            shutdown.clone(),
        ));

        Self {
            sender: ExtensionSender {
                outbound_tx,
                registration,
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

    /// Atomically updates capability groups locally and syncs them over the active connection.
    pub async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.sender.sync_capabilities(groups).await
    }

    /// Sends a capability liveness heartbeat for `call_id`.
    pub async fn send_capability_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.sender.send_capability_progress(call_id, message).await
    }

    /// Sends the final execution result for capability `call_id`.
    pub async fn send_capability_result(
        &self,
        call_id: impl Into<String>,
        parts: Vec<Part>,
        is_error: bool,
    ) -> Result<()> {
        self.sender
            .send_capability_result(call_id, parts, is_error)
            .await
    }

    /// Sends a hook liveness heartbeat for `call_id`.
    pub async fn send_hook_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.sender.send_hook_progress(call_id, message).await
    }

    /// Sends the synchronous outcome for hook `call_id`.
    pub async fn send_hook_result(
        &self,
        call_id: impl Into<String>,
        output: Option<HookOutput>,
        error: Option<String>,
    ) -> Result<()> {
        self.sender.send_hook_result(call_id, output, error).await
    }

    /// Updates the live `ObserveFilter` locally and syncs it over the active connection.
    pub async fn subscribe_observe(&self, filter: Option<ObserveFilter>) -> Result<()> {
        self.sender.subscribe_observe(filter).await
    }

    /// Sends a successful Control Plane RPC payload for `call_id`.
    pub async fn send_control_result(
        &self,
        call_id: impl Into<String>,
        payload: Value,
    ) -> Result<()> {
        self.sender.send_control_result(call_id, payload).await
    }

    /// Sends a structured Control Plane RPC error for `call_id`.
    pub async fn send_control_error(
        &self,
        call_id: impl Into<String>,
        code: &str,
        error: impl Into<String>,
    ) -> Result<()> {
        self.sender.send_control_error(call_id, code, error).await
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
    config: Arc<ClientConfig>,
    endpoints: Arc<EndpointPool>,
    registration: Arc<RwLock<ExtensionRegistration>>,
    mut outbound_rx: mpsc::Receiver<ExtensionClientFrame>,
    events_tx: mpsc::Sender<ExtensionEvent>,
    shutdown: CancelToken,
) {
    let mut attempt: u32 = 0;
    let mut ever_connected = false;

    while !shutdown.is_cancelled() {
        let reg_snapshot = registration
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let conn_res = Box::pin(shutdown.run_until_cancelled(ExtensionConnection::connect(
            Arc::clone(&config),
            Arc::clone(&endpoints),
            reg_snapshot,
        )))
        .await;
        let Some(conn_res) = conn_res else {
            break;
        };

        let mut conn = match conn_res {
            Ok(conn) => conn,
            Err(err) => {
                let delay = err
                    .is_retryable()
                    .then(|| config.reconnect.next_delay(attempt))
                    .flatten();
                tracing::warn!(
                    plane = "extension",
                    attempt,
                    delay_ms = delay.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    error = %err,
                    "extension connection failed; scheduling reconnect"
                );
                if !notify_disconnect_and_wait(&events_tx, err.to_string(), delay, &shutdown).await
                {
                    break;
                }
                attempt = attempt.saturating_add(1);
                continue;
            }
        };

        let reconnected = ever_connected;
        ever_connected = true;
        let connected_at = tokio::time::Instant::now();
        if send_event_cancellable(
            &events_tx,
            ExtensionEvent::Registered {
                epoch: conn.epoch(),
                reconnected,
            },
            &shutdown,
        )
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
        if !notify_disconnect_and_wait(&events_tx, outcome.reason, delay, &shutdown).await {
            break;
        }
        attempt = attempt.saturating_add(1);
    }

    let _ = events_tx.try_send(ExtensionEvent::Closed);
}

const HEALTHY_SESSION_MIN_DURATION: Duration = Duration::from_secs(5);

struct SessionOutcome {
    reason: String,
    retryable: bool,
    healthy: bool,
}

async fn send_event_cancellable(
    events_tx: &mpsc::Sender<ExtensionEvent>,
    event: ExtensionEvent,
    shutdown: &CancelToken,
) -> std::result::Result<(), ()> {
    match shutdown.run_until_cancelled(events_tx.send(event)).await {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(()),
    }
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<ExtensionEvent>,
    error: String,
    delay: Option<Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if send_event_cancellable(
        events_tx,
        ExtensionEvent::Disconnected { error, will_retry },
        shutdown,
    )
    .await
    .is_err()
    {
        return false;
    }
    let Some(wait) = delay else {
        return false;
    };
    shutdown
        .run_until_cancelled(tokio::time::sleep(wait))
        .await
        .is_some()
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
                return SessionOutcome {
                    reason: "client shutting down".to_owned(),
                    retryable: false,
                    healthy: false,
                };
            }
            maybe_out = outbound_rx.recv() => {
                let Some(frame) = maybe_out else {
                    shutdown.cancel();
                    return SessionOutcome {
                        reason: "outbound handle dropped".to_owned(),
                        retryable: false,
                        healthy: false,
                    };
                };
                if let Err(err) = conn.ws.send(&frame).await {
                    return SessionOutcome {
                        reason: err.to_string(),
                        retryable: err.is_retryable(),
                        healthy: received_any_cmd
                            || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
                    };
                }
            }
            maybe_in = conn.recv() => {
                match maybe_in {
                    Some(Ok(cmd)) => {
                        received_any_cmd = true;
                        if send_event_cancellable(events_tx, ExtensionEvent::Inbound(cmd), shutdown)
                            .await
                            .is_err()
                        {
                            shutdown.cancel();
                            return SessionOutcome {
                                reason: "event receiver dropped".to_owned(),
                                retryable: false,
                                healthy: true,
                            };
                        }
                    }
                    Some(Err(err)) => {
                        return SessionOutcome {
                            reason: err.to_string(),
                            retryable: err.is_retryable(),
                            healthy: received_any_cmd
                                || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
                        };
                    }
                    None => {
                        return SessionOutcome {
                            reason: "connection ended".to_owned(),
                            retryable: true,
                            healthy: received_any_cmd
                                || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
                        };
                    }
                }
            }
        }
    }
}
