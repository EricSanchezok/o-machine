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
mod observe;
mod ws;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderName, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use kernel::{CancelToken, Kernel};
use tokio::net::{TcpListener, TcpStream};
use tower_http::cors::{Any, CorsLayer};

use crate::error::Result;
use crate::protocol::{
    HEADER_MACHINE_ID, PATH_BLOBS, PATH_CONTROL, PATH_DATA, PATH_EXTENSION, PATH_HEALTHZ,
    PATH_IDENTITY, PATH_OBSERVE, PATH_PAIR_REDEEM,
};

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
pub const DEFAULT_MAX_BLOB_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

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
    /// Optional explicit CORS allowed origins (`None` disables permissive wildcard CORS; `Some(vec!["*"])` allows all).
    pub cors_allowed_origins: Option<Vec<String>>,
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
            cors_allowed_origins: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct ServerState {
    pub(super) kernel: Arc<Kernel>,
    pub(super) config: Arc<ServerConfig>,
    pub(super) shutdown: CancelToken,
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
        Self {
            state: ServerState {
                kernel,
                config: Arc::new(config),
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
        let blob_limit = self.state.config.max_blob_upload_bytes.saturating_add(1024);
        let pair_limit = identity::MAX_PAIR_REDEEM_BODY_BYTES.saturating_add(1024);
        let mut router = Router::new()
            .route(PATH_HEALTHZ, get(control::handle_healthz))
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
                post(blobs::handle_upload).layer(DefaultBodyLimit::max(blob_limit)),
            )
            .route(
                &blob_item_path,
                get(blobs::handle_download).head(blobs::handle_head),
            )
            .route(PATH_DATA, get(data::handle_ws_upgrade))
            .route(PATH_OBSERVE, get(observe::handle_ws_upgrade))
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
        axum::serve(NoDelayListener(listener), router)
            .with_graceful_shutdown(async move {
                shutdown.cancelled().await;
            })
            .await?;
        Ok(())
    }
}

struct NoDelayListener(TcpListener);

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
    if let Some(mid) = state.kernel.gateway().machine_id()
        && let Ok(val) = HeaderValue::from_str(mid.as_str())
    {
        resp.headers_mut()
            .insert(HeaderName::from_static(HEADER_MACHINE_ID), val);
    }
    resp
}

fn build_cors_layer(origins: Option<&[String]>) -> Option<CorsLayer> {
    let list = origins?;
    if list.is_empty() {
        return None;
    }
    let base = CorsLayer::new()
        .allow_methods([Method::GET, Method::HEAD, Method::POST, Method::OPTIONS])
        .allow_headers(Any)
        .expose_headers([HeaderName::from_static(HEADER_MACHINE_ID)]);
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
