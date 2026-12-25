// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified private client transport choke point dispatching HTTP requests and WebSocket upgrades
//! cleanly across direct TCP/TLS (`http://`, `https://`) and Iroh QUIC (`iroh://`).

use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::{
    StreamExt as _, TryStreamExt as _,
    stream::{self, BoxStream},
};
use http::header::CONTENT_LENGTH;
use http::{HeaderMap, Method, StatusCode};
use proto::{ConnectionTransport, IrohRelayMode, is_iroh_endpoint};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config, tungstenite,
};

#[cfg(feature = "iroh-client")]
use super::iroh::IrohClientDialer;
use super::map_reqwest_err;
use super::ws::map_tungstenite_error;
use crate::error::{GatewayError, Result};
#[cfg(feature = "iroh-client")]
use crate::iroh_io::IrohBiStream;
use crate::protocol::is_loopback_endpoint;

const UPLOAD_PROGRESS_CHUNK_BYTES: usize = 64 * 1024;

pub(super) type ProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// Report bytes as each zero-copy chunk is consumed, including a single initial zero.
pub(super) fn upload_chunks(
    mut bytes: Bytes,
    on_progress: ProgressCallback,
) -> impl futures_util::Stream<Item = std::result::Result<Bytes, Infallible>> + Send + Sync {
    let total = bytes.len() as u64;
    on_progress(0, total);
    stream::iter(std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let chunk = bytes.split_to(bytes.len().min(UPLOAD_PROGRESS_CHUNK_BYTES));
        on_progress(total - bytes.len() as u64, total);
        Some(Ok(chunk))
    }))
}

pub(super) enum HttpRequestBody {
    Empty,
    Bytes(Bytes),
    BytesWithProgress {
        bytes: Bytes,
        on_progress: ProgressCallback,
    },
}

pub(super) struct HttpRequestSpec {
    pub(super) method: Method,
    pub(super) path_and_query: String,
    pub(super) headers: HeaderMap,
    pub(super) body: HttpRequestBody,
}

impl HttpRequestSpec {
    pub(super) fn get(path_and_query: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            path_and_query: path_and_query.into(),
            headers: HeaderMap::new(),
            body: HttpRequestBody::Empty,
        }
    }

    pub(super) fn head(path_and_query: impl Into<String>) -> Self {
        Self {
            method: Method::HEAD,
            path_and_query: path_and_query.into(),
            headers: HeaderMap::new(),
            body: HttpRequestBody::Empty,
        }
    }

    pub(super) fn post(path_and_query: impl Into<String>, body: HttpRequestBody) -> Self {
        Self {
            method: Method::POST,
            path_and_query: path_and_query.into(),
            headers: HeaderMap::new(),
            body,
        }
    }
}

fn check_response_content_length(headers: &HeaderMap, max_bytes: usize) -> Result<()> {
    if let Some(len) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && len > max_bytes as u64
    {
        return Err(GatewayError::PayloadTooLarge { max_bytes });
    }
    Ok(())
}

/// The caller validates response identity before consuming any body bytes.
pub(super) struct HttpResponseStream {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) body: BoxStream<'static, Result<Bytes>>,
}

impl HttpResponseStream {
    /// Empty frames are not progress. Only delivered bytes restart the idle clock.
    pub(super) async fn next_chunk(&mut self, idle: Duration) -> Result<Option<Bytes>> {
        let deadline = tokio::time::Instant::now() + idle;
        loop {
            let chunk = tokio::time::timeout_at(deadline, self.body.try_next())
                .await
                .map_err(|_| GatewayError::Timeout("HTTP response body stalled".to_owned()))??;
            if chunk.as_ref().is_none_or(|bytes| !bytes.is_empty()) {
                return Ok(chunk);
            }
        }
    }

    pub(super) async fn collect(
        mut self,
        max_bytes: usize,
        idle: Duration,
    ) -> Result<HttpResponseData> {
        check_response_content_length(&self.headers, max_bytes)?;
        let mut body = BytesMut::new();
        while let Some(chunk) = self.next_chunk(idle).await? {
            if chunk.len() > max_bytes.saturating_sub(body.len()) {
                return Err(GatewayError::PayloadTooLarge { max_bytes });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponseData {
            status: self.status,
            headers: self.headers,
            body: body.freeze(),
        })
    }
}

pub(super) struct HttpResponseData {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
}

pub(super) enum ClientWsStream {
    TcpTls(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    #[cfg(feature = "iroh-client")]
    Iroh(
        Box<WebSocketStream<IrohBiStream>>,
        iroh::endpoint::Connection,
    ),
}

/// The exact socket selected at upgrade, independent of later HTTP endpoint elections.
#[derive(Clone)]
pub(super) enum WebSocketPath {
    Disconnected,
    Direct(ConnectionTransport),
    #[cfg(feature = "iroh-client")]
    Iroh(iroh::endpoint::Connection),
}

impl WebSocketPath {
    pub(super) fn from_tcp(socket: &MaybeTlsStream<TcpStream>) -> Result<Self> {
        match socket {
            MaybeTlsStream::Plain(_) => Ok(Self::Direct(ConnectionTransport::DirectHttp)),
            MaybeTlsStream::Rustls(_) => Ok(Self::Direct(ConnectionTransport::DirectHttps)),
            _ => Err(GatewayError::InvalidArgument(
                "unsupported WebSocket transport".to_owned(),
            )),
        }
    }

    pub(super) fn sample(&self) -> Option<ConnectionTransport> {
        match self {
            Self::Disconnected => None,
            Self::Direct(kind) => Some(*kind),
            #[cfg(feature = "iroh-client")]
            Self::Iroh(connection) => super::iroh::selected_path(connection),
        }
    }
}

pub(super) struct ClientTransport {
    loopback_http: reqwest::Client,
    remote_http: reqwest::Client,
    connect_timeout: Duration,
    request_timeout: Duration,
    #[cfg(feature = "iroh-client")]
    iroh: Arc<IrohClientDialer>,
}

impl ClientTransport {
    pub(super) fn new(
        connect_timeout: Duration,
        request_timeout: Duration,
        iroh_relay_mode: IrohRelayMode,
        iroh_relay_urls: Vec<String>,
    ) -> Result<Self> {
        let loopback_http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(request_timeout)
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|err| GatewayError::Http {
                status: 0,
                message: format!("build loopback HTTP client failed: {err}"),
            })?;
        let remote_http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(request_timeout)
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| GatewayError::Http {
                status: 0,
                message: format!("build remote HTTP client failed: {err}"),
            })?;
        #[cfg(not(feature = "iroh-client"))]
        let _ = (iroh_relay_mode, iroh_relay_urls);
        Ok(Self {
            loopback_http,
            remote_http,
            connect_timeout,
            request_timeout,
            #[cfg(feature = "iroh-client")]
            iroh: Arc::new(IrohClientDialer::new(iroh_relay_mode, iroh_relay_urls)),
        })
    }

    pub(super) fn with_http_client(
        http: reqwest::Client,
        connect_timeout: Duration,
        request_timeout: Duration,
        iroh_relay_mode: IrohRelayMode,
        iroh_relay_urls: Vec<String>,
    ) -> Self {
        #[cfg(not(feature = "iroh-client"))]
        let _ = (iroh_relay_mode, iroh_relay_urls);
        Self {
            loopback_http: http.clone(),
            remote_http: http,
            connect_timeout,
            request_timeout,
            #[cfg(feature = "iroh-client")]
            iroh: Arc::new(IrohClientDialer::new(iroh_relay_mode, iroh_relay_urls)),
        }
    }

    fn http_client_for(&self, base_endpoint: &str) -> &reqwest::Client {
        if is_loopback_endpoint(base_endpoint) {
            &self.loopback_http
        } else {
            &self.remote_http
        }
    }

    /// Public health, identity and pairing documents are bounded before
    /// deserialization. They establish identity independently of bearer calls.
    pub(super) async fn send_handshake(
        &self,
        base_endpoint: &str,
        spec: HttpRequestSpec,
    ) -> Result<HttpResponseData> {
        const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
        let deadline = tokio::time::Instant::now() + self.request_timeout;
        let response = self
            .open_http(
                base_endpoint,
                spec,
                self.request_timeout,
                self.request_timeout,
            )
            .await?;
        tokio::time::timeout_at(
            deadline,
            response.collect(MAX_DOCUMENT_BYTES, self.request_timeout),
        )
        .await
        .map_err(|_| GatewayError::Timeout("HTTP response body timed out".to_owned()))?
    }

    /// Opens an HTTP response stream across direct TCP/TLS or Iroh QUIC.
    ///
    /// `header_timeout` bounds sending the request and receiving response headers.
    /// `body_budget` bounds the total HTTP request/response transfer; requests with a
    /// non-empty upload body extend the send/header deadline to at least `body_budget` so
    /// large uploads are not cut off by a shorter default header timeout.
    pub(super) async fn open_http(
        &self,
        base_endpoint: &str,
        spec: HttpRequestSpec,
        header_timeout: Duration,
        body_budget: Duration,
    ) -> Result<HttpResponseStream> {
        let has_request_body = !matches!(spec.body, HttpRequestBody::Empty);
        let send_timeout = if has_request_body {
            header_timeout.max(body_budget)
        } else {
            header_timeout
        };
        let total_budget = body_budget.max(send_timeout);

        if is_iroh_endpoint(base_endpoint) {
            #[cfg(not(feature = "iroh-client"))]
            return Err(iroh_client_disabled(base_endpoint));
            #[cfg(feature = "iroh-client")]
            {
                let uri = proto::IrohEndpointUri::parse(base_endpoint)
                    .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
                return Box::pin(self.iroh.open_http(
                    &uri,
                    spec,
                    self.connect_timeout,
                    send_timeout,
                ))
                .await;
            }
        }
        let url = format!("{base_endpoint}{}", spec.path_and_query);
        let http = self.http_client_for(base_endpoint);
        let mut req = http.request(spec.method, url).headers(spec.headers);
        if total_budget != self.request_timeout {
            req = req.timeout(total_budget);
        }
        req = match spec.body {
            HttpRequestBody::Empty => req,
            HttpRequestBody::Bytes(raw) => req.body(raw),
            HttpRequestBody::BytesWithProgress { bytes, on_progress } => req
                .header(CONTENT_LENGTH, bytes.len())
                .body(reqwest::Body::wrap_stream(upload_chunks(
                    bytes,
                    on_progress,
                ))),
        };

        let response = tokio::time::timeout(send_timeout, req.send())
            .await
            .map_err(|_| GatewayError::Timeout("HTTP response headers timed out".to_owned()))?
            .map_err(|err| map_reqwest_err(&err))?;
        Ok(HttpResponseStream {
            status: response.status(),
            headers: response.headers().clone(),
            body: response
                .bytes_stream()
                .map_err(|err| map_reqwest_err(&err))
                .boxed(),
        })
    }

    pub(super) async fn connect_ws(
        &self,
        base_endpoint: &str,
        req: tungstenite::http::Request<()>,
        ws_cfg: WebSocketConfig,
        path_for_error: &str,
    ) -> Result<(ClientWsStream, tungstenite::http::Response<Option<Vec<u8>>>)> {
        if is_iroh_endpoint(base_endpoint) {
            #[cfg(not(feature = "iroh-client"))]
            return Err(iroh_client_disabled(base_endpoint));
            #[cfg(feature = "iroh-client")]
            return Box::pin(self.connect_ws_iroh(base_endpoint, req, ws_cfg, path_for_error))
                .await;
        }
        let connector = Connector::Rustls(shared_tls_config()?);
        let connect_fut = connect_async_tls_with_config(req, Some(ws_cfg), true, Some(connector));
        match tokio::time::timeout(self.connect_timeout, connect_fut).await {
            Ok(Ok((ws_stream, resp))) => Ok((ClientWsStream::TcpTls(Box::new(ws_stream)), resp)),
            Ok(Err(err)) => Err(map_tungstenite_error(err)),
            Err(_) => Err(GatewayError::Timeout(format!(
                "WebSocket connect to '{path_for_error}' timed out"
            ))),
        }
    }

    #[cfg(feature = "iroh-client")]
    async fn connect_ws_iroh(
        &self,
        base_endpoint: &str,
        req: tungstenite::http::Request<()>,
        ws_cfg: WebSocketConfig,
        path_for_error: &str,
    ) -> Result<(ClientWsStream, tungstenite::http::Response<Option<Vec<u8>>>)> {
        let uri = proto::IrohEndpointUri::parse(base_endpoint)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        let connect = async {
            let (stream, connection) = self.iroh.open_bi_stream(&uri).await?;
            let (ws, response) =
                tokio_tungstenite::client_async_with_config(req, stream, Some(ws_cfg))
                    .await
                    .map_err(map_tungstenite_error)?;
            Ok((ClientWsStream::Iroh(Box::new(ws), connection), response))
        };
        tokio::time::timeout(self.connect_timeout, connect)
            .await
            .map_err(|_| {
                GatewayError::Timeout(format!(
                    "Iroh WebSocket connect to '{path_for_error}' timed out"
                ))
            })?
    }

    #[cfg(feature = "iroh-client")]
    pub(super) fn active_iroh_path(&self, endpoint: &str) -> Option<ConnectionTransport> {
        self.iroh
            .active_path_kind(&proto::IrohEndpointUri::parse(endpoint).ok()?)
    }
}

#[cfg(not(feature = "iroh-client"))]
fn iroh_client_disabled(endpoint: &str) -> GatewayError {
    GatewayError::InvalidArgument(format!(
        "cannot dial '{endpoint}': Iroh client transport is disabled in this build (enable gateway/iroh-client)"
    ))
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
