// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane `axum 0.8` HTTP/WebSocket transport server with `TCP_NODELAY`, pre-upgrade
//! authentication, Ping/Pong dead-peer eviction, RFC 9110 `Range` blob streaming, and graceful
//! shutdown draining.

mod auth;
mod blobs;
mod control;
mod data;
mod extension;
mod identity;
#[cfg(feature = "iroh-server")]
mod iroh;
mod rate_limit;
mod signal;
mod ws;

pub use rate_limit::{
    DEFAULT_AUTH_FAILURES_PER_MIN, DEFAULT_GLOBAL_MULTIPLIER, DEFAULT_IDENTITY_PER_MIN,
    DEFAULT_PAIR_REDEEM_PER_MIN, RateLimitBucket, RateLimitConfig, RateLimiter,
};

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Request, State};
use axum::http::header::{
    ACCEPT_RANGES, AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE,
    RETRY_AFTER,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use kernel::{CancelToken, Kernel};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower_http::cors::{Any, CorsLayer};

use crate::error::{GatewayError, Result};
use crate::protocol::{
    HEADER_BLOB_NAME, HEADER_BLOB_PINNED, HEADER_BLOB_PREVIEW_SIZE, HEADER_BLOB_PREVIEW_VERSION,
    HEADER_BLOB_SOURCE, HEADER_MACHINE_ID, HEADER_PRESENTATION_FORMATS, HEADER_PROFILE_VERSION,
    IpNet, PATH_BLOBS, PATH_CONTROL, PATH_DATA, PATH_EXTENSION, PATH_HEALTHZ, PATH_IDENTITY,
    PATH_LIVEZ, PATH_PAIR_REDEEM, PATH_READYZ, PATH_SIGNAL, resolve_client_ip_from_xff_bytes,
};

/// Missing, duplicated or invalid advertisements all select the legacy response.
fn presentation_formats(headers: &HeaderMap) -> proto::PresentationFormats {
    let mut values = headers.get_all(HEADER_PRESENTATION_FORMATS).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(|raw| raw.parse().ok())
            .unwrap_or_default(),
        _ => proto::PresentationFormats::default(),
    }
}

/// Default WebSocket Ping heartbeat interval (`20s`).
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(20);
/// Default dead-peer silence ceiling before evicting a stalled WebSocket session (`45s`).
pub const DEFAULT_PONG_TIMEOUT: Duration = Duration::from_secs(45);
/// Default per-frame write timeout isolating slow clients (`15s`).
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// Default timeout for a newly connected remote node to submit its initial `Register` frame (`10s`).
pub const DEFAULT_REGISTER_TIMEOUT: Duration = Duration::from_secs(10);
/// Default maximum encoded or decoded WebSocket frame byte size (`4 MiB`).
pub const DEFAULT_MAX_WS_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum Control Plane JSON RPC request body size (`2 MiB`).
pub const DEFAULT_MAX_CONTROL_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Default maximum raw binary blob upload size (`50 MiB`).
pub use proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES;
/// Default maximum concurrent WebSocket sessions across Data, Signal, and Extension planes (`512`).
pub const DEFAULT_MAX_WS_CONNECTIONS: usize = 512;

/// Operational limits, timeouts, and CORS policy for [`GatewayServer`].
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Interval between outbound WebSocket Ping liveness probes.
    pub ping_interval: Duration,
    /// Maximum elapsed silence before evicting an unresponsive WebSocket peer.
    pub pong_timeout: Duration,
    /// Per-frame WebSocket write timeout protecting shared server resources from stalled sockets.
    pub write_timeout: Duration,
    /// Maximum time allowed for a remote node to transmit its initial `Register` frame after upgrade.
    pub register_timeout: Duration,
    /// Maximum encoded or decoded WebSocket frame size in bytes (also caps gzip decompression).
    pub max_ws_frame_bytes: usize,
    /// Maximum Control Plane JSON RPC body size in bytes.
    pub max_control_body_bytes: usize,
    /// Maximum raw binary blob upload body size in bytes.
    pub max_blob_upload_bytes: usize,
    /// Maximum concurrent WebSocket connections across all planes (`512` default; `0` disables).
    pub max_ws_connections: usize,
    /// Optional explicit CORS allowed origins (`None` disables permissive wildcard CORS; `Some(vec!["*"])` allows all).
    pub cors_allowed_origins: Option<Vec<String>>,
    /// Trusted reverse-proxy IP/CIDR blocks allowed to supply `X-Forwarded-For` client IPs.
    pub trusted_proxies: Vec<IpNet>,
    /// Per-IP and global rate-limiting configuration for public endpoints and auth failures.
    pub rate_limit: RateLimitConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            ping_interval: DEFAULT_PING_INTERVAL,
            pong_timeout: DEFAULT_PONG_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            register_timeout: DEFAULT_REGISTER_TIMEOUT,
            max_ws_frame_bytes: DEFAULT_MAX_WS_FRAME_BYTES,
            max_control_body_bytes: DEFAULT_MAX_CONTROL_BODY_BYTES,
            max_blob_upload_bytes: DEFAULT_MAX_BLOB_UPLOAD_BYTES,
            max_ws_connections: DEFAULT_MAX_WS_CONNECTIONS,
            cors_allowed_origins: None,
            trusted_proxies: Vec::new(),
            rate_limit: RateLimitConfig::default(),
        }
    }
}

static WARNED_MISSING_PEER_IP: AtomicBool = AtomicBool::new(false);

/// Local `ConnectInfo` newtype carrying the accepted TCP peer [`SocketAddr`].
#[derive(Debug, Clone, Copy)]
pub(super) struct PeerSocketAddr(pub(super) SocketAddr);

/// Infallible Axum extractor yielding the TCP peer IP (`None` in `oneshot` router tests without a
/// bound socket, causing proxy trust to fail closed rather than spoofing `127.0.0.1`).
#[derive(Debug, Clone, Copy)]
pub(super) struct MaybePeerIp(pub(super) Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for MaybePeerIp {
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl std::future::Future<Output = std::result::Result<Self, Self::Rejection>> + Send {
        let ip = parts
            .extensions
            .get::<ConnectInfo<PeerSocketAddr>>()
            .map(|ci| ci.0.0.ip());
        std::future::ready(Ok(Self(ip)))
    }
}

#[derive(Clone)]
pub(super) struct ServerState {
    pub(super) kernel: Arc<Kernel>,
    pub(super) config: Arc<ServerConfig>,
    pub(super) limiter: Arc<RateLimiter>,
    previews: Arc<blobs::previews::PreviewCache>,
    pub(super) ws_permits: Option<Arc<Semaphore>>,
    pub(super) shutdown: CancelToken,
}

impl ServerState {
    pub(super) fn resolve_client_ip(&self, peer_ip: Option<IpAddr>, headers: &HeaderMap) -> IpAddr {
        let Some(peer_ip) = peer_ip else {
            if !WARNED_MISSING_PEER_IP.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "gateway request missing TCP ConnectInfo peer IP; ignoring X-Forwarded-For headers (fail-closed)"
                );
            }
            return IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        };
        let xff_bytes: Vec<&[u8]> = headers
            .get_all("x-forwarded-for")
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        resolve_client_ip_from_xff_bytes(peer_ip, &xff_bytes, &self.config.trusted_proxies)
    }

    pub(super) fn try_acquire_ws_permit(&self) -> Result<Option<OwnedSemaphorePermit>> {
        let Some(sem) = &self.ws_permits else {
            return Ok(None);
        };
        Arc::clone(sem)
            .try_acquire_owned()
            .map(Some)
            .map_err(|_| GatewayError::RateLimited {
                retry_after_secs: Some(5),
                message: format!(
                    "maximum concurrent WebSocket connections ({}) reached",
                    self.config.max_ws_connections
                ),
            })
    }

    pub(super) fn check_rate_limit(
        &self,
        bucket: RateLimitBucket,
        client_ip: IpAddr,
    ) -> Result<()> {
        self.limiter
            .check_and_consume(bucket, client_ip)
            .map_err(|retry_after_secs| crate::error::GatewayError::RateLimited {
                retry_after_secs: Some(retry_after_secs),
                message: format!(
                    "too many requests for {bucket:?}; retry after {retry_after_secs}s"
                ),
            })
    }

    pub(super) fn check_auth_allowed(&self, client_ip: IpAddr) -> Result<()> {
        self.limiter
            .check_auth_allowed(client_ip)
            .map_err(|retry_after_secs| crate::error::GatewayError::RateLimited {
                retry_after_secs: Some(retry_after_secs),
                message: format!(
                    "too many failed authentication attempts; retry after {retry_after_secs}s"
                ),
            })
    }

    pub(super) fn record_auth_failure(&self, client_ip: IpAddr) {
        self.limiter.record_auth_failure(client_ip);
    }
}

/// Transport server exposing O-Machine's Data, Control (RPC + Blobs), and Extension planes.
#[derive(Clone)]
pub struct GatewayServer {
    state: ServerState,
}

impl GatewayServer {
    /// Constructs a [`GatewayServer`] wrapping `kernel` with `config` and an independent shutdown token.
    pub fn new(kernel: Arc<Kernel>, config: ServerConfig) -> Self {
        Self::with_shutdown(kernel, config, CancelToken::new())
    }

    /// Constructs a [`GatewayServer`] wired to an external [`CancelToken`] for coordinated shutdown.
    pub fn with_shutdown(kernel: Arc<Kernel>, config: ServerConfig, shutdown: CancelToken) -> Self {
        let limiter = Arc::new(RateLimiter::new(&config.rate_limit));
        let ws_permits = (config.max_ws_connections > 0)
            .then(|| Arc::new(Semaphore::new(config.max_ws_connections)));
        Self {
            state: ServerState {
                kernel,
                config: Arc::new(config),
                limiter,
                previews: Arc::default(),
                ws_permits,
                shutdown,
            },
        }
    }

    /// Returns the server's graceful shutdown [`CancelToken`].
    #[inline]
    pub fn shutdown_token(&self) -> CancelToken {
        self.state.shutdown.clone()
    }

    /// Triggers graceful shutdown across the TCP listener and all active WebSocket sessions.
    #[inline]
    pub fn shutdown(&self) {
        self.state.shutdown.cancel();
    }

    /// Builds the `axum::Router` mounting all three planes and `/healthz`.
    pub fn router(&self) -> Router {
        let blob_item_path = format!("{PATH_BLOBS}/{{id}}");
        let control_limit = self
            .state
            .config
            .max_control_body_bytes
            .saturating_add(1024);
        let pair_limit = identity::MAX_PAIR_REDEEM_BODY_BYTES.saturating_add(1024);
        let mut router = Router::new()
            .route(PATH_HEALTHZ, get(control::handle_healthz))
            .route(PATH_LIVEZ, get(control::handle_livez))
            .route(PATH_READYZ, get(control::handle_readyz))
            .route(PATH_IDENTITY, get(identity::handle_identity))
            .route(
                PATH_PAIR_REDEEM,
                post(identity::handle_pair_redeem).layer(DefaultBodyLimit::max(pair_limit)),
            )
            .route(
                PATH_CONTROL,
                post(control::handle_control).layer(DefaultBodyLimit::max(control_limit)),
            )
            .route(
                PATH_BLOBS,
                post(blobs::handle_upload).layer(DefaultBodyLimit::disable()),
            )
            .route(
                &blob_item_path,
                get(blobs::handle_download).head(blobs::handle_head),
            )
            .route(
                &format!("{blob_item_path}/previews/{{kind}}"),
                get(blobs::previews::handle),
            )
            .route(PATH_DATA, get(data::handle_ws_upgrade))
            .route(PATH_SIGNAL, get(signal::handle_ws_upgrade))
            .route(PATH_EXTENSION, get(extension::handle_ws_upgrade))
            .layer(middleware::from_fn_with_state(
                self.state.clone(),
                attach_machine_id_header,
            ))
            .with_state(self.state.clone());

        if let Some(cors) = build_cors_layer(self.state.config.cors_allowed_origins.as_deref()) {
            router = router.layer(cors);
        }
        router
    }

    /// Binds a TCP listener on `addr` and serves until the shutdown token fires.
    pub async fn bind_and_serve(&self, addr: SocketAddr) -> Result<()> {
        let listener = TcpListener::bind(addr).await?;
        self.serve_listener(listener).await
    }

    /// Serves an already-bound [`TcpListener`] with `TCP_NODELAY` enabled on every socket until
    /// [`GatewayServer::shutdown`] (or the injected [`CancelToken`]) fires.
    pub async fn serve_listener(&self, listener: TcpListener) -> Result<()> {
        let shutdown = self.state.shutdown.clone();
        let router = self.router();
        axum::serve(
            NoDelayListener(listener),
            router.into_make_service_with_connect_info::<PeerSocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            shutdown.cancelled().await;
        })
        .await?;
        Ok(())
    }
}

struct NoDelayListener(TcpListener);

impl Connected<axum::serve::IncomingStream<'_, NoDelayListener>> for PeerSocketAddr {
    fn connect_info(target: axum::serve::IncomingStream<'_, NoDelayListener>) -> Self {
        Self(*target.remote_addr())
    }
}

impl axum::serve::Listener for NoDelayListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    return (stream, addr);
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

async fn attach_machine_id_header(
    State(state): State<ServerState>,
    req: Request,
    next: Next,
) -> Response {
    let mut resp = next.run(req).await;
    if let Some((mid, version)) = state.kernel.gateway().machine_id_and_profile_version() {
        if let Ok(val) = HeaderValue::from_str(mid.as_str()) {
            resp.headers_mut()
                .insert(HeaderName::from_static(HEADER_MACHINE_ID), val);
        }
        if let Ok(val) = HeaderValue::from_str(&version.to_string()) {
            resp.headers_mut()
                .insert(HeaderName::from_static(HEADER_PROFILE_VERSION), val);
        }
    }
    resp
}

fn build_cors_layer(origins: Option<&[String]>) -> Option<CorsLayer> {
    let list = origins?;
    if list.is_empty() {
        return None;
    }
    // Explicit allow-headers (WHATWG Fetch excludes `Authorization` from wildcard `*`) and
    // explicit expose-headers so browser/WebView clients can read identity, rate-limit, and blob metadata.
    let base = CorsLayer::new()
        .allow_methods([Method::GET, Method::HEAD, Method::POST, Method::OPTIONS])
        .allow_headers([
            AUTHORIZATION,
            CONTENT_TYPE,
            RANGE,
            IF_NONE_MATCH,
            HeaderName::from_static(HEADER_BLOB_NAME),
            HeaderName::from_static(HEADER_PRESENTATION_FORMATS),
        ])
        .expose_headers([
            HeaderName::from_static(HEADER_MACHINE_ID),
            HeaderName::from_static(HEADER_PROFILE_VERSION),
            RETRY_AFTER,
            ETAG,
            CONTENT_RANGE,
            ACCEPT_RANGES,
            HeaderName::from_static(HEADER_BLOB_NAME),
            HeaderName::from_static(HEADER_BLOB_PINNED),
            HeaderName::from_static(HEADER_BLOB_PREVIEW_VERSION),
            HeaderName::from_static(HEADER_BLOB_SOURCE),
            HeaderName::from_static(HEADER_BLOB_PREVIEW_SIZE),
        ]);
    if list.iter().any(|o| o.trim() == "*") {
        return Some(base.allow_origin(Any));
    }
    let parsed: Vec<HeaderValue> = list
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin.trim()).ok())
        .collect();
    if parsed.is_empty() {
        None
    } else {
        Some(base.allow_origin(parsed))
    }
}
