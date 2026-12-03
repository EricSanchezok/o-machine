// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multimodal [`Part::Blob`] materialization against [`BlobStore`] with protocol capability checks,
//! byte-size safety ceilings, Base64 encoding, and graceful text-placeholder degradation.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use kernel::KernelError;
use kernel::oracle::ModelSpec;
use kernel::store::BlobStore;
use proto::event::Part;
use proto::{BlobId, Bytes};

use crate::config::WireProtocol;

/// Protocol-ready content segment produced by [`materialize_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedPart {
    /// Plain or degraded UTF-8 text segment.
    Text(String),
    /// Inlined binary asset validated against both `ModelSpec::supported_mimes` and protocol limits.
    Binary {
        /// Normalized MIME essence (e.g. `"image/png"`, `"application/pdf"`).
        mime: String,
        /// Optional original filename.
        name: Option<String>,
        /// Raw bytes ready for protocol-specific Base64 encoding.
        bytes: Bytes,
    },
}

/// Encodes raw binary bytes using standard Base64 without line breaks.
#[inline]
pub fn encode_base64(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

/// Returns `true` when `protocol` natively accepts inline binary payloads of `mime`.
pub fn protocol_supports_inline_mime(protocol: WireProtocol, mime: &str) -> bool {
    let essence = mime_essence(mime);
    match protocol {
        WireProtocol::OpenAiChat => {
            matches!(
                essence,
                "image/png"
                    | "image/jpeg"
                    | "image/webp"
                    | "image/gif"
                    | "application/pdf"
                    | "audio/wav"
                    | "audio/mp3"
                    | "audio/mpeg"
            )
        }
        WireProtocol::OpenAiResponses => {
            matches!(
                essence,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "application/pdf"
            )
        }
        WireProtocol::Anthropic => {
            matches!(
                essence,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "application/pdf"
            )
        }
        WireProtocol::Gemini => {
            essence.starts_with("image/")
                || essence.starts_with("audio/")
                || essence.starts_with("video/")
                || essence == "application/pdf"
        }
    }
}

/// Materializes `parts` into protocol-ready [`ResolvedPart`]s.
///
/// - `Part::Text` passes through verbatim.
/// - `Part::Data` serializes cleanly into structured JSON text.
/// - `Part::Blob` checks `model_spec.supports_mime`, [`protocol_supports_inline_mime`], and
///   `max_inline_blob_bytes` via `blobs.head()` before loading bytes. Unsupported, oversized,
///   or expired (`BlobNotFound`) assets degrade cleanly to informative text placeholders.
pub async fn materialize_parts(
    parts: &[Part],
    blobs: &dyn BlobStore,
    model_spec: &ModelSpec,
    protocol: WireProtocol,
    max_inline_blob_bytes: usize,
) -> kernel::Result<Vec<ResolvedPart>> {
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            Part::Text { text } => out.push(ResolvedPart::Text(text.clone())),
            Part::Data { kind, payload } => {
                let rendered = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
                out.push(ResolvedPart::Text(format!("[data:{kind}] {rendered}")));
            }
            Part::Blob { id, mime, name } => {
                out.push(
                    resolve_blob_part(
                        id,
                        mime,
                        name.as_deref(),
                        blobs,
                        model_spec,
                        protocol,
                        max_inline_blob_bytes,
                    )
                    .await?,
                );
            }
        }
    }
    Ok(out)
}

async fn resolve_blob_part(
    id: &BlobId,
    mime: &str,
    name: Option<&str>,
    blobs: &dyn BlobStore,
    model_spec: &ModelSpec,
    protocol: WireProtocol,
    max_inline_blob_bytes: usize,
) -> kernel::Result<ResolvedPart> {
    let essence = mime_essence(mime);
    if !model_spec.supports_mime(essence) || !protocol_supports_inline_mime(protocol, essence) {
        return Ok(ResolvedPart::Text(format_blob_placeholder(
            id,
            essence,
            name,
            "not natively supported by active model/protocol; use read_blob or a specialist tool",
        )));
    }

    let meta = match blobs.head(id).await {
        Ok(meta) => meta,
        Err(KernelError::BlobNotFound(_)) => {
            return Ok(ResolvedPart::Text(format_blob_placeholder(
                id,
                essence,
                name,
                "expired or missing from BlobStore",
            )));
        }
        Err(err) => return Err(err),
    };

    let ceiling = u64::try_from(max_inline_blob_bytes).unwrap_or(u64::MAX);
    if meta.size_bytes > ceiling {
        return Ok(ResolvedPart::Text(format_blob_placeholder(
            id,
            essence,
            name.or(meta.name.as_deref()),
            &format!(
                "size {} bytes exceeds inline limit ({} bytes); use read_blob or a specialist tool",
                meta.size_bytes, max_inline_blob_bytes
            ),
        )));
    }

    match blobs.get(id).await {
        Ok(data) => Ok(ResolvedPart::Binary {
            mime: essence.to_owned(),
            name: name.map(str::to_owned).or(data.name),
            bytes: data.bytes,
        }),
        Err(KernelError::BlobNotFound(_)) => Ok(ResolvedPart::Text(format_blob_placeholder(
            id,
            essence,
            name,
            "expired or missing from BlobStore",
        ))),
        Err(err) => Err(err),
    }
}

fn mime_essence(mime: &str) -> &str {
    mime.split(';').next().unwrap_or(mime).trim()
}

fn format_blob_placeholder(id: &BlobId, mime: &str, name: Option<&str>, reason: &str) -> String {
    match name {
        Some(filename) if !filename.trim().is_empty() => {
            format!("[blob {id} ({filename}, {mime}) unavailable inline: {reason}]")
        }
        _ => format!("[blob {id} ({mime}) unavailable inline: {reason}]"),
    }
}
