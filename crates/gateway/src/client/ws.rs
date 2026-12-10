// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared `tokio-tungstenite` client WebSocket dialer (`rustls` + `TCP_NODELAY`) and split
//! full-duplex session loop with client-side Ping/Pong dead-peer detection and write timeouts.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use proto::MachineId;
use proto::cancel::CancelToken;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, WebSocketConfig};
use tokio_tungstenite::{Connector, connect_async_tls_with_config, tungstenite};

use super::ClientConfig;
use super::endpoints::ensure_endpoint_transport_allowed;
use crate::codec::{CodecKind, WirePayload};
use crate::error::{GatewayError, Result};
use crate::protocol::{
    BEARER_SUBPROTOCOL_PREFIX, HEADER_MACHINE_ID, HEADER_PROFILE_VERSION, build_ws_url,
};

pub(super) struct ClientWsSender<Out> {
    outbound_tx: mpsc::Sender<ClientOutCmd>,
    codec: CodecKind,
    max_frame_bytes: usize,
    _marker: std::marker::PhantomData<fn(Out)>,
}

impl<Out> Clone for ClientWsSender<Out> {
    fn clone(&self) -> Self {
        Self {
            outbound_tx: self.outbound_tx.clone(),
            codec: self.codec,
            max_frame_bytes: self.max_frame_bytes,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<Out: Serialize> ClientWsSender<Out> {
    pub(super) async fn send(&self, frame: &Out) -> Result<()> {
        let payload = self.codec.encode_frame(frame, self.max_frame_bytes)?;
        self.outbound_tx
            .send(ClientOutCmd::Payload(payload))
            .await
            .map_err(|_| GatewayError::Closed("WebSocket outbound channel closed".to_owned()))
    }
}

pub(super) struct ClientWsSession<Out, In> {
    outbound_tx: mpsc::Sender<ClientOutCmd>,
    inbound_rx: mpsc::Receiver<Result<In>>,
    codec: CodecKind,
    server_profile_version: Option<u64>,
    max_frame_bytes: usize,
    cancel: CancelToken,
    _marker: std::marker::PhantomData<fn(Out)>,
}

enum ClientOutCmd {
    Payload(WirePayload),
    Close(tokio::sync::oneshot::Sender<()>),
}

impl<Out, In> ClientWsSession<Out, In>
where
    Out: Serialize,
    In: DeserializeOwned + Send + 'static,
{
    pub(super) async fn connect(
        config: &ClientConfig,
        endpoint: &str,
        path_and_query: &str,
    ) -> Result<Self> {
        let req = build_ws_request(config, endpoint, path_and_query)?;
        let mut ws_cfg = WebSocketConfig::default();
        ws_cfg.max_message_size = Some(config.max_ws_frame_bytes);
        ws_cfg.max_frame_size = Some(config.max_ws_frame_bytes);

        let connector = Connector::Rustls(shared_tls_config()?);
        let connect_fut = connect_async_tls_with_config(req, Some(ws_cfg), true, Some(connector));
        let (ws_stream, resp) =
            match tokio::time::timeout(config.connect_timeout, connect_fut).await {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => return Err(map_tungstenite_error(err)),
                Err(_) => {
                    return Err(GatewayError::Timeout(format!(
                        "WebSocket connect to '{path_and_query}' timed out"
                    )));
                }
            };

        if let Some(expected) = config.expected_machine_id.as_ref() {
            let Some(raw_mid) = resp
                .headers()
                .get(HEADER_MACHINE_ID)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(GatewayError::IdentityVerification(format!(
                    "WebSocket upgrade response missing '{HEADER_MACHINE_ID}' header (expected '{expected}')"
                )));
            };
            let actual = MachineId::new(raw_mid).map_err(|err| {
                GatewayError::IdentityVerification(format!(
                    "WebSocket upgrade returned invalid '{HEADER_MACHINE_ID}' header '{raw_mid}': {err}"
                ))
            })?;
            if &actual != expected {
                return Err(GatewayError::IdentityMismatch {
                    expected: expected.to_string(),
                    actual: actual.to_string(),
                });
            }
        }

        let negotiated_codec = resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            .and_then(CodecKind::from_subprotocol)
            .unwrap_or(config.codec);
        let server_profile_version = resp
            .headers()
            .get(HEADER_PROFILE_VERSION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());

        let (ws_tx, ws_rx) = ws_stream.split();
        let (out_tx, out_rx) = mpsc::channel::<ClientOutCmd>(256);
        let (pong_tx, pong_rx) = mpsc::channel::<Bytes>(16);
        let (in_tx, in_rx) = mpsc::channel::<Result<In>>(256);

        let cancel = CancelToken::new();
        let origin = Instant::now();
        let last_activity_ms = Arc::new(AtomicU64::new(0));
        let max_frame_bytes = config.max_ws_frame_bytes;

        spawn_client_writer(
            ws_tx,
            out_rx,
            pong_rx,
            in_tx.clone(),
            ClientWriterConfig {
                ping_interval: config.ping_interval,
                pong_timeout: config.pong_timeout,
                write_timeout: config.write_timeout,
                origin,
                last_activity_ms: Arc::clone(&last_activity_ms),
                cancel: cancel.clone(),
            },
        );
        spawn_client_reader(
            ws_rx,
            pong_tx,
            in_tx,
            ClientReaderConfig {
                codec: negotiated_codec,
                max_frame_bytes,
                origin,
                last_activity_ms,
                cancel: cancel.clone(),
            },
        );

        Ok(Self {
            outbound_tx: out_tx,
            inbound_rx: in_rx,
            codec: negotiated_codec,
            server_profile_version,
            max_frame_bytes,
            cancel,
            _marker: std::marker::PhantomData,
        })
    }

    #[inline]
    pub(super) const fn codec(&self) -> CodecKind {
        self.codec
    }

    #[inline]
    pub(super) const fn server_profile_version(&self) -> Option<u64> {
        self.server_profile_version
    }

    pub(super) fn sender(&self) -> ClientWsSender<Out> {
        ClientWsSender {
            outbound_tx: self.outbound_tx.clone(),
            codec: self.codec,
            max_frame_bytes: self.max_frame_bytes,
            _marker: std::marker::PhantomData,
        }
    }

    pub(super) async fn send(&self, frame: &Out) -> Result<()> {
        let payload = self.codec.encode_frame(frame, self.max_frame_bytes)?;
        self.outbound_tx
            .send(ClientOutCmd::Payload(payload))
            .await
            .map_err(|_| GatewayError::Closed("WebSocket outbound channel closed".to_owned()))
    }

    pub(super) async fn recv(&mut self) -> Option<Result<In>> {
        self.inbound_rx.recv().await
    }

    pub(super) async fn close(&self) {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        if self
            .outbound_tx
            .send(ClientOutCmd::Close(done_tx))
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_secs(2), done_rx).await;
        }
        self.cancel.cancel();
    }
}

impl<Out, In> Drop for ClientWsSession<Out, In> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct ClientWriterConfig {
    ping_interval: Duration,
    pong_timeout: Duration,
    write_timeout: Duration,
    origin: Instant,
    last_activity_ms: Arc<AtomicU64>,
    cancel: CancelToken,
}

fn shared_tls_config() -> Result<Arc<rustls::ClientConfig>> {
    static TLS_CONFIG: OnceLock<std::result::Result<Arc<rustls::ClientConfig>, String>> =
        OnceLock::new();
    TLS_CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|err| format!("configure rustls TLS versions failed: {err}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
            Ok(Arc::new(cfg))
        })
        .clone()
        .map_err(GatewayError::WebSocket)
}

fn build_ws_request(
    config: &ClientConfig,
    endpoint: &str,
    path_and_query: &str,
) -> Result<tungstenite::http::Request<()>> {
    ensure_endpoint_transport_allowed(endpoint, config.allow_insecure_http)?;
    let ws_url = build_ws_url(endpoint, path_and_query)?;
    let mut req = ws_url
        .into_client_request()
        .map_err(|err| GatewayError::InvalidArgument(format!("invalid WS URL: {err}")))?;

    let headers = req.headers_mut();
    if config.auth_via_subprotocol {
        let proto_val = format!(
            "{}, {BEARER_SUBPROTOCOL_PREFIX}{}",
            config.codec.subprotocol(),
            config.token
        );
        let hv = HeaderValue::from_str(&proto_val).map_err(|err| {
            GatewayError::InvalidArgument(format!("invalid subprotocol header: {err}"))
        })?;
        headers.insert("sec-websocket-protocol", hv);
    } else {
        let auth_val =
            HeaderValue::from_str(&format!("Bearer {}", config.token)).map_err(|err| {
                GatewayError::InvalidArgument(format!("invalid Authorization header: {err}"))
            })?;
        headers.insert("authorization", auth_val);
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static(config.codec.subprotocol()),
        );
    }
    Ok(req)
}

fn spawn_client_writer<S, In>(
    mut ws_tx: S,
    mut out_rx: mpsc::Receiver<ClientOutCmd>,
    mut pong_rx: mpsc::Receiver<Bytes>,
    in_tx: mpsc::Sender<Result<In>>,
    cfg: ClientWriterConfig,
) where
    S: SinkExt<Message> + Unpin + Send + 'static,
    In: Send + 'static,
{
    tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(cfg.ping_interval);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let _ = ping_tick.tick().await;
        let pong_limit_ms = u64::try_from(cfg.pong_timeout.as_millis()).unwrap_or(u64::MAX);

        loop {
            tokio::select! {
                biased;
                () = cfg.cancel.cancelled() => {
                    let _ = tokio::time::timeout(cfg.write_timeout, ws_tx.close()).await;
                    break;
                }
                Some(pong_bytes) = pong_rx.recv() => {
                    if send_ws(&mut ws_tx, Message::Pong(pong_bytes), cfg.write_timeout)
                        .await
                        .is_err()
                    {
                        cfg.cancel.cancel();
                        break;
                    }
                }
                maybe_cmd = out_rx.recv() => {
                    if !handle_writer_cmd(&mut ws_tx, maybe_cmd, &in_tx, cfg.write_timeout, &cfg.cancel).await {
                        break;
                    }
                }
                _ = ping_tick.tick() => {
                    let now_ms = elapsed_ms(cfg.origin);
                    let last = cfg.last_activity_ms.load(Ordering::Acquire);
                    if now_ms.saturating_sub(last) > pong_limit_ms {
                        let _ = in_tx.try_send(Err(GatewayError::Timeout(
                            "gateway server heartbeat pong timeout".to_owned(),
                        )));
                        cfg.cancel.cancel();
                        break;
                    }
                    let ping = Message::Ping(Bytes::copy_from_slice(&now_ms.to_be_bytes()));
                    if send_ws(&mut ws_tx, ping, cfg.write_timeout).await.is_err() {
                        let _ = in_tx.try_send(Err(GatewayError::WebSocket(
                            "failed to send heartbeat ping".to_owned(),
                        )));
                        cfg.cancel.cancel();
                        break;
                    }
                }
            }
        }
    });
}

async fn handle_writer_cmd<S, In>(
    ws_tx: &mut S,
    maybe_cmd: Option<ClientOutCmd>,
    in_tx: &mpsc::Sender<Result<In>>,
    write_timeout: Duration,
    cancel: &CancelToken,
) -> bool
where
    S: SinkExt<Message> + Unpin,
{
    match maybe_cmd {
        Some(ClientOutCmd::Payload(payload)) => {
            let msg = payload_to_tungstenite(payload);
            if send_ws(ws_tx, msg, write_timeout).await.is_err() {
                let _ = in_tx.try_send(Err(GatewayError::Timeout(
                    "WebSocket frame write timed out or failed".to_owned(),
                )));
                cancel.cancel();
                return false;
            }
            true
        }
        Some(ClientOutCmd::Close(done_tx)) => {
            let close = Message::Close(Some(CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Normal,
                reason: "client closing".into(),
            }));
            let _ = tokio::time::timeout(write_timeout, ws_tx.send(close)).await;
            let _ = tokio::time::timeout(write_timeout, ws_tx.close()).await;
            let _ = done_tx.send(());
            cancel.cancel();
            false
        }
        None => {
            let _ = tokio::time::timeout(write_timeout, ws_tx.close()).await;
            cancel.cancel();
            false
        }
    }
}

struct ClientReaderConfig {
    codec: CodecKind,
    max_frame_bytes: usize,
    origin: Instant,
    last_activity_ms: Arc<AtomicU64>,
    cancel: CancelToken,
}

fn spawn_client_reader<R, In>(
    mut ws_rx: R,
    pong_tx: mpsc::Sender<Bytes>,
    in_tx: mpsc::Sender<Result<In>>,
    cfg: ClientReaderConfig,
) where
    R: StreamExt<Item = std::result::Result<Message, tungstenite::Error>> + Unpin + Send + 'static,
    In: DeserializeOwned + Send + 'static,
{
    tokio::spawn(async move {
        while let Some(next_item) = cfg.cancel.run_until_cancelled(ws_rx.next()).await {
            let Some(res) = next_item else {
                break;
            };
            match res {
                Ok(msg) => {
                    cfg.last_activity_ms
                        .store(elapsed_ms(cfg.origin), Ordering::Release);
                    match msg {
                        Message::Text(text) => {
                            let payload = WirePayload::Text(text.to_string());
                            let decoded =
                                cfg.codec.decode_frame::<In>(&payload, cfg.max_frame_bytes);
                            if in_tx.send(decoded).await.is_err() {
                                break;
                            }
                        }
                        Message::Binary(bytes) => {
                            let payload = WirePayload::Binary(bytes);
                            let decoded =
                                cfg.codec.decode_frame::<In>(&payload, cfg.max_frame_bytes);
                            if in_tx.send(decoded).await.is_err() {
                                break;
                            }
                        }
                        Message::Ping(bytes) => {
                            let _ = pong_tx.try_send(bytes);
                        }
                        Message::Pong(_) | Message::Frame(_) => {}
                        Message::Close(frame) => {
                            let err = map_close_frame_error(frame);
                            let _ = in_tx.send(Err(err)).await;
                            break;
                        }
                    }
                }
                Err(err) => {
                    let _ = in_tx.send(Err(map_tungstenite_error(err))).await;
                    break;
                }
            }
        }
        cfg.cancel.cancel();
    });
}

fn map_close_frame_error(frame: Option<CloseFrame>) -> GatewayError {
    use tungstenite::protocol::frame::coding::CloseCode;
    let Some(f) = frame else {
        return GatewayError::WebSocket("peer closed connection".to_owned());
    };
    let detail = format!("{} ({})", f.code, f.reason);
    match f.code {
        CloseCode::Policy => GatewayError::Unauthorized(detail),
        CloseCode::Invalid | CloseCode::Unsupported | CloseCode::Protocol => {
            GatewayError::InvalidArgument(detail)
        }
        CloseCode::Size => GatewayError::FrameTooLarge { max_bytes: 0 },
        _ => GatewayError::WebSocket(format!("peer closed: {detail}")),
    }
}

fn payload_to_tungstenite(payload: WirePayload) -> Message {
    match payload {
        WirePayload::Text(text) => Message::Text(text.into()),
        WirePayload::Binary(bytes) => Message::Binary(bytes),
    }
}

async fn send_ws<S>(sink: &mut S, msg: Message, timeout: Duration) -> std::result::Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    match tokio::time::timeout(timeout, sink.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

fn map_tungstenite_error(err: tungstenite::Error) -> GatewayError {
    if let tungstenite::Error::Http(resp) = err {
        let status = resp.status().as_u16();
        let retry_after_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let msg = resp.body().as_deref().map_or_else(
            || format!("HTTP {status} during WebSocket handshake"),
            |b| String::from_utf8_lossy(b).into_owned(),
        );
        return match status {
            401 => GatewayError::Unauthorized(msg),
            403 => GatewayError::Forbidden(msg),
            400 => GatewayError::InvalidArgument(msg),
            429 => GatewayError::RateLimited {
                retry_after_secs,
                message: msg,
            },
            _ => GatewayError::Http {
                status,
                message: msg,
            },
        };
    }
    GatewayError::WebSocket(err.to_string())
}

#[inline]
fn elapsed_ms(origin: Instant) -> u64 {
    u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
}
