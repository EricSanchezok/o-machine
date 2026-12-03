// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability Plane direct connection ([`CapabilityConnection`]) and self-healing remote-node
//! client ([`ResilientCapabilityClient`]) with automatic re-registration and monotonic `epoch`
//! takeover.

use std::sync::Arc;

use kernel::CancelToken;
use proto::capability::CapabilityGroup;
use proto::event::{Part, Source};
use proto::wire::{CapabilityInbound, CapabilityOutbound};
use tokio::sync::mpsc;

use super::GatewayClientConfig;
use super::ws::ClientWsSession;
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_CAPABILITY;

/// Direct single-session Capability Plane remote-node WebSocket connection.
pub struct CapabilityConnection {
    ws: ClientWsSession<CapabilityOutbound, CapabilityInbound>,
}

impl CapabilityConnection {
    pub(super) async fn connect(
        config: Arc<GatewayClientConfig>,
        source: Source,
        groups: Vec<CapabilityGroup>,
    ) -> Result<Self> {
        let ws = ClientWsSession::connect(&config, PATH_CAPABILITY).await?;
        ws.send(&CapabilityOutbound::Register { source, groups })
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
            .send(&CapabilityOutbound::InvokeProgress {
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
            .send(&CapabilityOutbound::InvokeResult {
                call_id: call_id.into(),
                parts,
                is_error,
            })
            .await
    }

    /// Receives the next cloud-dispatched [`CapabilityInbound`] (`Invoke` or `Cancel`).
    pub async fn recv(&mut self) -> Option<Result<CapabilityInbound>> {
        self.ws.recv().await
    }

    /// Cleanly disconnects the remote capability node (releasing all node-scoped leases).
    pub async fn close(&self) {
        self.ws.close().await;
    }
}

/// Lifecycle and dispatch events emitted by [`ResilientCapabilityClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityClientEvent {
    /// Connected and sent initial `CapabilityOutbound::Register`.
    Registered { reconnected: bool },
    /// Cloud dispatched an `Invoke` or `Cancel` frame.
    Inbound(CapabilityInbound),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client permanently closed.
    Closed,
}

/// Self-healing remote-node Capability Plane client that automatically reconnects with
/// Exponential Backoff + Full Jitter and re-registers its capability groups.
pub struct ResilientCapabilityClient {
    outbound_tx: mpsc::Sender<CapabilityOutbound>,
    events_rx: mpsc::Receiver<CapabilityClientEvent>,
    shutdown: CancelToken,
}

impl ResilientCapabilityClient {
    pub(super) fn spawn(
        config: Arc<GatewayClientConfig>,
        source: Source,
        groups: Vec<CapabilityGroup>,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<CapabilityOutbound>(128);
        let (events_tx, events_rx) = mpsc::channel::<CapabilityClientEvent>(256);
        let shutdown = CancelToken::new();

        tokio::spawn(run_capability_reconnect_loop(
            config,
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
            .send(CapabilityOutbound::InvokeProgress {
                call_id: call_id.into(),
                message,
            })
            .await
            .map_err(|_| GatewayError::Closed("ResilientCapabilityClient is closed".to_owned()))
    }

    /// Sends an execution result for an active `call_id`.
    pub async fn send_result(
        &self,
        call_id: impl Into<String>,
        parts: Vec<Part>,
        is_error: bool,
    ) -> Result<()> {
        self.outbound_tx
            .send(CapabilityOutbound::InvokeResult {
                call_id: call_id.into(),
                parts,
                is_error,
            })
            .await
            .map_err(|_| GatewayError::Closed("ResilientCapabilityClient is closed".to_owned()))
    }

    /// Receives the next lifecycle or cloud-dispatch event.
    pub async fn recv(&mut self) -> Option<CapabilityClientEvent> {
        self.events_rx.recv().await
    }

    /// Permanently shuts down this remote capability node client.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ResilientCapabilityClient {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_capability_reconnect_loop(
    config: Arc<GatewayClientConfig>,
    source: Source,
    groups: Vec<CapabilityGroup>,
    mut outbound_rx: mpsc::Receiver<CapabilityOutbound>,
    events_tx: mpsc::Sender<CapabilityClientEvent>,
    shutdown: CancelToken,
) {
    let mut attempt: u32 = 0;
    let mut ever_connected = false;

    while !shutdown.is_cancelled() {
        let conn_res = Box::pin(shutdown.run_until_cancelled(CapabilityConnection::connect(
            Arc::clone(&config),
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
        attempt = 0;
        if events_tx
            .send(CapabilityClientEvent::Registered { reconnected })
            .await
            .is_err()
        {
            conn.close().await;
            break;
        }

        let reason =
            drive_capability_session(&mut conn, &mut outbound_rx, &events_tx, &shutdown).await;
        if shutdown.is_cancelled() {
            conn.close().await;
            break;
        }

        let delay = config.reconnect.next_delay(attempt);
        if !notify_disconnect_and_wait(&events_tx, reason, delay, &shutdown).await {
            break;
        }
        attempt = attempt.saturating_add(1);
    }

    let _ = events_tx.send(CapabilityClientEvent::Closed).await;
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<CapabilityClientEvent>,
    error: String,
    delay: Option<std::time::Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if events_tx
        .send(CapabilityClientEvent::Disconnected { error, will_retry })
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
    outbound_rx: &mut mpsc::Receiver<CapabilityOutbound>,
    events_tx: &mpsc::Sender<CapabilityClientEvent>,
    shutdown: &CancelToken,
) -> String {
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return "client shutting down".to_owned(),
            maybe_out = outbound_rx.recv() => {
                let Some(frame) = maybe_out else {
                    shutdown.cancel();
                    return "outbound handle dropped".to_owned();
                };
                if let Err(err) = conn.ws.send(&frame).await {
                    return err.to_string();
                }
            }
            maybe_in = conn.recv() => {
                match maybe_in {
                    Some(Ok(cmd)) => {
                        if events_tx.send(CapabilityClientEvent::Inbound(cmd)).await.is_err() {
                            shutdown.cancel();
                            return "event receiver dropped".to_owned();
                        }
                    }
                    Some(Err(err)) => return err.to_string(),
                    None => return "connection ended".to_owned(),
                }
            }
        }
    }
}
