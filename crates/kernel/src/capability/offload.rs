// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Oversized UTF-8 output offloading to `BlobStore` and `O(limit)` range-streaming `read_blob`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use proto::capability::{
    CapabilityEffect, CapabilitySpec, InterruptPolicy, InvocationSurface,
    KERNEL_CAPABILITY_READ_BLOB,
};
use proto::event::{BlobData, Part};
use proto::{BlobId, CapabilityOutput, Value};
use serde_json::json;

use crate::capability::registry::{Caller, Capability, InvokeContext};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::store::BlobStore;
use crate::telemetry::{Telemetry, TelemetryEntry};

/// Built-in slice-reading capability over [`BlobStore`] mounted on both Foreground and `Bot`s.
pub(crate) struct ReadBlobCapability {
    spec: CapabilitySpec,
    max_slice_bytes: Arc<AtomicUsize>,
}

impl ReadBlobCapability {
    /// Constructs a [`ReadBlobCapability`] capping single-read slices via a hot-reloadable atomic ceiling.
    pub(crate) fn new(max_slice_bytes: Arc<AtomicUsize>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_READ_BLOB.to_owned(),
                description: "Read a byte-bounded UTF-8 slice or reload a stored media asset (image/PDF/audio/video) by blob ID"
                    .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string", "description": "Target blob ID" },
                        "offset": { "type": "integer", "minimum": 0, "description": "UTF-8 byte offset to start reading from (ignored for multimodal media assets)" },
                        "limit": { "type": "integer", "minimum": 1, "description": "Maximum UTF-8 bytes to return in this slice (ignored for multimodal media assets)" }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::read_only(vec!["blob:{id}".to_owned()]),
                surface: InvocationSurface::Direct,
            },
            max_slice_bytes,
        }
    }
}

#[async_trait]
impl Capability for ReadBlobCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let raw_id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::InvalidArgument("missing string field 'id'".to_owned()))?;
        let id = BlobId::new(raw_id)?;

        let max_slice = self.max_slice_bytes.load(Ordering::Acquire).max(256);
        let raw_offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let requested_limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(max_slice);
        let limit = requested_limit.clamp(1, max_slice);

        let meta = ctx.blobs.head(&id).await?;
        if is_inline_multimodal_mime(&meta.mime) {
            let name_suffix = meta
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map_or_default(|n| format!(" name={n}"));
            return Ok(CapabilityOutput::ok(vec![
                Part::text(format!(
                    "[loaded media blob id={id}{name_suffix} mime={} total_bytes={}]",
                    meta.mime, meta.size_bytes
                )),
                Part::blob(id, meta.mime, meta.name),
            ]));
        }
        if is_opaque_binary_mime(&meta.mime) {
            let guidance = match ctx.caller {
                Caller::Foreground => {
                    "cannot be read as UTF-8 text inline — delegate to a workspace Bot or forward via blobs"
                }
                Caller::Bot { .. } => {
                    "cannot be read as UTF-8 text inline — inspect with a workspace file tool (e.g. pull_blob) if mounted, or forward via blobs"
                }
            };
            return Ok(CapabilityOutput::text(format!(
                "[binary blob id={id} mime={} total_bytes={}; {guidance}]",
                meta.mime, meta.size_bytes
            )));
        }

        read_utf8_blob_slice(
            ctx.blobs.as_ref(),
            &id,
            meta.size_bytes,
            &meta.mime,
            raw_offset,
            limit,
        )
        .await
        .map(CapabilityOutput::ok)
    }
}

fn is_inline_multimodal_mime(mime: &str) -> bool {
    let lower = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    lower.starts_with("image/")
        || lower.starts_with("audio/")
        || lower.starts_with("video/")
        || lower == "application/pdf"
}

fn is_opaque_binary_mime(mime: &str) -> bool {
    let lower = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    lower.starts_with("font/")
        || lower.starts_with("application/vnd.openxmlformats-officedocument.")
        || matches!(
            lower.as_str(),
            "application/octet-stream"
                | "application/zip"
                | "application/gzip"
                | "application/wasm"
                | "application/x-tar"
                | "application/zstd"
                | "application/x-7z-compressed"
                | "application/x-rar-compressed"
                | "application/x-bzip2"
                | "application/x-xz"
                | "application/msword"
                | "application/vnd.ms-excel"
                | "application/vnd.ms-powerpoint"
                | "application/vnd.sqlite3"
                | "application/x-sqlite3"
        )
}

async fn read_utf8_blob_slice(
    blobs: &dyn BlobStore,
    id: &BlobId,
    total_bytes: u64,
    mime: &str,
    raw_offset: u64,
    limit: usize,
) -> Result<Vec<Part>> {
    let clamped_offset = raw_offset.min(total_bytes);
    if clamped_offset == total_bytes {
        return Ok(vec![Part::text(format!(
            "[blob id={id} mime={mime} bytes={total_bytes}..{total_bytes}/{total_bytes} eof=true]\n"
        ))]);
    }
    let fetch_start = clamped_offset.saturating_sub(3);
    let backtrack = usize::try_from(clamped_offset - fetch_start).unwrap_or(0);
    let fetch_len = backtrack.saturating_add(limit).saturating_add(4);

    let window = blobs.get_range(id, fetch_start, fetch_len).await?;
    if window.is_empty() {
        return Ok(vec![Part::text(format!(
            "[blob id={id} mime={mime} bytes={total_bytes}..{total_bytes}/{total_bytes} eof=true]\n"
        ))]);
    }
    let mut rel_start = backtrack.min(window.len());
    while rel_start > 0
        && rel_start < window.len()
        && (window[rel_start] & 0b1100_0000) == 0b1000_0000
    {
        rel_start -= 1;
    }

    let candidate = &window[rel_start..];
    let valid_str = match std::str::from_utf8(candidate) {
        Ok(s) => s,
        Err(err) if err.error_len().is_none() => {
            match std::str::from_utf8(&candidate[..err.valid_up_to()]) {
                Ok(prefix) => prefix,
                Err(_) => {
                    return Ok(vec![Part::text(format!(
                        "[binary blob id={id} mime={mime} total_bytes={total_bytes}; transfer to a mounted workspace (e.g. its pull_blob tool) or inspect with a specialist tool]"
                    ))]);
                }
            }
        }
        Err(_) => {
            return Ok(vec![Part::text(format!(
                "[binary blob id={id} mime={mime} total_bytes={total_bytes}; transfer to a mounted workspace (e.g. its pull_blob tool) or inspect with a specialist tool]"
            ))]);
        }
    };

    if valid_str.is_empty() {
        return Ok(vec![Part::text(format!(
            "[binary blob id={id} mime={mime} total_bytes={total_bytes}; transfer to a mounted workspace (e.g. its pull_blob tool) or inspect with a specialist tool]"
        ))]);
    }

    // Guarantee strict forward progress past `clamped_offset` even when `limit` is smaller than a
    // single multibyte UTF-8 scalar (1..=3 bytes) or `clamped_offset` landed mid-character.
    let min_needed = backtrack
        .saturating_sub(rel_start)
        .saturating_add(1)
        .min(valid_str.len());
    let mut slice_len = valid_str.floor_char_boundary(limit.min(valid_str.len()));
    if slice_len < min_needed {
        slice_len = valid_str.ceil_char_boundary(min_needed);
    }
    let slice = &valid_str[..slice_len];
    let abs_start = fetch_start.saturating_add(u64::try_from(rel_start).unwrap_or(0));
    let abs_end = abs_start.saturating_add(u64::try_from(slice_len).unwrap_or(0));
    let eof = abs_end >= total_bytes;
    let header = if eof {
        format!("[blob id={id} mime={mime} bytes={abs_start}..{abs_end}/{total_bytes} eof=true]")
    } else {
        format!(
            "[blob id={id} mime={mime} bytes={abs_start}..{abs_end}/{total_bytes} eof=false next_offset={abs_end}]"
        )
    };

    Ok(vec![Part::text(format!("{header}\n{slice}"))])
}

/// Offloads any `Part::Text` or serialized `Part::Data` exceeding `max_inline_bytes` into ephemeral
/// [`BlobStore`] storage, replacing it with UTF-8-safe head/tail previews and the resulting `BlobId`.
pub(super) async fn offload_oversized_parts(
    parts: Vec<Part>,
    blobs: &dyn BlobStore,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
    max_inline_bytes: usize,
) -> Vec<Part> {
    if max_inline_bytes == 0 {
        return parts;
    }

    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            Part::Text { text } if text.len() > max_inline_bytes => {
                out.push(
                    offload_utf8_payload(
                        text,
                        "text/plain; charset=utf-8",
                        None,
                        blobs,
                        telemetry,
                        clock,
                        max_inline_bytes,
                    )
                    .await,
                );
            }
            Part::Data { kind, payload } => {
                if let Ok(serialized) = serde_json::to_string(&payload)
                    && serialized.len() > max_inline_bytes
                {
                    out.push(
                        offload_utf8_payload(
                            serialized,
                            "application/json",
                            Some(kind),
                            blobs,
                            telemetry,
                            clock,
                            max_inline_bytes,
                        )
                        .await,
                    );
                } else {
                    out.push(Part::Data { kind, payload });
                }
            }
            other => out.push(other),
        }
    }
    out
}

async fn offload_utf8_payload(
    payload: String,
    mime: &str,
    name: Option<String>,
    blobs: &dyn BlobStore,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
    max_inline_bytes: usize,
) -> Part {
    let total_bytes = payload.len();
    let preview_budget = (max_inline_bytes / 4).clamp(32, 4096);
    let (head_slice, tail_slice, head_end, tail_start) =
        crate::text::split_head_tail(&payload, preview_budget);

    let head = head_slice.to_owned();
    let tail = tail_slice.to_owned();

    match blobs
        .put(BlobData::new(mime, name, Bytes::from(payload.into_bytes())))
        .await
    {
        Ok(blob_id) => Part::text(format!(
            "[oversized output offloaded to ephemeral blob id={blob_id} mime={mime} total_bytes={total_bytes}; call {KERNEL_CAPABILITY_READ_BLOB} to inspect slices]\n--- head (0..{head_end}) ---\n{head}\n--- tail ({tail_start}..{total_bytes}) ---\n{tail}"
        )),
        Err(err) => {
            telemetry.record(TelemetryEntry::Trace {
                kind: "capability.offload_error".to_owned(),
                payload: json!({
                    "mime": mime,
                    "total_bytes": total_bytes,
                    "code": err.code(),
                    "message": err.to_string(),
                }),
                created_at: clock.now_ms(),
            });
            Part::text(format!(
                "[oversized output truncated inline (blob offload unavailable: {}); mime={mime} total_bytes={total_bytes}]\n--- head (0..{head_end}) ---\n{head}\n--- tail ({tail_start}..{total_bytes}) ---\n{tail}",
                err.code()
            ))
        }
    }
}
