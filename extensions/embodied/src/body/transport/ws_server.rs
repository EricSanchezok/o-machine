// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ReverseWsTransport`: outbound-dialing reverse WebSocket listener (`tokio::net::TcpListener` +
//! `tokio-tungstenite`) allowing NAT-behind games, simulators, and robots to connect into
//! `oms-ext-embodied` using per-Body Bearer tokens with hybrid Text JSON + Binary `OMBF` framing.

use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt as _, StreamExt as _};
use http::StatusCode;
use sdk::CancelToken;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tracing::{debug, info, warn};

use crate::body::transport::frame::MediaFrameCodec;
use crate::body::transport::{
    BodyConnectionHandle, BodyTransportEvent, negotiate_handshake, next_connection_id,
};
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{BodyInboundEnvelope, BodyOutboundEnvelope, EmbodiedError, Result};
use crate::vault::EmbodiedVault;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const OUTBOUND_QUEUE_CAP: usize = 128;
const MAX_CONCURRENT_HANDSHAKES: usize = 64;
const MAX_CONCURRENT_CONNECTIONS: usize = 256;

/// Callback checking whether an authenticated `body_id` is currently enabled.
pub(crate) type BodyEnabledCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Live Reverse WebSocket server handle.
pub(crate) struct ReverseWsTransport {
    bound_addr: SocketAddr,
    shutdown: CancelToken,
    accept_task: JoinHandle<()>,
}

impl std::fmt::Debug for ReverseWsTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReverseWsTransport")
            .field("bound_addr", &self.bound_addr)
            .finish_non_exhaustive()
    }
}

impl ReverseWsTransport {
    /// Binds `listen_addr` and starts accepting authenticated external Body WebSocket sessions.
    pub(crate) async fn start(
        listen_addr: SocketAddr,
        vault: Arc<EmbodiedVault>,
        is_body_enabled: BodyEnabledCheck,
        runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
        event_tx: mpsc::Sender<BodyTransportEvent>,
        parent_cancel: &CancelToken,
    ) -> Result<Self> {
        let listener = TcpListener::bind(listen_addr).await.map_err(|err| {
            EmbodiedError::Transport(format!(
                "failed to bind reverse WebSocket listener on {listen_addr}: {err}"
            ))
        })?;
        let bound_addr = listener.local_addr().map_err(|err| {
            EmbodiedError::Transport(format!("resolve bound listener address: {err}"))
        })?;
        let shutdown = parent_cancel.child();
        let loop_cancel = shutdown.clone();
        let handshake_permits = Arc::new(Semaphore::new(MAX_CONCURRENT_HANDSHAKES));
        let connection_permits = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));

        let accept_task = tokio::spawn(async move {
            info!(listen_addr = %bound_addr, "embodied ReverseWsTransport listening");
            loop {
                let Some(accept_res) = loop_cancel.run_until_cancelled(listener.accept()).await
                else {
                    break;
                };
                match accept_res {
                    Ok((stream, peer)) => {
                        let Ok(connection_permit) =
                            Arc::clone(&connection_permits).try_acquire_owned()
                        else {
                            warn!(
                                peer = %peer,
                                limit = MAX_CONCURRENT_CONNECTIONS,
                                "ReverseWsTransport rejecting connection: max concurrent connections reached"
                            );
                            drop(stream);
                            continue;
                        };
                        let Ok(handshake_permit) =
                            Arc::clone(&handshake_permits).try_acquire_owned()
                        else {
                            warn!(
                                peer = %peer,
                                limit = MAX_CONCURRENT_HANDSHAKES,
                                "ReverseWsTransport rejecting connection: max concurrent handshakes reached"
                            );
                            drop(connection_permit);
                            drop(stream);
                            continue;
                        };
                        let vault = Arc::clone(&vault);
                        let enabled_check = Arc::clone(&is_body_enabled);
                        let cfg = Arc::clone(&runtime_config);
                        let tx = event_tx.clone();
                        let conn_cancel = loop_cancel.child();
                        tokio::spawn(async move {
                            handle_incoming_socket(
                                stream,
                                peer,
                                vault,
                                enabled_check,
                                cfg,
                                tx,
                                conn_cancel,
                                handshake_permit,
                                connection_permit,
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "ReverseWsTransport accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            debug!(listen_addr = %bound_addr, "embodied ReverseWsTransport stopped");
        });

        Ok(Self {
            bound_addr,
            shutdown,
            accept_task,
        })
    }

    /// Returns the actual bound socket address (resolving ephemeral `:0` ports).
    #[inline]
    #[must_use]
    pub(crate) const fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    /// Stops accepting new Body connections and drops active listener tasks.
    pub(crate) async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.accept_task.await;
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn handle_incoming_socket(
    stream: TcpStream,
    peer: SocketAddr,
    vault: Arc<EmbodiedVault>,
    is_body_enabled: BodyEnabledCheck,
    runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
    event_tx: mpsc::Sender<BodyTransportEvent>,
    conn_cancel: CancelToken,
    handshake_permit: OwnedSemaphorePermit,
    _connection_permit: OwnedSemaphorePermit,
) {
    let _ = stream.set_nodelay(true);
    let authed_body: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let authed_for_cb = Arc::clone(&authed_body);
    let vault_for_cb = Arc::clone(&vault);
    let enabled_for_cb = Arc::clone(&is_body_enabled);

    let ws_stream = match conn_cancel
        .run_until_cancelled(tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            accept_hdr_async(
                stream,
                move |req: &Request,
                      response: Response|
                      -> std::result::Result<Response, ErrorResponse> {
                    let path = req.uri().path();
                    if path != "/v1/body" && path != "/" {
                        return Err(http_reject(StatusCode::NOT_FOUND, "expected /v1/body"));
                    }
                    let Some(raw_auth) = req
                        .headers()
                        .get(http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                    else {
                        return Err(http_reject(
                            StatusCode::UNAUTHORIZED,
                            "missing Authorization: Bearer <token> header",
                        ));
                    };
                    let Some(bearer) = raw_auth
                        .strip_prefix("Bearer ")
                        .or_else(|| raw_auth.strip_prefix("bearer "))
                    else {
                        return Err(http_reject(
                            StatusCode::UNAUTHORIZED,
                            "Authorization header must use Bearer scheme",
                        ));
                    };
                    let Some(body_id) = vault_for_cb.authenticate_body_token(bearer) else {
                        return Err(http_reject(
                            StatusCode::UNAUTHORIZED,
                            "invalid or revoked body bearer token",
                        ));
                    };
                    if !enabled_for_cb(&body_id) {
                        return Err(http_reject(
                            StatusCode::FORBIDDEN,
                            "body is currently disabled by operator",
                        ));
                    }
                    *authed_for_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(body_id);
                    Ok(response)
                },
            ),
        ))
        .await
    {
        Some(Ok(Ok(ws))) => ws,
        Some(Ok(Err(err))) => {
            debug!(peer = %peer, error = %err, "ReverseWsTransport upgrade rejected");
            return;
        }
        Some(Err(_)) => {
            warn!(peer = %peer, "ReverseWsTransport HTTP upgrade handshake timed out");
            return;
        }
        None => {
            debug!(peer = %peer, "ReverseWsTransport HTTP upgrade cancelled");
            return;
        }
    };

    let Some(body_id) = authed_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    else {
        return;
    };

    let (mut ws_sink, mut ws_stream) = ws_stream.split();

    // Expect `body.handshake` as the first Text message within HANDSHAKE_TIMEOUT (cancellable on shutdown).
    let first_msg = match conn_cancel
        .run_until_cancelled(tokio::time::timeout(HANDSHAKE_TIMEOUT, ws_stream.next()))
        .await
    {
        Some(Ok(Some(Ok(Message::Text(text))))) => text,
        Some(Ok(Some(Ok(_)))) => {
            let _ = send_ws_json(
                &mut ws_sink,
                &BodyOutboundEnvelope::HandshakeError {
                    code: "invalid_argument".to_owned(),
                    message: "first frame must be JSON text body.handshake".to_owned(),
                },
            )
            .await;
            return;
        }
        _ => return,
    };

    let handshake = match serde_json::from_str::<BodyInboundEnvelope>(first_msg.as_str()) {
        Ok(BodyInboundEnvelope::Handshake(hs)) => hs,
        Ok(_) => {
            let _ = send_ws_json(
                &mut ws_sink,
                &BodyOutboundEnvelope::HandshakeError {
                    code: "invalid_argument".to_owned(),
                    message: "expected body.handshake as first message".to_owned(),
                },
            )
            .await;
            return;
        }
        Err(err) => {
            let _ = send_ws_json(
                &mut ws_sink,
                &BodyOutboundEnvelope::HandshakeError {
                    code: "invalid_argument".to_owned(),
                    message: format!("malformed body.handshake JSON: {err}"),
                },
            )
            .await;
            return;
        }
    };

    let (max_tools, max_rate_cap) = {
        let cfg = runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (cfg.max_tools_per_body, cfg.default_max_rate_hz)
    };

    let ack = match negotiate_handshake(&handshake, &body_id, max_tools, max_rate_cap) {
        Ok(ack) => ack,
        Err(err) => {
            let _ = send_ws_json(
                &mut ws_sink,
                &BodyOutboundEnvelope::HandshakeError {
                    code: err.code().to_owned(),
                    message: err.to_string(),
                },
            )
            .await;
            return;
        }
    };

    let heartbeat_ms = ack.heartbeat_ms;
    if !matches!(
        conn_cancel
            .run_until_cancelled(tokio::time::timeout(
                HANDSHAKE_TIMEOUT,
                send_ws_json(&mut ws_sink, &BodyOutboundEnvelope::HandshakeAck(ack)),
            ))
            .await,
        Some(Ok(Ok(())))
    ) {
        return;
    }
    drop(handshake_permit);

    let connection_id = next_connection_id();
    let (out_tx, mut out_rx) = mpsc::channel::<BodyOutboundEnvelope>(OUTBOUND_QUEUE_CAP);
    let handle =
        BodyConnectionHandle::new(body_id.clone(), connection_id, out_tx, conn_cancel.clone());

    if event_tx
        .send(BodyTransportEvent::Connected {
            body_id: body_id.clone(),
            connection_id,
            handshake,
            handle,
        })
        .await
        .is_err()
    {
        return;
    }

    info!(body_id = %body_id, connection_id, peer = %peer, "Body connected via ReverseWsTransport");

    let mut last_perception_seq: u64 = 0;
    let heartbeat_period_ms = heartbeat_ms.max(500);
    let liveness_timeout = Duration::from_millis(heartbeat_period_ms.saturating_mul(3));
    let mut last_alive_at = tokio::time::Instant::now();
    let mut ping_interval = tokio::time::interval(Duration::from_millis(heartbeat_period_ms));
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick.
    let _ = ping_interval.tick().await;

    let disconnect_reason = loop {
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
                                if !dispatch_inbound_envelope(
                                    &body_id,
                                    connection_id,
                                    env,
                                    &mut last_perception_seq,
                                    &event_tx,
                                ).await {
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
                        match MediaFrameCodec::decode(&bin) {
                            Ok(decoded) => {
                                if event_tx.send(BodyTransportEvent::MediaFrame {
                                    body_id: body_id.clone(),
                                    connection_id,
                                    frame: decoded,
                                }).await.is_err() {
                                    break "event receiver dropped".to_owned();
                                }
                            }
                            Err(err) => {
                                warn!(body_id = %body_id, error = %err, "ignoring malformed OMBF binary frame");
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        last_alive_at = tokio::time::Instant::now();
                        let _ = ws_sink.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_alive_at = tokio::time::Instant::now();
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        break "peer closed connection".to_owned();
                    }
                    Some(Err(err)) => {
                        break format!("websocket error: {err}");
                    }
                }
            }
        }
    };

    let _ = event_tx
        .send(BodyTransportEvent::Disconnected {
            body_id,
            connection_id,
            reason: disconnect_reason,
        })
        .await;
}

pub(crate) async fn dispatch_inbound_envelope(
    body_id: &str,
    connection_id: u64,
    env: BodyInboundEnvelope,
    last_perception_seq: &mut u64,
    event_tx: &mpsc::Sender<BodyTransportEvent>,
) -> bool {
    let evt = match env {
        BodyInboundEnvelope::Handshake(_) | BodyInboundEnvelope::Pong { .. } => return true,
        BodyInboundEnvelope::Perception(frame) => {
            if frame.sequence <= *last_perception_seq && *last_perception_seq > 0 {
                return true;
            }
            *last_perception_seq = frame.sequence;
            BodyTransportEvent::Perception {
                body_id: body_id.to_owned(),
                connection_id,
                frame,
            }
        }
        BodyInboundEnvelope::SenseResult {
            request_id,
            perception,
        } => BodyTransportEvent::SenseResult {
            body_id: body_id.to_owned(),
            connection_id,
            request_id,
            perception,
        },
        BodyInboundEnvelope::ControlAck {
            directive_revision,
            control_revision,
            mode,
            held,
        } => BodyTransportEvent::ControlAck {
            body_id: body_id.to_owned(),
            connection_id,
            directive_revision,
            control_revision,
            mode,
            held,
        },
        BodyInboundEnvelope::ExecuteAck(ack) => BodyTransportEvent::ExecuteAck {
            body_id: body_id.to_owned(),
            connection_id,
            ack,
        },
        BodyInboundEnvelope::ToolProgress(progress) => BodyTransportEvent::ToolProgress {
            body_id: body_id.to_owned(),
            connection_id,
            progress,
        },
        BodyInboundEnvelope::ToolResult(result) => BodyTransportEvent::ToolResult {
            body_id: body_id.to_owned(),
            connection_id,
            result,
        },
        BodyInboundEnvelope::Event(event) => BodyTransportEvent::Event {
            body_id: body_id.to_owned(),
            connection_id,
            event,
        },
    };
    event_tx.send(evt).await.is_ok()
}

pub(crate) async fn send_ws_json<S>(
    sink: &mut S,
    env: &BodyOutboundEnvelope,
) -> std::result::Result<(), ()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    let text = serde_json::to_string(env).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}

fn http_reject(status: StatusCode, msg: &str) -> ErrorResponse {
    http::Response::builder()
        .status(status)
        .body(Some(msg.to_owned()))
        .unwrap_or_else(|_| http::Response::new(Some(msg.to_owned())))
}

fn unix_now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}
