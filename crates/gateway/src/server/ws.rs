// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared full-duplex WebSocket session runner providing split reader/writer tasks,
//! Ping/Pong dead-peer eviction, per-frame write timeouts, and graceful `Close(1001)`.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kernel::CancelToken;
use tokio::sync::mpsc;

use crate::codec::{CodecKind, WirePayload};
use crate::error::GatewayError;

#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BorrowedSignalFrame<'a> {
    Signal { signal: &'a proto::signal::Signal },
}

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

/// Structured cause of a full-duplex WebSocket session termination for server logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WsDisconnectReason {
    /// Peer sent an RFC 6455 Close frame.
    PeerClose { code: Option<u16>, reason: String },
    /// Peer closed the underlying transport without a Close frame.
    PeerEof,
    /// Transport read returned an I/O or protocol error.
    ReadError(String),
    /// Server-side inbound handler requested graceful session closure.
    InboundClosed,
    /// Server-side outbound channel requested closure (e.g. `OutboundWs::Close` or channel drop).
    OutboundClosed,
    /// Peer failed to reply within `pong_timeout`.
    PongTimeout,
    /// Sending a WebSocket frame failed or exceeded `write_timeout`.
    WriteFailed,
    /// Server shutdown cancelled the session.
    ServerShutdown,
}

impl fmt::Display for WsDisconnectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PeerClose {
                code: Some(code),
                reason,
            } if !reason.is_empty() => write!(f, "peer close ({code}: {reason})"),
            Self::PeerClose {
                code: Some(code), ..
            } => write!(f, "peer close ({code})"),
            Self::PeerClose { code: None, .. } => f.write_str("peer close"),
            Self::PeerEof => f.write_str("peer eof"),
            Self::ReadError(err) => write!(f, "read error: {err}"),
            Self::InboundClosed => f.write_str("server closed inbound"),
            Self::OutboundClosed => f.write_str("server closed outbound"),
            Self::PongTimeout => f.write_str("heartbeat pong timeout"),
            Self::WriteFailed => f.write_str("outbound write timeout or error"),
            Self::ServerShutdown => f.write_str("server shutting down"),
        }
    }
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

/// Cleanly closes a raw `axum` WebSocket with `code` and `reason` prior to entering the
/// full-duplex loop, bounded by `write_timeout` and `shutdown`.
pub(super) async fn close_ws_with_reason(
    shutdown: &CancelToken,
    write_timeout: Duration,
    socket: &mut WebSocket,
    code: u16,
    reason: &str,
) {
    let close_fut = async {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code,
                reason: reason.to_owned().into(),
            })))
            .await;
        let _ = socket.close().await;
    };
    let _ = shutdown
        .run_until_cancelled(tokio::time::timeout(write_timeout, close_fut))
        .await;
}

/// Encodes and writes a mandatory handshake frame directly to `socket` before full-duplex
/// forwarding tasks start, guaranteeing wire order ahead of any concurrent signal or upcall lane.
pub(super) async fn send_initial_frame<T: serde::Serialize>(
    shutdown: &CancelToken,
    write_timeout: Duration,
    socket: &mut WebSocket,
    frame: &T,
    codec: CodecKind,
    max_frame: usize,
) -> bool {
    let payload = match codec.encode_frame(frame, max_frame) {
        Ok(payload) => payload,
        Err(err) => {
            let code = match err {
                GatewayError::FrameTooLarge { .. } => 1009,
                _ => 1007,
            };
            close_ws_with_reason(shutdown, write_timeout, socket, code, &err.to_string()).await;
            return false;
        }
    };
    matches!(
        shutdown
            .run_until_cancelled(tokio::time::timeout(
                write_timeout,
                socket.send(payload_to_ws_message(payload)),
            ))
            .await,
        Some(Ok(Ok(())))
    )
}

/// Encodes `frame` and enqueues it onto `out_tx`, sending `Close(1009)` if encoding fails.
pub(super) async fn encode_and_send_frame<T: serde::Serialize>(
    frame: &T,
    out_tx: &mpsc::Sender<OutboundWs>,
    codec: CodecKind,
    max_frame: usize,
) -> bool {
    match codec.encode_frame(frame, max_frame) {
        Ok(payload) => out_tx.send(OutboundWs::Payload(payload)).await.is_ok(),
        Err(err) => {
            let code = match err {
                GatewayError::FrameTooLarge { .. } => 1009,
                _ => 1007,
            };
            let _ = out_tx.send(OutboundWs::Close(code, err.to_string())).await;
            false
        }
    }
}

/// Encodes a borrowed [`proto::signal::Signal`] frame (`{"type":"signal","signal":...}`) with
/// zero deep cloning. When the encoded signal exceeds `max_frame`, degrades gracefully into a
/// lag marker (`make_lagged`) instead of killing the WebSocket connection with `Close(1009)`.
pub(super) async fn encode_and_send_signal_frame<L, F>(
    signal: &proto::signal::Signal,
    make_lagged: F,
    out_tx: &mpsc::Sender<OutboundWs>,
    codec: CodecKind,
    max_frame: usize,
) -> bool
where
    L: serde::Serialize,
    F: FnOnce() -> L,
{
    let wire = BorrowedSignalFrame::Signal { signal };
    match codec.encode_frame(&wire, max_frame) {
        Ok(payload) => out_tx.send(OutboundWs::Payload(payload)).await.is_ok(),
        Err(GatewayError::FrameTooLarge { max_bytes }) => {
            tracing::warn!(
                channel = ?signal.channel(),
                max_bytes,
                "dropping oversized signal frame and emitting lag marker"
            );
            let lagged = make_lagged();
            match codec.encode_frame(&lagged, max_frame) {
                Ok(payload) => out_tx.send(OutboundWs::Payload(payload)).await.is_ok(),
                Err(_) => true,
            }
        }
        Err(err) => {
            let _ = out_tx.send(OutboundWs::Close(1007, err.to_string())).await;
            false
        }
    }
}

/// Runs a split full-duplex WebSocket loop with periodic Ping/Pong dead-peer eviction,
/// per-frame `write_timeout`, optional strict-priority `low_outbound_rx` lane (polled only when
/// `outbound_rx` has no ready items), and coordinated `shutdown` graceful closing.
///
/// Calls `on_inbound` for each decoded text/binary [`WirePayload`]. Returning `false` from
/// `on_inbound` terminates the session cleanly.
pub(super) async fn run_full_duplex_ws<F, Fut>(
    socket: WebSocket,
    outbound_rx: mpsc::Receiver<OutboundWs>,
    low_outbound_rx: Option<mpsc::Receiver<OutboundWs>>,
    cfg: WsLoopConfig,
    shutdown: CancelToken,
    mut on_inbound: F,
) -> WsDisconnectReason
where
    F: FnMut(WirePayload) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let (ws_tx, mut ws_rx) = socket.split();
    let origin = Instant::now();
    let last_activity_ms = Arc::new(AtomicU64::new(0));
    let peer_gone = Arc::new(AtomicBool::new(false));
    let conn_cancel = shutdown.child();

    let writer_task = tokio::spawn(run_ws_writer(
        ws_tx,
        outbound_rx,
        low_outbound_rx,
        WsWriterCtx {
            cfg,
            origin,
            last_activity_ms: Arc::clone(&last_activity_ms),
            peer_gone: Arc::clone(&peer_gone),
            cancel: conn_cancel.clone(),
            shutdown: shutdown.clone(),
        },
    ));

    let mut reader_reason: Option<WsDisconnectReason> = None;
    while let Some(next_res) = conn_cancel.run_until_cancelled(ws_rx.next()).await {
        match next_res {
            Some(Ok(msg)) => {
                last_activity_ms.store(elapsed_ms(origin), Ordering::Release);
                if let Message::Close(frame) = msg {
                    peer_gone.store(true, Ordering::Release);
                    let (code, reason) = match frame {
                        Some(cf) => (Some(cf.code), cf.reason.to_string()),
                        None => (None, String::new()),
                    };
                    reader_reason = Some(WsDisconnectReason::PeerClose { code, reason });
                    break;
                }
                if let Some(payload) = ws_message_to_payload(msg)
                    && !on_inbound(payload).await
                {
                    reader_reason = Some(WsDisconnectReason::InboundClosed);
                    break;
                }
            }
            Some(Err(err)) => {
                peer_gone.store(true, Ordering::Release);
                reader_reason = Some(WsDisconnectReason::ReadError(err.to_string()));
                break;
            }
            None => {
                peer_gone.store(true, Ordering::Release);
                reader_reason = Some(WsDisconnectReason::PeerEof);
                break;
            }
        }
    }

    conn_cancel.cancel();
    let writer_reason = writer_task.await.ok().flatten();
    if let Some(reason) = reader_reason {
        reason
    } else if let Some(reason) = writer_reason {
        reason
    } else if shutdown.is_cancelled() {
        WsDisconnectReason::ServerShutdown
    } else {
        WsDisconnectReason::OutboundClosed
    }
}

struct WsWriterCtx {
    cfg: WsLoopConfig,
    origin: Instant,
    last_activity_ms: Arc<AtomicU64>,
    peer_gone: Arc<AtomicBool>,
    cancel: CancelToken,
    shutdown: CancelToken,
}

async fn run_ws_writer<S>(
    mut ws_tx: S,
    mut outbound_rx: mpsc::Receiver<OutboundWs>,
    mut low_outbound_rx: Option<mpsc::Receiver<OutboundWs>>,
    ctx: WsWriterCtx,
) -> Option<WsDisconnectReason>
where
    S: SinkExt<Message> + Unpin,
{
    let mut ping_tick = tokio::time::interval(ctx.cfg.ping_interval);
    ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let _ = ping_tick.tick().await;
    let pong_limit_ms = u64::try_from(ctx.cfg.pong_timeout.as_millis()).unwrap_or(u64::MAX);

    loop {
        tokio::select! {
            biased;
            () = ctx.shutdown.cancelled() => {
                if !ctx.peer_gone.load(Ordering::Acquire) {
                    send_close_frame(&mut ws_tx, 1001, "server shutting down", ctx.cfg.write_timeout).await;
                    let _ = tokio::time::timeout(ctx.cfg.write_timeout, ws_tx.close()).await;
                }
                return Some(WsDisconnectReason::ServerShutdown);
            }
            () = ctx.cancel.cancelled() => {
                if !ctx.peer_gone.load(Ordering::Acquire) {
                    drain_pending_outbound(&mut ws_tx, &mut outbound_rx, ctx.cfg.write_timeout).await;
                    let _ = tokio::time::timeout(ctx.cfg.write_timeout, ws_tx.close()).await;
                }
                return None;
            }
            _ = ping_tick.tick() => {
                let now_ms = elapsed_ms(ctx.origin);
                let last = ctx.last_activity_ms.load(Ordering::Acquire);
                if now_ms.saturating_sub(last) > pong_limit_ms {
                    tracing::warn!(
                        idle_ms = now_ms.saturating_sub(last),
                        "websocket peer missed heartbeat pong deadline; evicting"
                    );
                    send_close_frame(&mut ws_tx, 1001, "heartbeat pong timeout", ctx.cfg.write_timeout).await;
                    ctx.cancel.cancel();
                    return Some(WsDisconnectReason::PongTimeout);
                }
                let ping_bytes = Bytes::copy_from_slice(&now_ms.to_be_bytes());
                if send_with_timeout(&mut ws_tx, Message::Ping(ping_bytes), ctx.cfg.write_timeout)
                    .await
                    .is_err()
                {
                    ctx.cancel.cancel();
                    return Some(WsDisconnectReason::WriteFailed);
                }
            }
            maybe_out = outbound_rx.recv() => {
                if let Some(reason) = handle_outbound_cmd(&mut ws_tx, maybe_out, ctx.cfg.write_timeout, &ctx.cancel, true).await {
                    return Some(reason);
                }
            }
            maybe_low = recv_optional_outbound(&mut low_outbound_rx), if low_outbound_rx.is_some() => {
                if maybe_low.is_none() {
                    low_outbound_rx = None;
                } else if let Some(reason) = handle_outbound_cmd(&mut ws_tx, maybe_low, ctx.cfg.write_timeout, &ctx.cancel, false).await {
                    return Some(reason);
                }
            }
        }
    }
}

async fn recv_optional_outbound(rx: &mut Option<mpsc::Receiver<OutboundWs>>) -> Option<OutboundWs> {
    match rx.as_mut() {
        Some(ch) => ch.recv().await,
        None => std::future::pending().await,
    }
}

async fn handle_outbound_cmd<S>(
    ws_tx: &mut S,
    maybe_cmd: Option<OutboundWs>,
    write_timeout: Duration,
    cancel: &CancelToken,
    close_on_none: bool,
) -> Option<WsDisconnectReason>
where
    S: SinkExt<Message> + Unpin,
{
    match maybe_cmd {
        Some(OutboundWs::Payload(payload)) => {
            let msg = payload_to_ws_message(payload);
            if send_with_timeout(ws_tx, msg, write_timeout).await.is_err() {
                tracing::warn!("websocket outbound write timed out or failed; closing session");
                cancel.cancel();
                return Some(WsDisconnectReason::WriteFailed);
            }
            None
        }
        Some(OutboundWs::Close(code, reason)) => {
            send_close_frame(ws_tx, code, reason, write_timeout).await;
            let _ = tokio::time::timeout(write_timeout, ws_tx.close()).await;
            cancel.cancel();
            Some(WsDisconnectReason::OutboundClosed)
        }
        None => {
            if close_on_none {
                let _ = tokio::time::timeout(write_timeout, ws_tx.close()).await;
                return Some(WsDisconnectReason::OutboundClosed);
            }
            None
        }
    }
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
