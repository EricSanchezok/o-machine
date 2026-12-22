// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lazy pooled client-side Iroh QUIC dialer executing HTTP/1.1 requests and opening bidirectional
//! streams for WebSocket upgrades over `iroh://` endpoints.

use std::collections::HashMap;
use std::convert::Infallible;
use std::str::FromStr as _;
use std::sync::Mutex;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::{FutureExt as _, TryStreamExt as _};
use http::header::{CONNECTION, CONTENT_LENGTH, HOST};
use http::{HeaderValue, Request};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use iroh::address_lookup::{DnsAddressLookup, PkarrResolver};
use iroh::endpoint::presets;
use proto::{ConnectionTransport, IROH_ALPN, IrohEndpointUri, IrohRelayMode};
use tokio::sync::OnceCell;
use tokio::time::{Instant, timeout_at};

use super::transport::{
    HttpRequestBody, HttpRequestSpec, HttpResponseData, check_response_content_length,
    upload_chunks,
};
use crate::error::{GatewayError, Result};
use crate::iroh_io::{IrohBiStream, build_iroh_relay_mode};

/// Converts a validated [`IrohEndpointUri`] into an [`iroh::EndpointAddr`] carrying its `EndpointId`
/// and any embedded relay hints.
fn parse_iroh_endpoint_addr(uri: &IrohEndpointUri) -> Result<iroh::EndpointAddr> {
    let endpoint_id = iroh::EndpointId::from_str(&uri.endpoint_id).map_err(|err| {
        GatewayError::InvalidArgument(format!(
            "invalid Iroh endpoint ID '{}': {err}",
            uri.endpoint_id
        ))
    })?;
    let mut addr = iroh::EndpointAddr::new(endpoint_id);
    for relay in &uri.relay_urls {
        let relay_url = iroh::RelayUrl::from_str(relay).map_err(|err| {
            GatewayError::InvalidArgument(format!("invalid Iroh relay URL '{relay}': {err}"))
        })?;
        addr = addr.with_relay_url(relay_url);
    }
    Ok(addr)
}

pub(super) struct IrohClientDialer {
    relay_mode: IrohRelayMode,
    relay_urls: Vec<String>,
    endpoint: OnceCell<iroh::Endpoint>,
    connections: Mutex<HashMap<iroh::EndpointId, iroh::endpoint::Connection>>,
}

impl IrohClientDialer {
    pub(super) fn new(relay_mode: IrohRelayMode, relay_urls: Vec<String>) -> Self {
        Self {
            relay_mode,
            relay_urls,
            endpoint: OnceCell::new(),
            connections: Mutex::new(HashMap::new()),
        }
    }

    async fn ensure_endpoint(&self) -> Result<&iroh::Endpoint> {
        self.endpoint
            .get_or_try_init(|| async {
                let relay_mode = build_iroh_relay_mode(self.relay_mode, &self.relay_urls)?;
                let mut builder = iroh::Endpoint::builder(presets::Minimal).relay_mode(relay_mode);
                // In default relay mode, attach read-only address resolution (never a publisher!)
                // so bare `iroh://<endpoint_id>` URIs published by `publish_discovery = true`
                // servers still resolve while keeping client identity unpublished.
                if self.relay_mode == IrohRelayMode::Default {
                    builder = builder
                        .address_lookup(PkarrResolver::n0_dns())
                        .address_lookup(DnsAddressLookup::n0_dns());
                }
                // Erase the bind future here so Linux netlink types stay out of downstream
                // Send checks. Only lazy endpoint initialization pays for this allocation.
                builder.bind().boxed().await.map_err(|err| {
                    GatewayError::Connect(format!("bind Iroh client endpoint failed: {err}"))
                })
            })
            .await
    }

    async fn get_or_connect(&self, uri: &IrohEndpointUri) -> Result<iroh::endpoint::Connection> {
        let addr = parse_iroh_endpoint_addr(uri)?;
        let peer_id = addr.id;

        if let Some(existing) = self.cached_live_connection(&peer_id) {
            return Ok(existing);
        }

        let endpoint = self.ensure_endpoint().await?;
        let conn = endpoint.connect(addr, IROH_ALPN).await.map_err(|err| {
            GatewayError::Connect(format!(
                "Iroh QUIC connect to '{}' failed: {err}",
                uri.endpoint_id
            ))
        })?;

        let mut guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(peer_id, conn.clone());
        Ok(conn)
    }

    fn cached_live_connection(
        &self,
        peer_id: &iroh::EndpointId,
    ) -> Option<iroh::endpoint::Connection> {
        let mut guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(conn) = guard.get(peer_id) {
            if conn.close_reason().is_none() {
                return Some(conn.clone());
            }
            guard.remove(peer_id);
        }
        None
    }

    pub(super) async fn open_bi_stream(
        &self,
        uri: &IrohEndpointUri,
    ) -> Result<(IrohBiStream, iroh::endpoint::Connection)> {
        let mut connection = self.get_or_connect(uri).await?;
        let (send, recv) = if let Ok(pair) = connection.open_bi().await {
            pair
        } else {
            // Only evict a closed connection. A concurrent dial may already have replaced it.
            connection = self.get_or_connect(uri).await?;
            connection.open_bi().await.map_err(|err| {
                GatewayError::Connect(format!("open Iroh QUIC stream failed: {err}"))
            })?
        };
        Ok((IrohBiStream::new(send, recv), connection))
    }

    pub(super) async fn send_http(
        &self,
        uri: &IrohEndpointUri,
        spec: HttpRequestSpec,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<HttpResponseData> {
        let start = Instant::now();
        let deadline = start + request_timeout;
        let setup = async {
            let (stream, _) = self.open_bi_stream(uri).await?;
            http1::handshake(TokioIo::new(stream)).await.map_err(|err| {
                GatewayError::Connect(format!("Iroh HTTP/1.1 handshake failed: {err}"))
            })
        };
        let (mut sender, conn) = timeout_at(deadline.min(start + connect_timeout), setup)
            .await
            .map_err(|_| {
                GatewayError::Connect("Iroh HTTP connection setup timed out".to_owned())
            })??;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let max_response_bytes = spec.max_response_bytes;
        let http_req = build_hyper_request(spec)?;
        timeout_at(deadline, async {
            let resp = sender
                .send_request(http_req)
                .await
                .map_err(|err| GatewayError::Http {
                    status: 0,
                    message: format!("Iroh HTTP request failed: {err}"),
                })?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = match max_response_bytes {
                None => resp
                    .into_body()
                    .collect()
                    .await
                    .map_err(|err| GatewayError::Http {
                        status: 0,
                        message: format!("read Iroh HTTP response body failed: {err}"),
                    })?
                    .to_bytes(),
                Some(max_bytes) => {
                    check_response_content_length(&headers, max_bytes)?;
                    let mut incoming = resp.into_body();
                    let mut buf = BytesMut::new();
                    while let Some(frame) = incoming.frame().await {
                        let frame = frame.map_err(|err| GatewayError::Http {
                            status: 0,
                            message: format!("read Iroh HTTP response body failed: {err}"),
                        })?;
                        if let Ok(chunk) = frame.into_data() {
                            if chunk.len() > max_bytes.saturating_sub(buf.len()) {
                                return Err(GatewayError::PayloadTooLarge { max_bytes });
                            }
                            buf.extend_from_slice(&chunk);
                        }
                    }
                    buf.freeze()
                }
            };
            Ok::<HttpResponseData, GatewayError>(HttpResponseData {
                status,
                headers,
                body,
            })
        })
        .await
        .map_err(|_| GatewayError::Timeout("Iroh HTTP request timed out".to_owned()))?
    }

    pub(super) fn active_path_kind(&self, uri: &IrohEndpointUri) -> Option<ConnectionTransport> {
        let addr = parse_iroh_endpoint_addr(uri).ok()?;
        selected_path(&self.cached_live_connection(&addr.id)?)
    }
}

pub(super) fn selected_path(
    connection: &iroh::endpoint::Connection,
) -> Option<ConnectionTransport> {
    if connection.close_reason().is_some() {
        return None;
    }
    let paths = connection.paths();
    let selected = paths.iter().find(iroh::endpoint::Path::is_selected)?;
    if selected.is_ip() {
        Some(ConnectionTransport::IrohDirect)
    } else if selected.is_relay() {
        Some(ConnectionTransport::IrohRelayed)
    } else {
        None
    }
}

type OutgoingBody = BoxBody<Bytes, Infallible>;

fn build_hyper_request(spec: HttpRequestSpec) -> Result<Request<OutgoingBody>> {
    let mut builder = Request::builder()
        .method(spec.method)
        .uri(spec.path_and_query)
        .header(HOST, HeaderValue::from_static("iroh.invalid"))
        .header(CONNECTION, HeaderValue::from_static("close"));

    for (name, value) in &spec.headers {
        builder = builder.header(name, value);
    }

    let body: OutgoingBody = match spec.body {
        HttpRequestBody::Empty => Full::new(Bytes::new()).boxed(),
        HttpRequestBody::Bytes(raw) => {
            if !spec.headers.contains_key(CONTENT_LENGTH) {
                builder = builder.header(CONTENT_LENGTH, raw.len().to_string());
            }
            Full::new(raw).boxed()
        }
        HttpRequestBody::BytesWithProgress { bytes, on_progress } => {
            if !spec.headers.contains_key(CONTENT_LENGTH) {
                builder = builder.header(CONTENT_LENGTH, bytes.len());
            }
            let frames = upload_chunks(bytes, on_progress).map_ok(Frame::data);
            BodyExt::boxed(StreamBody::new(frames))
        }
    };

    builder.body(body).map_err(|err| {
        GatewayError::InvalidArgument(format!("build Iroh HTTP request failed: {err}"))
    })
}
