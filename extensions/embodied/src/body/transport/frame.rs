// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Zero-Base64 binary media frame codec (`OMBF` v1) for WebSocket Body transports:
//!
//! ```text
//! [0..4]   magic       = b"OMBF"
//! [4]      version     = 1 (u8)
//! [5]      media_kind  = MediaKindByte (u8)
//! [6..8]   header_len  = big-endian u16
//! [8..8+H] header_json = UTF-8 JSON `MediaFrameHeader`
//! [8+H..]  payload     = raw binary media bytes (<= MAX_MEDIA_FRAME_BYTES)
//! ```

use bytes::{BufMut as _, Bytes, BytesMut};
use serde::{Deserialize, Serialize};

use crate::contract::{EmbodiedError, MAX_MEDIA_FRAME_BYTES, Result};

/// Four-byte `OMBF` binary frame magic signature.
pub const OMBF_MAGIC: &[u8; 4] = b"OMBF";
/// Current `OMBF` framing format version.
pub const OMBF_VERSION: u8 = 1;
const OMBF_FIXED_HEADER_LEN: usize = 8;

/// Media payload category byte stored in the `OMBF` fixed header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum MediaKindByte {
    /// Compressed or raw image frame (JPEG, PNG, WebP).
    Image = 1,
    /// Audio clip or PCM/Opus chunk.
    Audio = 2,
    /// 3D point cloud payload.
    PointCloud = 3,
    /// Depth map buffer.
    Depth = 4,
    /// Custom binary sensor payload.
    Custom = 255,
}

impl MediaKindByte {
    /// Parses a wire `u8` byte into a [`MediaKindByte`].
    pub fn from_byte(raw: u8) -> Result<Self> {
        match raw {
            1 => Ok(Self::Image),
            2 => Ok(Self::Audio),
            3 => Ok(Self::PointCloud),
            4 => Ok(Self::Depth),
            255 => Ok(Self::Custom),
            other => Err(EmbodiedError::InvalidArgument(format!(
                "unsupported OMBF media_kind byte {other}"
            ))),
        }
    }
}

/// JSON metadata header embedded inside every `OMBF` binary frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaFrameHeader {
    /// Unique frame correlation ID referenced by `body.perception`, `body.tool_result`, or `body.event`.
    pub frame_id: String,
    /// Body-declared `stream_id` (e.g. `"primary_rgb"`).
    pub stream_id: String,
    /// Perception sequence associated with this frame.
    pub sequence: u64,
    /// Capture timestamp in Unix milliseconds.
    pub timestamp_ms: i64,
    /// MIME type (e.g. `"image/jpeg"`).
    pub mime: String,
    /// Optional image width in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional image height in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Zero-copy decoded `OMBF` binary media frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedMediaFrame {
    /// Media category byte.
    pub media_kind: MediaKindByte,
    /// Parsed frame metadata header.
    pub header: MediaFrameHeader,
    /// Raw binary media bytes.
    pub payload: Bytes,
}

/// Stateless encoder / decoder for `OMBF` v1 binary WebSocket frames.
pub struct MediaFrameCodec;

impl MediaFrameCodec {
    /// Encodes `header`, `media_kind`, and raw `payload` bytes into a single `OMBF` v1 binary frame.
    pub fn encode(
        header: &MediaFrameHeader,
        media_kind: MediaKindByte,
        payload: &[u8],
    ) -> Result<Bytes> {
        if header.frame_id.trim().is_empty() || header.stream_id.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "OMBF header requires non-empty frame_id and stream_id".to_owned(),
            ));
        }
        if payload.len() > MAX_MEDIA_FRAME_BYTES {
            return Err(EmbodiedError::LimitExceeded(format!(
                "OMBF payload ({} bytes) exceeds max limit ({MAX_MEDIA_FRAME_BYTES} bytes)",
                payload.len()
            )));
        }
        let header_json = serde_json::to_vec(header).map_err(|err| {
            EmbodiedError::InvalidArgument(format!("serialize OMBF header: {err}"))
        })?;
        let header_len = u16::try_from(header_json.len()).map_err(|_| {
            EmbodiedError::LimitExceeded(format!(
                "OMBF JSON header ({} bytes) exceeds 65535-byte u16 limit",
                header_json.len()
            ))
        })?;

        let mut buf =
            BytesMut::with_capacity(OMBF_FIXED_HEADER_LEN + header_json.len() + payload.len());
        buf.put_slice(OMBF_MAGIC);
        buf.put_u8(OMBF_VERSION);
        buf.put_u8(media_kind as u8);
        buf.put_u16(header_len);
        buf.put_slice(&header_json);
        buf.put_slice(payload);
        Ok(buf.freeze())
    }

    /// Decodes a raw `OMBF` v1 binary WebSocket frame with zero payload copies.
    pub fn decode(raw: &Bytes) -> Result<DecodedMediaFrame> {
        if raw.len() < OMBF_FIXED_HEADER_LEN {
            return Err(EmbodiedError::InvalidArgument(format!(
                "OMBF frame too short ({} bytes)",
                raw.len()
            )));
        }
        if &raw[..4] != OMBF_MAGIC {
            return Err(EmbodiedError::InvalidArgument(
                "invalid OMBF magic header".to_owned(),
            ));
        }
        let version = raw[4];
        if version != OMBF_VERSION {
            return Err(EmbodiedError::Incompatible(format!(
                "unsupported OMBF version {version} (expected {OMBF_VERSION})"
            )));
        }
        let media_kind = MediaKindByte::from_byte(raw[5])?;
        let header_len = usize::from(u16::from_be_bytes([raw[6], raw[7]]));
        let payload_start = OMBF_FIXED_HEADER_LEN + header_len;
        if payload_start > raw.len() {
            return Err(EmbodiedError::InvalidArgument(format!(
                "OMBF header_len ({header_len}) exceeds frame size ({})",
                raw.len()
            )));
        }
        let payload_len = raw.len() - payload_start;
        if payload_len > MAX_MEDIA_FRAME_BYTES {
            return Err(EmbodiedError::LimitExceeded(format!(
                "OMBF payload ({payload_len} bytes) exceeds max limit ({MAX_MEDIA_FRAME_BYTES} bytes)"
            )));
        }
        let header: MediaFrameHeader =
            serde_json::from_slice(&raw[OMBF_FIXED_HEADER_LEN..payload_start]).map_err(|err| {
                EmbodiedError::InvalidArgument(format!("invalid OMBF JSON header: {err}"))
            })?;
        if header.frame_id.trim().is_empty() || header.stream_id.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "OMBF header missing non-empty frame_id or stream_id".to_owned(),
            ));
        }
        let payload = raw.slice(payload_start..);
        Ok(DecodedMediaFrame {
            media_kind,
            header,
            payload,
        })
    }
}
