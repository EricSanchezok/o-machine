// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Server-side Iroh QUIC transport listener bridging accepted bidirectional streams directly into
//! [`GatewayServer::router`] over HTTP/1.1 with RFC 6455 WebSocket upgrades.

use std::convert::Infallible;
use std::future::IntoFuture as _;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::Request;
use axum::response::Response;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use proto::IROH_ALPN;
use proto::cancel::CancelToken;
use sha2::{Digest as _, Sha256};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tower_service::Service;

use super::{GatewayServer, PeerSocketAddr};
use crate::error::Result;
use crate::iroh_io::IrohBiStream;

const DEFAULT_MAX_IROH_CONNECTIONS: usize = 512;
const DEFAULT_MAX_STREAMS_PER_IROH_CONN: u32 = 64;
const IROH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const IROH_STREAM_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const IROH_PEER_ULA_PREFIX: [u8; 4] = [0xfd, 0x6f, 0x6d, 0x69];
const IROH_PEER_IP_DOMAIN: &[u8] = b"omachine:iroh:peer:";

impl GatewayServer {
    /// Accepts incoming Iroh QUIC connections on `endpoint` and feeds every bidirectional stream
    /// into the standard three-plane HTTP/1.1 + WebSocket `axum::Router` until graceful shutdown.
    pub async fn serve_iroh(&self, endpoint: iroh::Endpoint) -> Result<()> {
        let router = self.router();
        let shutdown = self.state.shutdown.clone();
        let mut connections = JoinSet::new();

        loop {
            let incoming = tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                _ = connections.join_next(), if !connections.is_empty() => continue,
                incoming = endpoint.accept() => match incoming {
                    Some(incoming) => incoming,
                    None => break,
                },
            };
            if connections.len() >= DEFAULT_MAX_IROH_CONNECTIONS {
                tracing::warn!(
                    max_connections = DEFAULT_MAX_IROH_CONNECTIONS,
                    "rejecting incoming Iroh QUIC connection: concurrency limit reached"
                );
                incoming.refuse();
                continue;
            }
            connections.spawn(serve_iroh_connection(
                incoming,
                router.clone(),
                shutdown.clone(),
            ));
        }

        while connections.join_next().await.is_some() {}
        endpoint.close().await;
        Ok(())
    }
}

async fn serve_iroh_connection(
    incoming: iroh::endpoint::Incoming,
    router: Router,
    shutdown: CancelToken,
) {
    let conn = match tokio::time::timeout(
        IROH_HANDSHAKE_TIMEOUT,
        shutdown.run_until_cancelled(incoming.into_future()),
    )
    .await
    {
        Ok(Some(Ok(conn))) => conn,
        Ok(Some(Err(err))) => {
            tracing::debug!(error = %err, "incoming Iroh QUIC handshake failed");
            return;
        }
        Ok(None) => return,
        Err(_) => {
            tracing::debug!("incoming Iroh QUIC handshake timed out");
            return;
        }
    };

    if conn.alpn() != IROH_ALPN {
        tracing::warn!(
            alpn = %String::from_utf8_lossy(conn.alpn()),
            "closing Iroh QUIC connection with unsupported ALPN"
        );
        conn.close(1_u32.into(), b"unsupported alpn");
        return;
    }

    let remote_id = conn.remote_id();
    let peer_addr = PeerSocketAddr(SocketAddr::new(peer_ip_for_endpoint_id(&remote_id), 0));
    let stream_permits = Arc::new(Semaphore::new(DEFAULT_MAX_STREAMS_PER_IROH_CONN as usize));

    tracing::debug!(peer = %remote_id, "accepted Iroh QUIC connection");

    let mut streams = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            _ = streams.join_next(), if !streams.is_empty() => continue,
            stream = conn.accept_bi() => stream,
        };
        let (send, recv) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                tracing::debug!(peer = %remote_id, error = %err, "Iroh QUIC connection ended");
                break;
            }
        };
        let Some(Ok(stream_permit)) = shutdown
            .run_until_cancelled(Arc::clone(&stream_permits).acquire_owned())
            .await
        else {
            break;
        };

        let stream = IrohBiStream::accepted(send, recv, stream_permit);
        streams.spawn(serve_iroh_http_stream(
            stream,
            router.clone(),
            peer_addr,
            shutdown.clone(),
        ));
    }

    // Upgraded sockets outlive Hyper's HTTP task. Their stream permits follow the I/O.
    if shutdown.is_cancelled() {
        let _ = tokio::time::timeout(IROH_STREAM_SHUTDOWN_GRACE, async {
            while streams.join_next().await.is_some() {}
            let _drained = stream_permits
                .acquire_many(DEFAULT_MAX_STREAMS_PER_IROH_CONN)
                .await;
        })
        .await;
        conn.close(0_u32.into(), b"server shutting down");
    }
}

async fn serve_iroh_http_stream(
    stream: IrohBiStream,
    router: Router,
    peer_addr: PeerSocketAddr,
    shutdown: CancelToken,
) {
    let io = TokioIo::new(stream);
    let service = TowerToHyperService::new(IrohPeerService {
        inner: router,
        peer: peer_addr,
    });
    let http_conn = http1::Builder::new()
        .keep_alive(true)
        .serve_connection(io, service)
        .with_upgrades();
    tokio::pin!(http_conn);

    tokio::select! {
        res = &mut http_conn => {
            if let Err(err) = res {
                tracing::debug!(error = %err, "Iroh HTTP/1.1 stream terminated");
            }
        }
        () = shutdown.cancelled() => {
            http_conn.as_mut().graceful_shutdown();
            let _ = http_conn.await;
        }
    }
}

/// Derives a deterministic, unforgeable RFC 4193 IPv6 ULA (`fd6f:6d69::/32`) per Iroh peer with 32 bits
/// of SHA-256 entropy inside the `/64` rate-limit bucket prefix so existing IP-keyed gateway rate
/// limiters isolate each peer independently without trusting `X-Forwarded-For`.
fn peer_ip_for_endpoint_id(endpoint_id: &iroh::EndpointId) -> IpAddr {
    let mut hasher = Sha256::new();
    hasher.update(IROH_PEER_IP_DOMAIN);
    hasher.update(endpoint_id.as_bytes());
    let digest = hasher.finalize();

    let mut octets = [0_u8; 16];
    octets[..4].copy_from_slice(&IROH_PEER_ULA_PREFIX);
    octets[4..].copy_from_slice(&digest[..12]);
    IpAddr::V6(Ipv6Addr::from(octets))
}

#[derive(Clone)]
struct IrohPeerService {
    inner: Router,
    peer: PeerSocketAddr,
}

impl Service<Request<hyper::body::Incoming>> for IrohPeerService {
    type Response = Response;
    type Error = Infallible;
    type Future = axum::routing::future::RouteFuture<Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        <Router as Service<Request<Body>>>::poll_ready(&mut self.inner, cx)
    }

    fn call(&mut self, req: Request<hyper::body::Incoming>) -> Self::Future {
        let mut req = req.map(Body::new);
        // TCP proxy trust never applies to an authenticated QUIC peer.
        req.headers_mut().remove("x-forwarded-for");
        req.extensions_mut().insert(ConnectInfo(self.peer));
        <Router as Service<Request<Body>>>::call(&mut self.inner, req)
    }
}
