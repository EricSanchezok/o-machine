// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read-only Control Plane observation WebSocket client ([`ObserveConnection`]) and self-healing
//! reconnecting client ([`ResilientObserveConnection`]) with live filter hot-swapping.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::cancel::CancelToken;
use proto::observe::ObserveFilter;
use proto::wire::{ObserveClientFrame, ObserveServerFrame};
use tokio::sync::mpsc;

use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
use super::{ClientConfig, OMachineClient};
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_OBSERVE;

/// Direct single-session read-only observation WebSocket connection (`WS /v1/observe`).
pub struct ObserveConnection {
    ws: ClientWsSession<ObserveClientFrame, ObserveServerFrame>,
    initial_filter: ObserveFilter,
}

impl ObserveConnection {
    pub(super) async fn connect(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        filter: ObserveFilter,
    ) -> Result<Self> {
        let active = endpoints
            .ensure_verified_active(config.expected_machine_id.as_ref(), config.connect_timeout)
            .await?;
        let mut ws = match ClientWsSession::connect(&config, &active, PATH_OBSERVE).await {
            Ok(ws) => ws,
            Err(err) => {
                let is_identity_err = matches!(
                    err,
                    GatewayError::IdentityMismatch { .. } | GatewayError::IdentityVerification(_)
                );
                if is_identity_err {
                    endpoints.invalidate_verified();
                }
                if endpoints.len() > 1 && (is_identity_err || err.is_retryable()) {
                    let best = endpoints
                        .probe_and_select(
                            config.expected_machine_id.as_ref(),
                            config.connect_timeout,
                        )
                        .await?;
                    ClientWsSession::connect(&config, &best, PATH_OBSERVE).await?
                } else {
                    return Err(err);
                }
            }
        };

        ws.send(&ObserveClientFrame::Subscribe { filter }).await?;

        let first = tokio::time::timeout(config.request_timeout, ws.recv())
            .await
            .map_err(|_| {
                GatewayError::Timeout("timed out awaiting observe subscription ack".to_owned())
            })?;
        match first {
            Some(Ok(ObserveServerFrame::Subscribed { filter })) => Ok(Self {
                ws,
                initial_filter: filter,
            }),
            Some(Ok(ObserveServerFrame::Error { code, message })) => {
                ws.close().await;
                Err(map_observe_server_error(&code, message))
            }
            Some(Ok(other)) => {
                ws.close().await;
                Err(GatewayError::Codec(format!(
                    "expected Subscribed handshake ack, got {other:?}"
                )))
            }
            Some(Err(err)) => {
                ws.close().await;
                Err(err)
            }
            None => Err(GatewayError::Closed(
                "server closed observe connection during subscription".to_owned(),
            )),
        }
    }

    /// Returns the negotiated [`CodecKind`] active on this observation connection.
    #[inline]
    pub const fn codec(&self) -> CodecKind {
        self.ws.codec()
    }

    #[inline]
    pub(super) const fn server_profile_version(&self) -> Option<u64> {
        self.ws.server_profile_version()
    }

    /// Returns the initial [`ObserveFilter`] confirmed by the server handshake.
    #[inline]
    pub const fn initial_filter(&self) -> &ObserveFilter {
        &self.initial_filter
    }

    /// Sends a raw [`ObserveClientFrame`] over the active connection.
    pub async fn send_frame(&self, frame: &ObserveClientFrame) -> Result<()> {
        self.ws.send(frame).await
    }

    /// Atomically replaces the active [`ObserveFilter`] on this live stream without disconnecting.
    pub async fn subscribe(&self, filter: ObserveFilter) -> Result<()> {
        self.send_frame(&ObserveClientFrame::Subscribe { filter })
            .await
    }

    /// Receives the next [`ObserveServerFrame`] (or transport error / `None` on close).
    pub async fn recv(&mut self) -> Option<Result<ObserveServerFrame>> {
        self.ws.recv().await
    }

    /// Cleanly closes this observation connection.
    pub async fn close(&self) {
        self.ws.close().await;
    }
}

/// Lifecycle and pushed event frames emitted by [`ResilientObserveConnection`].
#[derive(Debug, Clone, PartialEq)]
pub enum ObserveStreamEvent {
    /// Connected and received server `Subscribed` confirmation with the active filter.
    Subscribed {
        filter: ObserveFilter,
        reconnected: bool,
    },
    /// Server pushed a live `Event`, `Lagged`, post-hot-swap `Subscribed`, or `Error` frame.
    Frame(ObserveServerFrame),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client permanently closed (either via [`ResilientObserveConnection::close`] or non-retryable error).
    Closed,
}

struct TrackedFilter {
    inner: ObserveFilter,
    generation: u64,
}

/// Self-healing read-only observation client with Exponential Backoff + Full Jitter reconnection,
/// multi-endpoint failover, automatic latest-filter resubscription, and immediate stop on `Close(1008)`.
pub struct ResilientObserveConnection {
    outbound_tx: mpsc::Sender<ObserveClientFrame>,
    filter: Arc<RwLock<TrackedFilter>>,
    events_rx: mpsc::Receiver<ObserveStreamEvent>,
    shutdown: CancelToken,
}

impl ResilientObserveConnection {
    pub(super) fn spawn(client: OMachineClient, filter: ObserveFilter) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<ObserveClientFrame>(64);
        let (events_tx, events_rx) = mpsc::channel::<ObserveStreamEvent>(256);
        let tracked = Arc::new(RwLock::new(TrackedFilter {
            inner: filter,
            generation: 0,
        }));
        let shutdown = CancelToken::new();

        tokio::spawn(run_observe_reconnect_loop(
            client,
            Arc::clone(&tracked),
            outbound_rx,
            events_tx,
            shutdown.clone(),
        ));

        Self {
            outbound_tx,
            filter: tracked,
            events_rx,
            shutdown,
        }
    }

    /// Hot-swaps the active [`ObserveFilter`] and persists it across future reconnects.
    pub async fn subscribe(&self, filter: ObserveFilter) -> Result<()> {
        {
            let mut guard = self
                .filter
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.inner.clone_from(&filter);
            guard.generation = guard.generation.wrapping_add(1);
        }
        self.outbound_tx
            .send(ObserveClientFrame::Subscribe { filter })
            .await
            .map_err(|_| GatewayError::Closed("ResilientObserveConnection is closed".to_owned()))
    }

    /// Receives the next lifecycle or server-pushed [`ObserveStreamEvent`].
    pub async fn recv(&mut self) -> Option<ObserveStreamEvent> {
        self.events_rx.recv().await
    }

    /// Permanently stops the background reconnect loop and closes the active connection.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ResilientObserveConnection {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_observe_reconnect_loop(
    client: OMachineClient,
    tracked_filter: Arc<RwLock<TrackedFilter>>,
    mut outbound_rx: mpsc::Receiver<ObserveClientFrame>,
    events_tx: mpsc::Sender<ObserveStreamEvent>,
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
        let Some(conn_res) = Box::pin(shutdown.run_until_cancelled(connect_and_reconcile(
            &config,
            &endpoints,
            &tracked_filter,
            &mut outbound_rx,
            ever_connected,
        )))
        .await
        else {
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
                    plane = "observe",
                    attempt,
                    delay_ms = delay.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    error = %err,
                    "observe connection failed; scheduling reconnect"
                );
                if !notify_disconnect_and_wait(&events_tx, err.to_string(), delay, &shutdown).await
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
        if send_event_cancellable(
            &events_tx,
            ObserveStreamEvent::Subscribed {
                filter: conn.initial_filter().clone(),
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

        let outcome = drive_observe_session(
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

    let _ = events_tx.try_send(ObserveStreamEvent::Closed);
}

async fn connect_and_reconcile(
    config: &Arc<ClientConfig>,
    endpoints: &Arc<EndpointPool>,
    tracked_filter: &Arc<RwLock<TrackedFilter>>,
    outbound_rx: &mut mpsc::Receiver<ObserveClientFrame>,
    ever_connected: bool,
) -> Result<ObserveConnection> {
    let (filter_snapshot, snap_gen) = {
        let guard = tracked_filter
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.inner.clone(), guard.generation)
    };
    let conn =
        ObserveConnection::connect(Arc::clone(config), Arc::clone(endpoints), filter_snapshot)
            .await?;

    if ever_connected {
        while outbound_rx.try_recv().is_ok() {}
    }
    let latest_filter = {
        let guard = tracked_filter
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.generation != snap_gen).then(|| guard.inner.clone())
    };
    if let Some(latest) = latest_filter {
        conn.subscribe(latest).await?;
    }
    Ok(conn)
}

const HEALTHY_SESSION_MIN_DURATION: Duration = Duration::from_secs(5);

struct SessionOutcome {
    reason: String,
    retryable: bool,
    healthy: bool,
}

async fn drive_observe_session(
    conn: &mut ObserveConnection,
    outbound_rx: &mut mpsc::Receiver<ObserveClientFrame>,
    events_tx: &mpsc::Sender<ObserveStreamEvent>,
    shutdown: &CancelToken,
    connected_at: tokio::time::Instant,
) -> SessionOutcome {
    let mut received_any_frame = false;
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
                if let Err(err) = conn.send_frame(&frame).await {
                    return SessionOutcome {
                        reason: err.to_string(),
                        retryable: err.is_retryable(),
                        healthy: received_any_frame
                            || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
                    };
                }
            }
            maybe_in = conn.recv() => {
                match maybe_in {
                    Some(Ok(frame)) => {
                        received_any_frame = true;
                        if send_event_cancellable(
                            events_tx,
                            ObserveStreamEvent::Frame(frame),
                            shutdown,
                        )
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
                            healthy: received_any_frame
                                || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
                        };
                    }
                    None => {
                        return SessionOutcome {
                            reason: "connection ended".to_owned(),
                            retryable: true,
                            healthy: received_any_frame
                                || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
                        };
                    }
                }
            }
        }
    }
}

async fn send_event_cancellable(
    events_tx: &mpsc::Sender<ObserveStreamEvent>,
    event: ObserveStreamEvent,
    shutdown: &CancelToken,
) -> std::result::Result<(), ()> {
    match shutdown.run_until_cancelled(events_tx.send(event)).await {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(()),
    }
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<ObserveStreamEvent>,
    error: String,
    delay: Option<Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if send_event_cancellable(
        events_tx,
        ObserveStreamEvent::Disconnected { error, will_retry },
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

fn map_observe_server_error(code: &str, message: String) -> GatewayError {
    match code {
        "unauthorized" => GatewayError::Unauthorized(message),
        "forbidden" => GatewayError::Forbidden(message),
        "invalid_argument" => GatewayError::InvalidArgument(message),
        _ => GatewayError::WebSocket(format!("{code}: {message}")),
    }
}
