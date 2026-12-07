// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-exclusive Control Plane Signal Bus WebSocket client ([`SignalConnection`]) and self-healing
//! reconnecting client ([`ResilientSignalConnection`]) with live filter hot-swapping.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::cancel::CancelToken;
use proto::signal::SignalFilter;
use proto::wire::{SignalClientFrame, SignalServerFrame};
use tokio::sync::mpsc;

use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
use super::{ClientConfig, OMachineClient};
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_SIGNAL;

/// Direct single-session non-exclusive Signal Bus WebSocket connection (`WS /v1/signal`).
pub struct SignalConnection {
    ws: ClientWsSession<SignalClientFrame, SignalServerFrame>,
    initial_filter: SignalFilter,
}

impl SignalConnection {
    pub(super) async fn connect(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        filter: SignalFilter,
    ) -> Result<Self> {
        let active = endpoints
            .ensure_verified_active(config.expected_machine_id.as_ref(), config.connect_timeout)
            .await?;
        let mut ws = match ClientWsSession::connect(&config, &active, PATH_SIGNAL).await {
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
                    ClientWsSession::connect(&config, &best, PATH_SIGNAL).await?
                } else {
                    return Err(err);
                }
            }
        };

        ws.send(&SignalClientFrame::Subscribe { filter }).await?;

        let first = tokio::time::timeout(config.request_timeout, ws.recv())
            .await
            .map_err(|_| {
                GatewayError::Timeout("timed out awaiting signal subscription ack".to_owned())
            })?;
        match first {
            Some(Ok(SignalServerFrame::Subscribed { filter })) => Ok(Self {
                ws,
                initial_filter: filter,
            }),
            Some(Ok(SignalServerFrame::Error { code, message })) => {
                ws.close().await;
                Err(map_signal_server_error(&code, message))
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
                "server closed signal connection during subscription".to_owned(),
            )),
        }
    }

    /// Returns the negotiated [`CodecKind`] active on this signal connection.
    #[inline]
    pub const fn codec(&self) -> CodecKind {
        self.ws.codec()
    }

    #[inline]
    pub(super) const fn server_profile_version(&self) -> Option<u64> {
        self.ws.server_profile_version()
    }

    /// Returns the initial [`SignalFilter`] confirmed by the server handshake.
    #[inline]
    pub const fn initial_filter(&self) -> &SignalFilter {
        &self.initial_filter
    }

    /// Sends a raw [`SignalClientFrame`] over the active connection.
    pub async fn send_frame(&self, frame: &SignalClientFrame) -> Result<()> {
        self.ws.send(frame).await
    }

    /// Atomically replaces the active [`SignalFilter`] on this live stream without disconnecting.
    pub async fn subscribe(&self, filter: SignalFilter) -> Result<()> {
        self.send_frame(&SignalClientFrame::Subscribe { filter })
            .await
    }

    /// Receives the next [`SignalServerFrame`] (or transport error / `None` on close).
    pub async fn recv(&mut self) -> Option<Result<SignalServerFrame>> {
        self.ws.recv().await
    }

    /// Cleanly closes this signal connection.
    pub async fn close(&self) {
        self.ws.close().await;
    }
}

/// Lifecycle and pushed signal frames emitted by [`ResilientSignalConnection`].
#[derive(Debug, Clone, PartialEq)]
pub enum SignalStreamEvent {
    /// Connected and received server `Subscribed` confirmation with the active filter.
    Subscribed {
        filter: SignalFilter,
        reconnected: bool,
    },
    /// Server pushed a live `Signal`, `Lagged`, post-hot-swap `Subscribed`, or `Error` frame.
    Frame(SignalServerFrame),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client permanently closed (either via [`ResilientSignalConnection::close`] or non-retryable error).
    Closed,
}

struct TrackedFilter {
    inner: SignalFilter,
    generation: u64,
}

/// Self-healing Signal Bus client with Exponential Backoff + Full Jitter reconnection,
/// multi-endpoint failover, automatic latest-filter resubscription, and immediate stop on `Close(1008)`.
pub struct ResilientSignalConnection {
    outbound_tx: mpsc::Sender<SignalClientFrame>,
    filter: Arc<RwLock<TrackedFilter>>,
    events_rx: mpsc::Receiver<SignalStreamEvent>,
    shutdown: CancelToken,
}

impl ResilientSignalConnection {
    pub(super) fn spawn(client: OMachineClient, filter: SignalFilter) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<SignalClientFrame>(64);
        let (events_tx, events_rx) = mpsc::channel::<SignalStreamEvent>(256);
        let tracked = Arc::new(RwLock::new(TrackedFilter {
            inner: filter,
            generation: 0,
        }));
        let shutdown = CancelToken::new();

        tokio::spawn(run_signal_reconnect_loop(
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

    /// Hot-swaps the active [`SignalFilter`] and persists it across future reconnects.
    pub async fn subscribe(&self, filter: SignalFilter) -> Result<()> {
        {
            let mut guard = self
                .filter
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.inner.clone_from(&filter);
            guard.generation = guard.generation.wrapping_add(1);
        }
        self.outbound_tx
            .send(SignalClientFrame::Subscribe { filter })
            .await
            .map_err(|_| GatewayError::Closed("ResilientSignalConnection is closed".to_owned()))
    }

    /// Receives the next lifecycle or server-pushed [`SignalStreamEvent`].
    pub async fn recv(&mut self) -> Option<SignalStreamEvent> {
        self.events_rx.recv().await
    }

    /// Permanently stops the background reconnect loop and closes the active connection.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ResilientSignalConnection {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_signal_reconnect_loop(
    client: OMachineClient,
    tracked_filter: Arc<RwLock<TrackedFilter>>,
    mut outbound_rx: mpsc::Receiver<SignalClientFrame>,
    events_tx: mpsc::Sender<SignalStreamEvent>,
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
                let delay = config.reconnect.delay_for_error(attempt, &err);
                tracing::warn!(
                    plane = "signal",
                    attempt,
                    delay_ms = delay.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    error = %err,
                    "signal connection failed; scheduling reconnect"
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
            SignalStreamEvent::Subscribed {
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

        let outcome = drive_signal_session(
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

    let _ = events_tx.try_send(SignalStreamEvent::Closed);
}

async fn connect_and_reconcile(
    config: &Arc<ClientConfig>,
    endpoints: &Arc<EndpointPool>,
    tracked_filter: &Arc<RwLock<TrackedFilter>>,
    outbound_rx: &mut mpsc::Receiver<SignalClientFrame>,
    ever_connected: bool,
) -> Result<SignalConnection> {
    let (filter_snapshot, snap_gen) = {
        let guard = tracked_filter
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.inner.clone(), guard.generation)
    };
    let conn =
        SignalConnection::connect(Arc::clone(config), Arc::clone(endpoints), filter_snapshot)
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

async fn drive_signal_session(
    conn: &mut SignalConnection,
    outbound_rx: &mut mpsc::Receiver<SignalClientFrame>,
    events_tx: &mpsc::Sender<SignalStreamEvent>,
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
                            SignalStreamEvent::Frame(frame),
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
    events_tx: &mpsc::Sender<SignalStreamEvent>,
    event: SignalStreamEvent,
    shutdown: &CancelToken,
) -> std::result::Result<(), ()> {
    match shutdown.run_until_cancelled(events_tx.send(event)).await {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(()),
    }
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<SignalStreamEvent>,
    error: String,
    delay: Option<Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if send_event_cancellable(
        events_tx,
        SignalStreamEvent::Disconnected { error, will_retry },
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

fn map_signal_server_error(code: &str, message: String) -> GatewayError {
    match code {
        "unauthorized" => GatewayError::Unauthorized(message),
        "forbidden" => GatewayError::Forbidden(message),
        "invalid_argument" => GatewayError::InvalidArgument(message),
        _ => GatewayError::WebSocket(format!("{code}: {message}")),
    }
}
