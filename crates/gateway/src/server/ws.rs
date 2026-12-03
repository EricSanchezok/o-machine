// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared full-duplex WebSocket session runner providing split reader/writer tasks,
//! Ping/Pong dead-peer eviction, per-frame write timeouts, and graceful `Close(1001)`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kernel::CancelToken;
use tokio::sync::mpsc;

use crate::codec::WirePayload;

/// Control command sent from application handlers to the WebSocket writer task.
pub(super) enum OutboundWs {
    /// Encoded application payload frame.
    Payload(WirePayload),
    /// Explicit close frame followed by immediate writer termination.
    Close(u16, String),
}

pub(super) struct WsLoopConfig {
    pub(super) ping_interval: Duration,
    pub(super) pong_timeout: Duration,
    pub(super) write_timeout: Duration,
}

/// Converts an inbound `axum` WebSocket text/binary message into a [`WirePayload`].
pub(super) fn ws_message_to_payload(msg: Message) -> Option<WirePayload> {
    match msg {
        Message::Text(text) => Some(WirePayload::Text(text.to_string())),
        Message::Binary(bytes) => Some(WirePayload::Binary(bytes)),
        Message::Ping(_) | Message::Pong(_) | Message::Close(_) => None,
    }
}

/// Converts a [`WirePayload`] into an outbound `axum` WebSocket message.
pub(super) fn payload_to_ws_message(payload: WirePayload) -> Message {
    match payload {
        WirePayload::Text(text) => Message::Text(text.into()),
        WirePayload::Binary(bytes) => Message::Binary(bytes),
    }
}

/// Runs a split full-duplex WebSocket loop with periodic Ping/Pong dead-peer eviction,
/// per-frame `write_timeout`, and coordinated `shutdown` graceful closing.
///
/// Calls `on_inbound` for each decoded text/binary [`WirePayload`]. Returning `false` from
/// `on_inbound` terminates the session cleanly.
pub(super) async fn run_full_duplex_ws<F, Fut>(
    socket: WebSocket,
    mut outbound_rx: mpsc::Receiver<OutboundWs>,
    cfg: WsLoopConfig,
    shutdown: CancelToken,
    mut on_inbound: F,
) where
    F: FnMut(WirePayload) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let (mut ws_tx, mut ws_rx) = socket.split();
    let origin = Instant::now();
    let last_activity_ms = Arc::new(AtomicU64::new(0));
    let conn_cancel = shutdown.child();

    let writer_cancel = conn_cancel.clone();
    let writer_activity = Arc::clone(&last_activity_ms);
    let writer_shutdown = shutdown.clone();
    let writer_task = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(cfg.ping_interval);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let _ = ping_tick.tick().await;
        let pong_limit_ms = u64::try_from(cfg.pong_timeout.as_millis()).unwrap_or(u64::MAX);

        loop {
            tokio::select! {
                biased;
                () = writer_shutdown.cancelled() => {
                    send_close_frame(&mut ws_tx, 1001, "server shutting down", cfg.write_timeout).await;
                    let _ = tokio::time::timeout(cfg.write_timeout, ws_tx.close()).await;
                    break;
                }
                () = writer_cancel.cancelled() => {
                    drain_pending_outbound(&mut ws_tx, &mut outbound_rx, cfg.write_timeout).await;
                    let _ = tokio::time::timeout(cfg.write_timeout, ws_tx.close()).await;
                    break;
                }
                maybe_out = outbound_rx.recv() => {
                    match maybe_out {
                        Some(OutboundWs::Payload(payload)) => {
                            let msg = payload_to_ws_message(payload);
                            if send_with_timeout(&mut ws_tx, msg, cfg.write_timeout).await.is_err() {
                                tracing::warn!("websocket outbound write timed out or failed; closing session");
                                writer_cancel.cancel();
                                break;
                            }
                        }
                        Some(OutboundWs::Close(code, reason)) => {
                            send_close_frame(&mut ws_tx, code, reason, cfg.write_timeout).await;
                            let _ = tokio::time::timeout(cfg.write_timeout, ws_tx.close()).await;
                            writer_cancel.cancel();
                            break;
                        }
                        None => {
                            let _ = tokio::time::timeout(cfg.write_timeout, ws_tx.close()).await;
                            break;
                        }
                    }
                }
                _ = ping_tick.tick() => {
                    let now_ms = elapsed_ms(origin);
                    let last = writer_activity.load(Ordering::Acquire);
                    if now_ms.saturating_sub(last) > pong_limit_ms {
                        tracing::warn!(
                            idle_ms = now_ms.saturating_sub(last),
                            "websocket peer missed heartbeat pong deadline; evicting"
                        );
                        send_close_frame(&mut ws_tx, 1001, "heartbeat pong timeout", cfg.write_timeout).await;
                        writer_cancel.cancel();
                        break;
                    }
                    let ping_bytes = Bytes::copy_from_slice(&now_ms.to_be_bytes());
                    if send_with_timeout(&mut ws_tx, Message::Ping(ping_bytes), cfg.write_timeout)
                        .await
                        .is_err()
                    {
                        writer_cancel.cancel();
                        break;
                    }
                }
            }
        }
    });

    while let Some(next_res) = conn_cancel.run_until_cancelled(ws_rx.next()).await {
        let Some(Ok(msg)) = next_res else {
            break;
        };
        last_activity_ms.store(elapsed_ms(origin), Ordering::Release);
        if matches!(msg, Message::Close(_)) {
            break;
        }
        if let Some(payload) = ws_message_to_payload(msg)
            && !on_inbound(payload).await
        {
            break;
        }
    }

    conn_cancel.cancel();
    let _ = writer_task.await;
}

async fn drain_pending_outbound<S>(
    ws_tx: &mut S,
    outbound_rx: &mut mpsc::Receiver<OutboundWs>,
    write_timeout: Duration,
) where
    S: SinkExt<Message> + Unpin,
{
    while let Ok(cmd) = outbound_rx.try_recv() {
        match cmd {
            OutboundWs::Payload(payload) => {
                let msg = payload_to_ws_message(payload);
                if send_with_timeout(ws_tx, msg, write_timeout).await.is_err() {
                    break;
                }
            }
            OutboundWs::Close(code, reason) => {
                let close = Message::Close(Some(CloseFrame {
                    code,
                    reason: reason.into(),
                }));
                let _ = tokio::time::timeout(write_timeout, ws_tx.send(close)).await;
                break;
            }
        }
    }
}

async fn send_close_frame<S>(
    sink: &mut S,
    code: u16,
    reason: impl Into<axum::extract::ws::Utf8Bytes>,
    timeout: Duration,
) where
    S: SinkExt<Message> + Unpin,
{
    let close = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    let _ = tokio::time::timeout(timeout, sink.send(close)).await;
}

async fn send_with_timeout<S>(
    sink: &mut S,
    msg: Message,
    timeout: Duration,
) -> std::result::Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    match tokio::time::timeout(timeout, sink.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

#[inline]
fn elapsed_ms(origin: Instant) -> u64 {
    u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
}
