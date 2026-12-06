// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Data Plane direct connection ([`DataConnection`]) and self-healing reconnecting client
//! ([`ResilientDataConnection`]) with automatic `Sync { since_id }` catch-up.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use proto::Map;
use proto::cancel::CancelToken;
use proto::event::{Part, Priority};
use proto::wire::{DataClientFrame, DataServerFrame};
use tokio::sync::mpsc;

use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
use super::{ClientConfig, OMachineClient};
use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_DATA;

/// Direct single-session Data Plane WebSocket connection.
pub struct DataConnection {
    ws: ClientWsSession<DataClientFrame, DataServerFrame>,
}

impl DataConnection {
    pub(super) async fn connect(
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        source_kind: &str,
    ) -> Result<Self> {
        let trimmed = source_kind.trim();
        let path = if trimmed.is_empty() {
            PATH_DATA.to_owned()
        } else {
            format!("{PATH_DATA}?kind={trimmed}")
        };
        let active = endpoints
            .ensure_verified_active(config.expected_machine_id.as_ref(), config.connect_timeout)
            .await?;
        match ClientWsSession::connect(&config, &active, &path).await {
            Ok(ws) => Ok(Self { ws }),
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
                    let ws = ClientWsSession::connect(&config, &best, &path).await?;
                    Ok(Self { ws })
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Returns the negotiated [`CodecKind`] active on this WebSocket connection.
    #[inline]
    pub const fn codec(&self) -> CodecKind {
        self.ws.codec()
    }

    #[inline]
    pub(super) const fn server_profile_version(&self) -> Option<u64> {
        self.ws.server_profile_version()
    }

    /// Sends a raw [`DataClientFrame`].
    pub async fn send_frame(&self, frame: &DataClientFrame) -> Result<()> {
        self.ws.send(frame).await
    }

    /// Sends an idempotent user input frame (`DataClientFrame::Send`).
    pub async fn send(
        &self,
        idempotency_key: impl Into<String>,
        parts: Vec<Part>,
        priority: Priority,
    ) -> Result<()> {
        self.send_frame(&DataClientFrame::Send {
            idempotency_key: idempotency_key.into(),
            parts,
            priority,
            meta: Map::new(),
        })
        .await
    }

    /// Requests paginated catch-up of `Timeline::Channel` events strictly after `since_id`.
    pub async fn sync(&self, since_id: u64, limit: u32) -> Result<()> {
        self.send_frame(&DataClientFrame::Sync { since_id, limit })
            .await
    }

    /// Requests immediate `AbortTurn` cancellation for this connection's `SourceId`.
    pub async fn cancel(&self) -> Result<()> {
        self.send_frame(&DataClientFrame::Cancel).await
    }

    /// Receives the next [`DataServerFrame`] (or transport error / `None` on close).
    pub async fn recv(&mut self) -> Option<Result<DataServerFrame>> {
        self.ws.recv().await
    }

    /// Cleanly closes this Data Plane connection.
    pub async fn close(&self) {
        self.ws.close().await;
    }
}

/// Lifecycle and frame events emitted by [`ResilientDataConnection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataEvent {
    /// WebSocket connected (`reconnected == true` after a network drop and recovery).
    Connected { reconnected: bool },
    /// Authoritative frame received from the gateway server.
    Frame(DataServerFrame),
    /// Connection dropped (with diagnostic reason and whether automatic reconnect will proceed).
    Disconnected { error: String, will_retry: bool },
    /// Client shut down permanently (either via [`ResilientDataConnection::close`] or non-retryable error).
    Closed,
}

/// Self-healing Data Plane client with Exponential Backoff + Full Jitter reconnection and
/// automatic post-reconnect `DataClientFrame::Sync` catch-up.
pub struct ResilientDataConnection {
    outbound_tx: mpsc::Sender<DataClientFrame>,
    events_rx: mpsc::Receiver<DataEvent>,
    last_seen_id: Arc<AtomicU64>,
    shutdown: CancelToken,
}

impl ResilientDataConnection {
    pub(super) fn spawn(
        client: OMachineClient,
        source_kind: String,
        initial_since_id: u64,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<DataClientFrame>(128);
        let (events_tx, events_rx) = mpsc::channel::<DataEvent>(256);
        let last_seen_id = Arc::new(AtomicU64::new(initial_since_id));
        let shutdown = CancelToken::new();

        tokio::spawn(run_data_reconnect_loop(
            client,
            source_kind,
            outbound_rx,
            events_tx,
            Arc::clone(&last_seen_id),
            shutdown.clone(),
        ));

        Self {
            outbound_tx,
            events_rx,
            last_seen_id,
            shutdown,
        }
    }

    /// Returns the highest persisted channel `Event::id` observed so far by this client.
    #[inline]
    pub fn last_seen_event_id(&self) -> u64 {
        self.last_seen_id.load(Ordering::Acquire)
    }

    /// Queues a [`DataClientFrame`] for delivery over the active session.
    pub async fn send_frame(&self, frame: DataClientFrame) -> Result<()> {
        self.outbound_tx
            .send(frame)
            .await
            .map_err(|_| GatewayError::Closed("ResilientDataConnection is closed".to_owned()))
    }

    /// Queues an idempotent `DataClientFrame::Send`.
    pub async fn send(
        &self,
        idempotency_key: impl Into<String>,
        parts: Vec<Part>,
        priority: Priority,
    ) -> Result<()> {
        self.send_frame(DataClientFrame::Send {
            idempotency_key: idempotency_key.into(),
            parts,
            priority,
            meta: Map::new(),
        })
        .await
    }

    /// Queues an explicit `DataClientFrame::Sync`.
    pub async fn sync(&self, since_id: u64, limit: u32) -> Result<()> {
        self.send_frame(DataClientFrame::Sync { since_id, limit })
            .await
    }

    /// Queues an immediate `DataClientFrame::Cancel`.
    pub async fn cancel(&self) -> Result<()> {
        self.send_frame(DataClientFrame::Cancel).await
    }

    /// Receives the next lifecycle or server frame event.
    pub async fn recv(&mut self) -> Option<DataEvent> {
        self.events_rx.recv().await
    }

    /// Permanently stops the background reconnect loop and closes the active session.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ResilientDataConnection {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_data_reconnect_loop(
    client: OMachineClient,
    source_kind: String,
    mut outbound_rx: mpsc::Receiver<DataClientFrame>,
    events_tx: mpsc::Sender<DataEvent>,
    cursor: Arc<AtomicU64>,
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
        let conn_res = Box::pin(shutdown.run_until_cancelled(DataConnection::connect(
            Arc::clone(&config),
            Arc::clone(&endpoints),
            &source_kind,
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
                    plane = "data",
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

        client
            .sync_identity_if_stale(conn.server_profile_version())
            .await;

        let reconnected = ever_connected;
        ever_connected = true;
        let connected_at = tokio::time::Instant::now();
        if send_event_cancellable(&events_tx, DataEvent::Connected { reconnected }, &shutdown)
            .await
            .is_err()
        {
            conn.close().await;
            break;
        }

        let sync_err = if reconnected || cursor.load(Ordering::Acquire) > 0 {
            let since = cursor.load(Ordering::Acquire);
            conn.sync(since, config.sync_batch_limit).await.err()
        } else {
            None
        };

        let outcome = if let Some(err) = sync_err {
            SessionOutcome {
                reason: err.to_string(),
                retryable: err.is_retryable(),
                healthy: false,
            }
        } else {
            drive_data_session(
                &mut conn,
                &mut outbound_rx,
                &events_tx,
                &cursor,
                config.sync_batch_limit,
                &shutdown,
                connected_at,
            )
            .await
        };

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

    let _ = events_tx.try_send(DataEvent::Closed);
}

const HEALTHY_SESSION_MIN_DURATION: std::time::Duration = std::time::Duration::from_secs(5);

struct SessionOutcome {
    reason: String,
    retryable: bool,
    healthy: bool,
}

async fn send_event_cancellable(
    events_tx: &mpsc::Sender<DataEvent>,
    event: DataEvent,
    shutdown: &CancelToken,
) -> std::result::Result<(), ()> {
    match shutdown.run_until_cancelled(events_tx.send(event)).await {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(()),
    }
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<DataEvent>,
    error: String,
    delay: Option<std::time::Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if send_event_cancellable(
        events_tx,
        DataEvent::Disconnected { error, will_retry },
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

async fn drive_data_session(
    conn: &mut DataConnection,
    outbound_rx: &mut mpsc::Receiver<DataClientFrame>,
    events_tx: &mpsc::Sender<DataEvent>,
    cursor: &Arc<AtomicU64>,
    sync_limit: u32,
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
                        let follow_up_sync = update_cursor_and_check_more(&frame, cursor);
                        if send_event_cancellable(events_tx, DataEvent::Frame(frame), shutdown)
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
                        if follow_up_sync {
                            let next_since = cursor.load(Ordering::Acquire);
                            if let Err(err) = conn.sync(next_since, sync_limit).await {
                                return SessionOutcome {
                                    reason: err.to_string(),
                                    retryable: err.is_retryable(),
                                    healthy: true,
                                };
                            }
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

fn update_cursor_and_check_more(frame: &DataServerFrame, cursor: &AtomicU64) -> bool {
    match frame {
        DataServerFrame::Ack { event_id, .. } => {
            advance_max(cursor, *event_id);
            false
        }
        DataServerFrame::Event { event } => {
            advance_max(cursor, event.id);
            false
        }
        DataServerFrame::Sync { events, has_more } => {
            if let Some(last) = events.last() {
                advance_max(cursor, last.id);
            }
            *has_more
        }
        DataServerFrame::Stream { .. } => false,
    }
}

#[inline]
fn advance_max(atom: &AtomicU64, value: u64) {
    let _ = atom.fetch_max(value, Ordering::AcqRel);
}
