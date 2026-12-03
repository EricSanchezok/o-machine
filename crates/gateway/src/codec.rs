// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared extensible [`WireCodec`] framing seam used symmetrically by `gateway::server` and
//! `gateway::client`.
//!
//! Ships with [`JsonCodec`] (`o-machine.v1`, human-readable text frames) and [`GzipJsonCodec`]
//! (`o-machine.v1.gzip`, binary frames guarded against decompression bombs). Future custom
//! compression algorithms or application-layer AEAD encryption plug directly into [`WireCodec`]
//! without changing `crates/proto` or `crates/kernel`.

use std::io::{Read as _, Write as _};

use bytes::Bytes;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{GatewayError, Result};
use crate::protocol::{SUBPROTOCOL_GZIP, SUBPROTOCOL_JSON};

/// Raw WebSocket frame payload produced or consumed by a [`WireCodec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WirePayload {
    /// UTF-8 WebSocket Text frame.
    Text(String),
    /// Raw WebSocket Binary frame (compressed or encrypted).
    Binary(Bytes),
}

impl WirePayload {
    /// Returns the wire byte length of this frame payload.
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
        }
    }

    /// Returns `true` when this payload has zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Extensible transport-layer wire codec seam (compression, binary framing, or AEAD encryption).
pub trait WireCodec: Send + Sync {
    /// Canonical `Sec-WebSocket-Protocol` identifier negotiated during handshake.
    fn subprotocol(&self) -> &'static str;

    /// Transforms canonical UTF-8 JSON bytes into an outbound [`WirePayload`].
    fn encode_bytes(&self, json_bytes: &[u8]) -> Result<WirePayload>;

    /// Recovers canonical UTF-8 JSON bytes from an inbound [`WirePayload`], enforcing
    /// `max_decoded_bytes` to defend against decompression bombs and OOM attacks.
    fn decode_bytes(&self, payload: &WirePayload, max_decoded_bytes: usize) -> Result<Vec<u8>>;
}

/// Built-in wire codec selection negotiated over `Sec-WebSocket-Protocol`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecKind {
    /// Plain UTF-8 JSON text frames (`o-machine.v1`).
    #[default]
    Json,
    /// Gzip-compressed binary JSON frames (`o-machine.v1.gzip`) with decompression-bomb protection.
    GzipJson,
}

impl CodecKind {
    /// Returns the negotiated `Sec-WebSocket-Protocol` token for this codec.
    #[inline]
    pub const fn subprotocol(self) -> &'static str {
        match self {
            Self::Json => SUBPROTOCOL_JSON,
            Self::GzipJson => SUBPROTOCOL_GZIP,
        }
    }

    /// Resolves a `Sec-WebSocket-Protocol` token into a supported [`CodecKind`].
    pub fn from_subprotocol(token: &str) -> Option<Self> {
        match token.trim() {
            SUBPROTOCOL_JSON => Some(Self::Json),
            SUBPROTOCOL_GZIP => Some(Self::GzipJson),
            _ => None,
        }
    }

    /// Encodes a serializable wire frame enforcing `max_wire_bytes`.
    pub fn encode_frame<T: Serialize>(
        self,
        frame: &T,
        max_wire_bytes: usize,
    ) -> Result<WirePayload> {
        match self {
            Self::Json => encode_with(&JsonCodec, frame, max_wire_bytes),
            Self::GzipJson => encode_with(&GzipJsonCodec, frame, max_wire_bytes),
        }
    }

    /// Decodes a wire frame enforcing `max_decoded_bytes`.
    pub fn decode_frame<T: DeserializeOwned>(
        self,
        payload: &WirePayload,
        max_decoded_bytes: usize,
    ) -> Result<T> {
        match self {
            Self::Json => decode_with(&JsonCodec, payload, max_decoded_bytes),
            Self::GzipJson => decode_with(&GzipJsonCodec, payload, max_decoded_bytes),
        }
    }
}

/// Plain UTF-8 JSON text codec (`o-machine.v1`).
#[derive(Debug, Default, Clone, Copy)]
pub struct JsonCodec;

impl WireCodec for JsonCodec {
    fn subprotocol(&self) -> &'static str {
        SUBPROTOCOL_JSON
    }

    fn encode_bytes(&self, json_bytes: &[u8]) -> Result<WirePayload> {
        let text = String::from_utf8(json_bytes.to_vec())
            .map_err(|err| GatewayError::Codec(format!("non-UTF-8 JSON payload: {err}")))?;
        Ok(WirePayload::Text(text))
    }

    fn decode_bytes(&self, payload: &WirePayload, max_decoded_bytes: usize) -> Result<Vec<u8>> {
        let raw = match payload {
            WirePayload::Text(text) => text.as_bytes(),
            WirePayload::Binary(bytes) => bytes.as_ref(),
        };
        if raw.len() > max_decoded_bytes {
            return Err(GatewayError::FrameTooLarge {
                max_bytes: max_decoded_bytes,
            });
        }
        Ok(raw.to_vec())
    }
}

/// Gzip-compressed binary JSON codec (`o-machine.v1.gzip`) with bounded decompression protection.
#[derive(Debug, Default, Clone, Copy)]
pub struct GzipJsonCodec;

impl WireCodec for GzipJsonCodec {
    fn subprotocol(&self) -> &'static str {
        SUBPROTOCOL_GZIP
    }

    fn encode_bytes(&self, json_bytes: &[u8]) -> Result<WirePayload> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(json_bytes)
            .map_err(|err| GatewayError::Codec(format!("gzip compress write failed: {err}")))?;
        let compressed = encoder
            .finish()
            .map_err(|err| GatewayError::Codec(format!("gzip compress finish failed: {err}")))?;
        Ok(WirePayload::Binary(Bytes::from(compressed)))
    }

    fn decode_bytes(&self, payload: &WirePayload, max_decoded_bytes: usize) -> Result<Vec<u8>> {
        let raw = match payload {
            WirePayload::Binary(bytes) => bytes.as_ref(),
            WirePayload::Text(text) => {
                // Gracefully accept plain JSON text frames if a peer falls back to text.
                let bytes = text.as_bytes();
                if bytes.len() > max_decoded_bytes {
                    return Err(GatewayError::FrameTooLarge {
                        max_bytes: max_decoded_bytes,
                    });
                }
                return Ok(bytes.to_vec());
            }
        };

        let limit_plus_one = u64::try_from(max_decoded_bytes)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let mut limited = GzDecoder::new(raw).take(limit_plus_one);
        let mut out = Vec::new();
        limited
            .read_to_end(&mut out)
            .map_err(|err| GatewayError::Codec(format!("gzip decompress failed: {err}")))?;
        if out.len() > max_decoded_bytes {
            return Err(GatewayError::FrameTooLarge {
                max_bytes: max_decoded_bytes,
            });
        }
        Ok(out)
    }
}

/// Serializes `frame` to JSON and encodes it using `codec`, enforcing `max_wire_bytes`.
pub fn encode_with<C: WireCodec + ?Sized, T: Serialize>(
    codec: &C,
    frame: &T,
    max_wire_bytes: usize,
) -> Result<WirePayload> {
    let json_bytes = serde_json::to_vec(frame)
        .map_err(|err| GatewayError::Codec(format!("serialize frame failed: {err}")))?;
    let payload = codec.encode_bytes(&json_bytes)?;
    if payload.len() > max_wire_bytes {
        return Err(GatewayError::FrameTooLarge {
            max_bytes: max_wire_bytes,
        });
    }
    Ok(payload)
}

/// Decodes `payload` using `codec` and deserializes into `T`, enforcing `max_decoded_bytes`.
pub fn decode_with<C: WireCodec + ?Sized, T: DeserializeOwned>(
    codec: &C,
    payload: &WirePayload,
    max_decoded_bytes: usize,
) -> Result<T> {
    let json_bytes = codec.decode_bytes(payload, max_decoded_bytes)?;
    serde_json::from_slice(&json_bytes)
        .map_err(|err| GatewayError::Codec(format!("deserialize frame failed: {err}")))
}
