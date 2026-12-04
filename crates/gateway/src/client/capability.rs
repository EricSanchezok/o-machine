// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability Plane direct connection ([`CapabilityConnection`]) and self-healing remote-node
//! client ([`ResilientCapabilityConnection`]) with automatic re-registration and monotonic `epoch`
//! takeover.

use std::sync::Arc;

use kernel::CancelToken;
use proto::capability::CapabilityGroup;
use proto::event::{Part, Source};
use proto::wire::{CapabilityNodeFrame, CapabilityServerFrame};
use tokio::sync::mpsc;

use super::ClientConfig;
use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_CAPABILITY;

/// Direct single-session Capability Plane remote-node WebSocket connection.
pub struct CapabilityConnection {
    ws: ClientWsSession<CapabilityNodeFrame, CapabilityServerFrame>,
}

impl CapabilityConnection {
    pub(super) async fn connect(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        source: Source,
        groups: Vec<CapabilityGroup>,
    ) -> Result<Self> {
        let active = endpoints.active_endpoint();
        let ws = match ClientWsSession::connect(&config, &active, PATH_CAPABILITY).await {
            Ok(ws) => ws,
            Err(err) if err.is_retryable() && endpoints.len() > 1 => {
                let best = endpoints
                    .probe_and_select(config.expected_machine_id.as_ref(), config.connect_timeout)
                    .await?;
                ClientWsSession::connect(&config, &best, PATH_CAPABILITY).await?
            }
            Err(err) => return Err(err),
        };
        ws.send(&CapabilityNodeFrame::Register { source, groups })
            .await?;
        Ok(Self { ws })
    }

    /// Returns the negotiated [`CodecKind`] active on this connection.
    #[inline]
    pub const fn codec(&self) -> CodecKind {
        self.ws.codec()
    }

    /// Sends a heartbeat progress note resetting the kernel's `capability_idle_timeout` watchdog.
    pub async fn send_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.ws
            .send(&CapabilityNodeFrame::InvokeProgress {
                call_id: call_id.into(),
                message,
            })
            .await
    }

    /// Sends the final execution result for an in-flight `call_id`.
    pub async fn send_result(
        &self,
        call_id: impl Into<String>,
        parts: Vec<Part>,
        is_error: bool,
    ) -> Result<()> {
        self.ws
            .send(&CapabilityNodeFrame::InvokeResult {
                call_id: call_id.into(),
                parts,
                is_error,
            })
            .await
    }

    /// Receives the next cloud-dispatched [`CapabilityServerFrame`] (`Invoke` or `Cancel`).
    pub async fn recv(&mut self) -> Option<Result<CapabilityServerFrame>> {
        self.ws.recv().await
    }

    /// Cleanly disconnects the remote capability node (releasing all node-scoped leases).
    pub async fn close(&self) {
        self.ws.close().await;
    }
}

/// Lifecycle and dispatch events emitted by [`ResilientCapabilityConnection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityEvent {
    /// Connected and sent initial `CapabilityNodeFrame::Register`.
    Registered { reconnected: bool },
    /// Cloud dispatched an `Invoke` or `Cancel` frame.
    Inbound(CapabilityServerFrame),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client permanently closed.
    Closed,
}

/// Self-healing remote-node Capability Plane client that automatically reconnects with
/// Exponential Backoff + Full Jitter and re-registers its capability groups.
pub struct ResilientCapabilityConnection {
    outbound_tx: mpsc::Sender<CapabilityNodeFrame>,
    events_rx: mpsc::Receiver<CapabilityEvent>,
    shutdown: CancelToken,
}

impl ResilientCapabilityConnection {
    pub(super) fn spawn(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        source: Source,
        groups: Vec<CapabilityGroup>,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<CapabilityNodeFrame>(128);
        let (events_tx, events_rx) = mpsc::channel::<CapabilityEvent>(256);
        let shutdown = CancelToken::new();

        tokio::spawn(run_capability_reconnect_loop(
            config,
            endpoints,
            source,
            groups,
            outbound_rx,
            events_tx,
            shutdown.clone(),
        ));

        Self {
            outbound_tx,
            events_rx,
            shutdown,
        }
    }

    /// Sends a heartbeat progress note for an active `call_id`.
    pub async fn send_progress(
        &self,
        call_id: impl Into<String>,
        message: Option<String>,
    ) -> Result<()> {
        self.outbound_tx
            .send(CapabilityNodeFrame::InvokeProgress {
                call_id: call_id.into(),
                message,
            })
            .await
            .map_err(|_| GatewayError::Closed("ResilientCapabilityConnection is closed".to_owned()))
    }

    /// Sends an execution result for an active `call_id`.
    pub async fn send_result(
        &self,
        call_id: impl Into<String>,
        parts: Vec<Part>,
        is_error: bool,
    ) -> Result<()> {
        self.outbound_tx
            .send(CapabilityNodeFrame::InvokeResult {
                call_id: call_id.into(),
                parts,
                is_error,
            })
            .await
            .map_err(|_| GatewayError::Closed("ResilientCapabilityConnection is closed".to_owned()))
    }

    /// Receives the next lifecycle or cloud-dispatch event.
    pub async fn recv(&mut self) -> Option<CapabilityEvent> {
        self.events_rx.recv().await
    }

    /// Permanently shuts down this remote capability node client.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ResilientCapabilityConnection {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_capability_reconnect_loop(
    config: Arc<ClientConfig>,
    endpoints: Arc<EndpointPool>,
    source: Source,
    groups: Vec<CapabilityGroup>,
    mut outbound_rx: mpsc::Receiver<CapabilityNodeFrame>,
    events_tx: mpsc::Sender<CapabilityEvent>,
    shutdown: CancelToken,
) {
    let mut attempt: u32 = 0;
    let mut ever_connected = false;

    while !shutdown.is_cancelled() {
        let conn_res = Box::pin(shutdown.run_until_cancelled(CapabilityConnection::connect(
            Arc::clone(&config),
            Arc::clone(&endpoints),
            source.clone(),
            groups.clone(),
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
                    plane = "capability",
                    attempt,
                    delay_ms = delay.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    error = %err,
                    "client connection failed; scheduling reconnect"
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
            CapabilityEvent::Registered { reconnected },
            &shutdown,
        )
        .await
        .is_err()
        {
            conn.close().await;
            break;
        }

        let outcome = drive_capability_session(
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

    let _ = events_tx.try_send(CapabilityEvent::Closed);
}

const HEALTHY_SESSION_MIN_DURATION: std::time::Duration = std::time::Duration::from_secs(5);

struct SessionOutcome {
    reason: String,
    retryable: bool,
    healthy: bool,
}

async fn send_event_cancellable(
    events_tx: &mpsc::Sender<CapabilityEvent>,
    event: CapabilityEvent,
    shutdown: &CancelToken,
) -> std::result::Result<(), ()> {
    match shutdown.run_until_cancelled(events_tx.send(event)).await {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(()),
    }
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<CapabilityEvent>,
    error: String,
    delay: Option<std::time::Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if send_event_cancellable(
        events_tx,
        CapabilityEvent::Disconnected { error, will_retry },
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

async fn drive_capability_session(
    conn: &mut CapabilityConnection,
    outbound_rx: &mut mpsc::Receiver<CapabilityNodeFrame>,
    events_tx: &mpsc::Sender<CapabilityEvent>,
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
                        if send_event_cancellable(events_tx, CapabilityEvent::Inbound(cmd), shutdown)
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
