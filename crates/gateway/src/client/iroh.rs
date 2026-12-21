// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lazy pooled client-side Iroh QUIC dialer executing HTTP/1.1 requests and opening bidirectional
//! streams for WebSocket upgrades over `iroh://` endpoints.

use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use http::header::{CONNECTION, CONTENT_LENGTH, HOST};
use http::{HeaderValue, Request};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use iroh::address_lookup::{DnsAddressLookup, PkarrResolver};
use iroh::endpoint::presets;
use proto::{ConnectionTransport, IROH_ALPN, IrohEndpointUri, IrohRelayMode};
use tokio::sync::OnceCell;

use super::transport::{
    HttpRequestBody, HttpRequestSpec, HttpResponseData, UPLOAD_PROGRESS_CHUNK_BYTES,
};
use crate::error::{GatewayError, Result};
use crate::iroh_io::{IrohBiStream, build_iroh_relay_mode, parse_iroh_endpoint_addr};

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
                builder.bind().await.map_err(|err| GatewayError::Http {
                    status: 0,
                    message: format!("bind Iroh client endpoint failed: {err}"),
                })
            })
            .await
    }

    async fn get_or_connect(
        &self,
        uri: &IrohEndpointUri,
        connect_timeout: Duration,
    ) -> Result<iroh::endpoint::Connection> {
        let addr = parse_iroh_endpoint_addr(uri)?;
        let peer_id = addr.id;

        if let Some(existing) = self.cached_live_connection(&peer_id) {
            return Ok(existing);
        }

        let endpoint = self.ensure_endpoint().await?;
        let conn = match tokio::time::timeout(connect_timeout, endpoint.connect(addr, IROH_ALPN))
            .await
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                return Err(GatewayError::Http {
                    status: 0,
                    message: format!("Iroh QUIC connect to '{}' failed: {err}", uri.endpoint_id),
                });
            }
            Err(_) => {
                return Err(GatewayError::Timeout(format!(
                    "Iroh QUIC connect to '{}' timed out",
                    uri.endpoint_id
                )));
            }
        };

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

    fn evict_connection(&self, peer_id: &iroh::EndpointId) {
        let mut guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(peer_id);
    }

    pub(super) async fn open_bi_stream(
        &self,
        uri: &IrohEndpointUri,
        connect_timeout: Duration,
    ) -> Result<IrohBiStream> {
        let conn = self.get_or_connect(uri, connect_timeout).await?;
        if let Ok((send, recv)) = conn.open_bi().await {
            Ok(IrohBiStream::new(send, recv))
        } else {
            let peer_id = conn.remote_id();
            self.evict_connection(&peer_id);
            let fresh = self.get_or_connect(uri, connect_timeout).await?;
            let (send, recv) = fresh.open_bi().await.map_err(|err| GatewayError::Http {
                status: 0,
                message: format!("open Iroh QUIC stream failed: {err}"),
            })?;
            Ok(IrohBiStream::new(send, recv))
        }
    }

    pub(super) async fn send_http(
        &self,
        uri: &IrohEndpointUri,
        spec: HttpRequestSpec,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<HttpResponseData> {
        let stream = self.open_bi_stream(uri, connect_timeout).await?;
        let (mut sender, conn) =
            match tokio::time::timeout(connect_timeout, http1::handshake(TokioIo::new(stream)))
                .await
            {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => {
                    return Err(GatewayError::Http {
                        status: 0,
                        message: format!("Iroh HTTP/1.1 handshake failed: {err}"),
                    });
                }
                Err(_) => {
                    return Err(GatewayError::Timeout(
                        "Iroh HTTP/1.1 handshake timed out".to_owned(),
                    ));
                }
            };
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let http_req = build_hyper_request(spec)?;
        let resp = match tokio::time::timeout(request_timeout, async {
            let resp = sender
                .send_request(http_req)
                .await
                .map_err(|err| GatewayError::Http {
                    status: 0,
                    message: format!("Iroh HTTP request failed: {err}"),
                })?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = resp
                .into_body()
                .collect()
                .await
                .map_err(|err| GatewayError::Http {
                    status: 0,
                    message: format!("read Iroh HTTP response body failed: {err}"),
                })?
                .to_bytes();
            Ok::<HttpResponseData, GatewayError>(HttpResponseData {
                status,
                headers,
                body,
            })
        })
        .await
        {
            Ok(result) => result?,
            Err(_) => {
                return Err(GatewayError::Timeout(
                    "Iroh HTTP request timed out".to_owned(),
                ));
            }
        };
        Ok(resp)
    }

    pub(super) fn active_path_kind(&self, uri: &IrohEndpointUri) -> ConnectionTransport {
        let Ok(addr) = parse_iroh_endpoint_addr(uri) else {
            return ConnectionTransport::IrohRelayed;
        };
        let Some(conn) = self.cached_live_connection(&addr.id) else {
            return ConnectionTransport::IrohRelayed;
        };
        let paths = conn.paths();
        if let Some(selected) = paths.iter().find(iroh::endpoint::Path::is_selected) {
            if selected.is_ip() {
                return ConnectionTransport::IrohDirect;
            }
            if selected.is_relay() {
                return ConnectionTransport::IrohRelayed;
            }
        }
        if paths.iter().any(|p| p.is_ip()) {
            ConnectionTransport::IrohDirect
        } else {
            ConnectionTransport::IrohRelayed
        }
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
            let total = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            on_progress(0, total);
            if !spec.headers.contains_key(CONTENT_LENGTH) {
                builder = builder.header(CONTENT_LENGTH, total.to_string());
            }
            if bytes.is_empty() {
                Full::new(bytes).boxed()
            } else {
                let chunks = stream::unfold(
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
                        Some((
                            Ok::<Frame<Bytes>, Infallible>(Frame::data(chunk)),
                            (buf, end, total_bytes, cb),
                        ))
                    },
                );
                let pinned: Pin<
                    Box<
                        dyn futures_util::Stream<
                                Item = std::result::Result<Frame<Bytes>, Infallible>,
                            > + Send
                            + Sync,
                    >,
                > = Box::pin(chunks);
                StreamBody::new(pinned).boxed()
            }
        }
    };

    builder.body(body).map_err(|err| {
        GatewayError::InvalidArgument(format!("build Iroh HTTP request failed: {err}"))
    })
}
