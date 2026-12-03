// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Data Plane direct connection ([`DataConnection`]) and self-healing reconnecting client
//! ([`ResilientDataConnection`]) with automatic `Sync { since_id }` catch-up.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kernel::CancelToken;
use proto::event::{Part, Priority, Source};
use proto::wire::{DataClientFrame, DataServerFrame};
use tokio::sync::mpsc;

use super::ClientConfig;
use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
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
        let active = endpoints.active_endpoint();
        match ClientWsSession::connect(&config, &active, &path).await {
            Ok(ws) => Ok(Self { ws }),
            Err(err) if err.is_retryable() && endpoints.len() > 1 => {
                let best = endpoints
                    .probe_and_select(config.expected_machine_id.as_ref(), config.connect_timeout)
                    .await?;
                let ws = ClientWsSession::connect(&config, &best, &path).await?;
                Ok(Self { ws })
            }
            Err(err) => Err(err),
        }
    }

    /// Returns the negotiated [`CodecKind`] active on this WebSocket connection.
    #[inline]
    pub const fn codec(&self) -> CodecKind {
        self.ws.codec()
    }

    /// Sends a raw [`DataClientFrame`].
    pub async fn send_frame(&self, frame: &DataClientFrame) -> Result<()> {
        self.ws.send(frame).await
    }

    /// Sends an idempotent user input frame (`DataClientFrame::Send`).
    pub async fn send(
        &self,
        idempotency_key: impl Into<String>,
        source: Source,
        parts: Vec<Part>,
        priority: Priority,
    ) -> Result<()> {
        self.send_frame(&DataClientFrame::Send {
            idempotency_key: idempotency_key.into(),
            parts,
            source,
            priority,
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
        config: Arc<ClientConfig>,
        endpoints: Arc<EndpointPool>,
        source_kind: String,
        initial_since_id: u64,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel::<DataClientFrame>(128);
        let (events_tx, events_rx) = mpsc::channel::<DataEvent>(256);
        let last_seen_id = Arc::new(AtomicU64::new(initial_since_id));
        let shutdown = CancelToken::new();

        tokio::spawn(run_data_reconnect_loop(
            config,
            endpoints,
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
        source: Source,
        parts: Vec<Part>,
        priority: Priority,
    ) -> Result<()> {
        self.send_frame(DataClientFrame::Send {
            idempotency_key: idempotency_key.into(),
            parts,
            source,
            priority,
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
    config: Arc<ClientConfig>,
    endpoints: Arc<EndpointPool>,
    source_kind: String,
    mut outbound_rx: mpsc::Receiver<DataClientFrame>,
    events_tx: mpsc::Sender<DataEvent>,
    cursor: Arc<AtomicU64>,
    shutdown: CancelToken,
) {
    let mut attempt: u32 = 0;
    let mut ever_connected = false;

    while !shutdown.is_cancelled() {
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

        let reconnected = ever_connected;
        ever_connected = true;
        attempt = 0;
        if events_tx
            .send(DataEvent::Connected { reconnected })
            .await
            .is_err()
        {
            conn.close().await;
            break;
        }

        if reconnected || cursor.load(Ordering::Acquire) > 0 {
            let since = cursor.load(Ordering::Acquire);
            let _ = conn.sync(since, config.sync_batch_limit).await;
        }

        let disconnect_reason = drive_data_session(
            &mut conn,
            &mut outbound_rx,
            &events_tx,
            &cursor,
            config.sync_batch_limit,
            &shutdown,
        )
        .await;

        if shutdown.is_cancelled() {
            conn.close().await;
            break;
        }

        let delay = config.reconnect.next_delay(attempt);
        if !notify_disconnect_and_wait(&events_tx, disconnect_reason, delay, &shutdown).await {
            break;
        }
        attempt = attempt.saturating_add(1);
    }

    let _ = events_tx.send(DataEvent::Closed).await;
}

async fn notify_disconnect_and_wait(
    events_tx: &mpsc::Sender<DataEvent>,
    error: String,
    delay: Option<std::time::Duration>,
    shutdown: &CancelToken,
) -> bool {
    let will_retry = delay.is_some();
    if events_tx
        .send(DataEvent::Disconnected { error, will_retry })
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
                if let Err(err) = conn.send_frame(&frame).await {
                    return err.to_string();
                }
            }
            maybe_in = conn.recv() => {
                match maybe_in {
                    Some(Ok(frame)) => {
                        let follow_up_sync = update_cursor_and_check_more(&frame, cursor);
                        if events_tx.send(DataEvent::Frame(frame)).await.is_err() {
                            shutdown.cancel();
                            return "event receiver dropped".to_owned();
                        }
                        if follow_up_sync {
                            let next_since = cursor.load(Ordering::Acquire);
                            if let Err(err) = conn.sync(next_since, sync_limit).await {
                                return err.to_string();
                            }
                        }
                    }
                    Some(Err(err)) => return err.to_string(),
                    None => return "connection ended".to_owned(),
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
