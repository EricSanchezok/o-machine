// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified private client transport choke point dispatching HTTP requests and WebSocket upgrades
//! cleanly across direct TCP/TLS (`http://`, `https://`) and Iroh QUIC (`iroh://`).

use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use http::header::CONTENT_LENGTH;
use http::{HeaderMap, Method, StatusCode};
use proto::{
    ConnectionTransport, EndpointTransport, IrohRelayMode, classify_endpoint_transport,
    is_iroh_endpoint,
};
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

pub(super) const UPLOAD_PROGRESS_CHUNK_BYTES: usize = 64 * 1024;

pub(super) type ProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;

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

pub(super) struct HttpResponseData {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
}

pub(super) enum ClientWsStream {
    TcpTls(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    #[cfg(feature = "iroh-client")]
    Iroh(Box<WebSocketStream<IrohBiStream>>),
}

pub(super) struct ClientTransport {
    loopback_http: reqwest::Client,
    remote_http: reqwest::Client,
    connect_timeout: Duration,
    #[cfg(feature = "iroh-client")]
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
            #[cfg(feature = "iroh-client")]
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
        let _ = (request_timeout, iroh_relay_mode, iroh_relay_urls);
        Self {
            loopback_http: http.clone(),
            remote_http: http,
            connect_timeout,
            #[cfg(feature = "iroh-client")]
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

    pub(super) async fn send_http(
        &self,
        base_endpoint: &str,
        spec: HttpRequestSpec,
    ) -> Result<HttpResponseData> {
        if is_iroh_endpoint(base_endpoint) {
            return Box::pin(self.send_http_iroh(base_endpoint, spec)).await;
        }
        Box::pin(self.send_http_reqwest(base_endpoint, spec)).await
    }

    async fn send_http_reqwest(
        &self,
        base_endpoint: &str,
        spec: HttpRequestSpec,
    ) -> Result<HttpResponseData> {
        let url = format!("{base_endpoint}{}", spec.path_and_query);
        let http = self.http_client_for(base_endpoint);
        let mut req = http.request(spec.method, url).headers(spec.headers);
        req = match spec.body {
            HttpRequestBody::Empty => req,
            HttpRequestBody::Bytes(raw) => req.body(raw),
            HttpRequestBody::BytesWithProgress { bytes, on_progress } => {
                let total = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                on_progress(0, total);
                if bytes.is_empty() {
                    req.header(CONTENT_LENGTH, "0").body(bytes)
                } else {
                    let body_stream = stream::unfold(
                        (bytes, 0_usize, total, on_progress),
                        |(buf, offset, total_bytes, cb)| async move {
                            if offset >= buf.len() {
                                return None;
                            }
                            let end = offset
                                .saturating_add(UPLOAD_PROGRESS_CHUNK_BYTES)
                                .min(buf.len());
                            let chunk = buf.slice(offset..end);
                            let sent = u64::try_from(end).unwrap_or(total_bytes);
                            cb(sent, total_bytes);
                            Some((Ok::<Bytes, Infallible>(chunk), (buf, end, total_bytes, cb)))
                        },
                    );
                    req.header(CONTENT_LENGTH, total.to_string())
                        .body(reqwest::Body::wrap_stream(body_stream))
                }
            }
        };

        let resp = req.send().await.map_err(|err| map_reqwest_err(&err))?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp.bytes().await.map_err(|err| map_reqwest_err(&err))?;
        Ok(HttpResponseData {
            status,
            headers,
            body,
        })
    }

    #[cfg(feature = "iroh-client")]
    async fn send_http_iroh(
        &self,
        base_endpoint: &str,
        spec: HttpRequestSpec,
    ) -> Result<HttpResponseData> {
        let uri = proto::IrohEndpointUri::parse(base_endpoint)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        self.iroh
            .send_http(&uri, spec, self.connect_timeout, self.request_timeout)
            .await
    }

    #[cfg(not(feature = "iroh-client"))]
    #[allow(clippy::unused_async)]
    async fn send_http_iroh(
        &self,
        base_endpoint: &str,
        _spec: HttpRequestSpec,
    ) -> Result<HttpResponseData> {
        Err(GatewayError::InvalidArgument(format!(
            "cannot dial '{base_endpoint}': Iroh client transport is disabled in this build (enable gateway/iroh-client)"
        )))
    }

    pub(super) async fn connect_ws(
        &self,
        base_endpoint: &str,
        req: tungstenite::http::Request<()>,
        ws_cfg: WebSocketConfig,
        path_for_error: &str,
    ) -> Result<(ClientWsStream, tungstenite::http::Response<Option<Vec<u8>>>)> {
        if is_iroh_endpoint(base_endpoint) {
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
        let bi_stream = self.iroh.open_bi_stream(&uri, self.connect_timeout).await?;
        let upgrade_fut = tokio_tungstenite::client_async_with_config(req, bi_stream, Some(ws_cfg));
        match tokio::time::timeout(self.connect_timeout, upgrade_fut).await {
            Ok(Ok((ws_stream, resp))) => Ok((ClientWsStream::Iroh(Box::new(ws_stream)), resp)),
            Ok(Err(err)) => Err(map_tungstenite_error(err)),
            Err(_) => Err(GatewayError::Timeout(format!(
                "Iroh WebSocket connect to '{path_for_error}' timed out"
            ))),
        }
    }

    #[cfg(not(feature = "iroh-client"))]
    #[allow(clippy::unused_async)]
    async fn connect_ws_iroh(
        &self,
        base_endpoint: &str,
        _req: tungstenite::http::Request<()>,
        _ws_cfg: WebSocketConfig,
        _path_for_error: &str,
    ) -> Result<(ClientWsStream, tungstenite::http::Response<Option<Vec<u8>>>)> {
        Err(GatewayError::InvalidArgument(format!(
            "cannot dial WebSocket over '{base_endpoint}': Iroh client transport is disabled in this build (enable gateway/iroh-client)"
        )))
    }

    pub(super) fn connection_transport(&self, base_endpoint: &str) -> ConnectionTransport {
        match classify_endpoint_transport(base_endpoint) {
            Some(EndpointTransport::DirectHttps) => ConnectionTransport::DirectHttps,
            Some(EndpointTransport::DirectHttp) | None => ConnectionTransport::DirectHttp,
            Some(EndpointTransport::Iroh) => self.iroh_connection_transport(base_endpoint),
        }
    }

    #[cfg(feature = "iroh-client")]
    fn iroh_connection_transport(&self, base_endpoint: &str) -> ConnectionTransport {
        match proto::IrohEndpointUri::parse(base_endpoint) {
            Ok(uri) => self.iroh.active_path_kind(&uri),
            Err(_) => ConnectionTransport::IrohRelayed,
        }
    }

    #[cfg(not(feature = "iroh-client"))]
    fn iroh_connection_transport(&self, _base_endpoint: &str) -> ConnectionTransport {
        ConnectionTransport::IrohRelayed
    }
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
