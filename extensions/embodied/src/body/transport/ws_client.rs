// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ForwardWsTransport`: optional outbound WebSocket connector dialing a LAN Body server on a
//! fixed `ws://` / `wss://` URL with automatic reconnect backoff and identical `om-body/0-beta`
//! Text JSON + Binary `OMBF` framing.

use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt as _, StreamExt as _};
use sdk::CancelToken;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::body::transport::frame::MediaFrameCodec;
use crate::body::transport::ws_server::{dispatch_inbound_envelope, send_ws_json};
use crate::body::transport::{
    BodyConnectionHandle, BodyTransportEvent, negotiate_handshake, next_connection_id,
};
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{BodyInboundEnvelope, BodyOutboundEnvelope};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const OUTBOUND_QUEUE_CAP: usize = 128;

/// Supervised outbound WebSocket connector handle for one `ForwardWs` Body.
pub(crate) struct ForwardWsTransport {
    cancel: CancelToken,
    task: Option<JoinHandle<()>>,
}

impl Drop for ForwardWsTransport {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl std::fmt::Debug for ForwardWsTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardWsTransport").finish_non_exhaustive()
    }
}

impl ForwardWsTransport {
    /// Spawns a reconnecting outbound WebSocket session for `body_id` targeting `url`.
    #[must_use]
    pub(crate) fn spawn(
        body_id: String,
        url: String,
        runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
        event_tx: mpsc::Sender<BodyTransportEvent>,
        parent_cancel: &CancelToken,
    ) -> Self {
        let cancel = parent_cancel.child();
        let loop_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let mut backoff_ms = 250_u64;
            while !loop_cancel.is_cancelled() {
                match Box::pin(run_once(
                    &body_id,
                    &url,
                    &runtime_config,
                    &event_tx,
                    &loop_cancel,
                ))
                .await
                {
                    Ok(()) => {
                        backoff_ms = 250;
                    }
                    Err(reason) => {
                        debug!(body_id = %body_id, url = %url, reason = %reason, "ForwardWsTransport cycle ended");
                    }
                }
                if loop_cancel.is_cancelled() {
                    break;
                }
                let _ = loop_cancel
                    .run_until_cancelled(tokio::time::sleep(Duration::from_millis(backoff_ms)))
                    .await;
                backoff_ms = (backoff_ms.saturating_mul(2)).min(5_000);
            }
        });
        Self {
            cancel,
            task: Some(task),
        }
    }

    /// Stops the outbound reconnect loop and drops any active WebSocket stream.
    pub(crate) async fn shutdown(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn run_once(
    body_id: &str,
    url: &str,
    runtime_config: &Arc<RwLock<EmbodiedRuntimeConfig>>,
    event_tx: &mpsc::Sender<BodyTransportEvent>,
    cancel: &CancelToken,
) -> std::result::Result<(), String> {
    let Some(connect_res) = Box::pin(cancel.run_until_cancelled(connect_async(url))).await else {
        return Ok(());
    };
    let (ws_stream, _) = connect_res.map_err(|err| format!("connect failed: {err}"))?;
    let (mut ws_sink, mut ws_stream) = ws_stream.split();

    let Ok(Some(Ok(Message::Text(first_msg)))) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ws_stream.next()).await
    else {
        return Err("handshake frame timeout or non-text".to_owned());
    };

    let Ok(BodyInboundEnvelope::Handshake(handshake)) =
        serde_json::from_str::<BodyInboundEnvelope>(first_msg.as_str())
    else {
        return Err("expected body.handshake as first message".to_owned());
    };

    let (max_tools, max_rate_cap) = {
        let cfg = runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (cfg.max_tools_per_body, cfg.default_max_rate_hz)
    };

    let ack = negotiate_handshake(&handshake, body_id, max_tools, max_rate_cap)
        .map_err(|err| err.to_string())?;
    let heartbeat_ms = ack.heartbeat_ms;
    send_ws_json(&mut ws_sink, &BodyOutboundEnvelope::HandshakeAck(ack))
        .await
        .map_err(|()| "failed to send handshake_ack".to_owned())?;

    let connection_id = next_connection_id();
    let (out_tx, mut out_rx) = mpsc::channel::<BodyOutboundEnvelope>(OUTBOUND_QUEUE_CAP);
    let conn_cancel = cancel.child();
    let handle = BodyConnectionHandle::new(
        body_id.to_owned(),
        connection_id,
        out_tx,
        conn_cancel.clone(),
    );

    if event_tx
        .send(BodyTransportEvent::Connected {
            body_id: body_id.to_owned(),
            connection_id,
            handshake,
            handle,
        })
        .await
        .is_err()
    {
        return Err("event receiver dropped".to_owned());
    }

    info!(body_id = %body_id, connection_id, url = %url, "Body connected via ForwardWsTransport");

    let mut last_seq: u64 = 0;
    let heartbeat_period_ms = heartbeat_ms.max(500);
    let liveness_timeout = Duration::from_millis(heartbeat_period_ms.saturating_mul(3));
    let mut last_alive_at = tokio::time::Instant::now();
    let mut ping_interval = tokio::time::interval(Duration::from_millis(heartbeat_period_ms));
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let _ = ping_interval.tick().await;

    let reason = loop {
        tokio::select! {
            () = conn_cancel.cancelled() => {
                let _ = ws_sink.send(Message::Close(None)).await;
                break "closed by host".to_owned();
            }
            _ = ping_interval.tick() => {
                if last_alive_at.elapsed() > liveness_timeout {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    break "heartbeat pong timeout".to_owned();
                }
                let ping = BodyOutboundEnvelope::Ping { timestamp_ms: unix_now_ms() };
                if send_ws_json(&mut ws_sink, &ping).await.is_err() {
                    break "heartbeat write failed".to_owned();
                }
            }
            maybe_out = out_rx.recv() => {
                let Some(outbound) = maybe_out else {
                    break "outbound channel closed".to_owned();
                };
                if send_ws_json(&mut ws_sink, &outbound).await.is_err() {
                    break "outbound write failed".to_owned();
                }
            }
            maybe_in = ws_stream.next() => {
                match maybe_in {
                    Some(Ok(Message::Text(text))) => {
                        last_alive_at = tokio::time::Instant::now();
                        match serde_json::from_str::<BodyInboundEnvelope>(text.as_str()) {
                            Ok(env) => {
                                if !dispatch_inbound_envelope(body_id, connection_id, env, &mut last_seq, event_tx).await {
                                    break "event receiver dropped".to_owned();
                                }
                            }
                            Err(err) => {
                                warn!(body_id = %body_id, error = %err, "ignoring malformed Body JSON frame");
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        last_alive_at = tokio::time::Instant::now();
                        if let Ok(decoded) = MediaFrameCodec::decode(&bin)
                            && event_tx.send(BodyTransportEvent::MediaFrame {
                                body_id: body_id.to_owned(),
                                connection_id,
                                frame: decoded,
                            }).await.is_err()
                        {
                            break "event receiver dropped".to_owned();
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        last_alive_at = tokio::time::Instant::now();
                        let _ = ws_sink.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_alive_at = tokio::time::Instant::now();
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break "peer closed connection".to_owned(),
                    Some(Err(err)) => break format!("websocket error: {err}"),
                }
            }
        }
    };

    let _ = event_tx
        .send(BodyTransportEvent::Disconnected {
            body_id: body_id.to_owned(),
            connection_id,
            reason: reason.clone(),
        })
        .await;
    Err(reason)
}

fn unix_now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}
