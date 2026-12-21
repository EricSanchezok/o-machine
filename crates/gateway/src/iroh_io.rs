// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Iroh QUIC bidirectional stream I/O adapter and endpoint/relay address helpers used
//! symmetrically by [`crate::server`] and [`crate::client`].

use std::io;
use std::pin::Pin;
use std::str::FromStr as _;
use std::task::{Context, Poll};

use proto::{IrohEndpointUri, IrohRelayMode};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::error::{GatewayError, Result};

/// Bidirectional [`AsyncRead`] + [`AsyncWrite`] stream combining an Iroh QUIC
/// [`iroh::endpoint::SendStream`] and [`iroh::endpoint::RecvStream`].
pub(crate) struct IrohBiStream {
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    #[cfg(feature = "iroh-server")]
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl IrohBiStream {
    #[cfg(feature = "iroh-server")]
    pub(crate) fn accepted(
        send: iroh::endpoint::SendStream,
        recv: iroh::endpoint::RecvStream,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Self {
        Self {
            send,
            recv,
            _permit: Some(permit),
        }
    }

    #[cfg(feature = "iroh-client")]
    pub(crate) const fn new(
        send: iroh::endpoint::SendStream,
        recv: iroh::endpoint::RecvStream,
    ) -> Self {
        Self {
            send,
            recv,
            #[cfg(feature = "iroh-server")]
            _permit: None,
        }
    }
}

impl AsyncRead for IrohBiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for IrohBiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        <iroh::endpoint::SendStream as AsyncWrite>::poll_write(Pin::new(&mut self.send), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        <iroh::endpoint::SendStream as AsyncWrite>::poll_flush(Pin::new(&mut self.send), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        <iroh::endpoint::SendStream as AsyncWrite>::poll_shutdown(Pin::new(&mut self.send), cx)
    }
}

/// Converts O-Machine's [`IrohRelayMode`] and optional custom relay URLs into an [`iroh::RelayMode`].
pub fn build_iroh_relay_mode(
    mode: IrohRelayMode,
    relay_urls: &[String],
) -> Result<iroh::RelayMode> {
    let urls = mode
        .normalize_urls(relay_urls)
        .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
    match mode {
        IrohRelayMode::Disabled => Ok(iroh::RelayMode::Disabled),
        IrohRelayMode::Default => Ok(iroh::RelayMode::Default),
        IrohRelayMode::Custom => {
            let mut parsed = Vec::with_capacity(urls.len());
            for normalized in urls {
                let relay_url = iroh::RelayUrl::from_str(&normalized).map_err(|err| {
                    GatewayError::InvalidArgument(format!(
                        "invalid Iroh relay URL '{normalized}': {err}"
                    ))
                })?;
                parsed.push(relay_url);
            }
            Ok(iroh::RelayMode::custom(parsed))
        }
    }
}

/// Converts a validated [`IrohEndpointUri`] into an [`iroh::EndpointAddr`] carrying its `EndpointId`
/// and any embedded relay hints.
pub(crate) fn parse_iroh_endpoint_addr(uri: &IrohEndpointUri) -> Result<iroh::EndpointAddr> {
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

/// Formats a canonical `iroh://<endpoint_id>[?relay=...]` URI from an [`iroh::EndpointId`] and
/// optional relay hint URLs.
pub fn format_iroh_endpoint_uri(
    endpoint_id: &iroh::EndpointId,
    relay_urls: &[String],
) -> Result<String> {
    let id_str = endpoint_id.to_string();
    let uri = IrohEndpointUri::new(&id_str, relay_urls.to_vec())
        .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
    Ok(uri.to_canonical_string())
}

/// Formats a canonical `iroh://<endpoint_id>[?relay=...]` URI directly from a live
/// [`iroh::EndpointAddr`].
pub fn format_iroh_endpoint_uri_from_addr(addr: &iroh::EndpointAddr) -> Result<String> {
    let relays: Vec<String> = addr.relay_urls().map(ToString::to_string).collect();
    format_iroh_endpoint_uri(&addr.id, &relays)
}
