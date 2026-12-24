// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whole-request multimodal compilation (`compile_request_media` -> [`RequestMediaPlan`]):
//! reverse-order request-wide blob/byte budgeting, pure-Rust EXIF-aware image normalization and
//! compression, `lopdf` PDF pre-flight validation, and deterministic `(BlobId, ProfileKey)` LRU
//! caching.

mod cache;
mod image;
mod pdf;

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use kernel::KernelError;
use kernel::oracle::ModelSpec;
use kernel::store::BlobStore;
use proto::event::{EventKind, Part};
use proto::oracle::MediaPolicy;
use proto::{BlobId, Bytes};
use raster::RasterFormat;

pub use cache::{
    CompiledMediaCache, DEFAULT_MEDIA_CACHE_MAX_BYTES, DEFAULT_MEDIA_CACHE_MAX_ENTRIES,
};

use crate::config::WireProtocol;
use crate::media::cache::{CompiledAsset, CompiledBlobKey, CompiledMediaKind, MediaCompileKey};
use crate::media::image::{MAX_DECODE_SOURCE_IMAGE_BYTES, compile_image};
use crate::media::pdf::validate_pdf;

/// Protocol-ready content segment produced by [`RequestMediaPlan::resolve_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedPart {
    /// Plain or degraded UTF-8 text segment.
    Text(String),
    /// Inlined binary asset validated against `ModelSpec`, protocol limits, and [`MediaPolicy`].
    Binary {
        /// Content-addressed [`BlobId`] preserved for downstream forwarding (`blobs: [...]`).
        id: BlobId,
        /// Normalized MIME essence (e.g. `"image/jpeg"`, `"image/png"`, `"application/pdf"`).
        mime: String,
        /// Optional original filename.
        name: Option<String>,
        /// Pre-flight validated and (for images) normalized raw bytes ready for Base64 encoding.
        bytes: Bytes,
    },
}

/// Whole-request compiled media resolution table indexed by `(item_idx, part_idx)`.
#[derive(Debug, Default)]
pub struct RequestMediaPlan {
    slots: HashMap<(usize, usize), ResolvedPart>,
}

impl RequestMediaPlan {
    /// Resolves `parts` belonging to `context.items[item_idx]` in original order with zero I/O.
    #[must_use]
    pub fn resolve_parts(&self, item_idx: usize, parts: &[Part]) -> Vec<ResolvedPart> {
        let mut out = Vec::with_capacity(parts.len());
        for (part_idx, part) in parts.iter().enumerate() {
            match part {
                Part::Text { text } => out.push(ResolvedPart::Text(text.clone())),
                Part::Data { kind, payload } => {
                    let rendered =
                        serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
                    if kind.starts_with("untrusted_") && is_safe_xml_tag(kind) {
                        let safe = neutralize_closing_xml_tag(&rendered, kind);
                        out.push(ResolvedPart::Text(format!("<{kind}>\n{safe}\n</{kind}>")));
                    } else {
                        out.push(ResolvedPart::Text(format!("[data:{kind}] {rendered}")));
                    }
                }
                Part::Blob { id, mime, name } => {
                    if let Some(resolved) = self.slots.get(&(item_idx, part_idx)) {
                        if let ResolvedPart::Binary {
                            id: resolved_id,
                            mime: resolved_mime,
                            name: resolved_name,
                            ..
                        } = resolved
                        {
                            out.push(ResolvedPart::Text(format_inline_blob_header(
                                resolved_id,
                                resolved_mime,
                                resolved_name.as_deref().or(name.as_deref()),
                            )));
                        }
                        out.push(resolved.clone());
                    } else {
                        out.push(ResolvedPart::Text(format_blob_placeholder(
                            id,
                            mime_essence(mime),
                            name.as_deref(),
                            "omitted from request media plan; call read_blob to re-inspect",
                        )));
                    }
                }
            }
        }
        out
    }
}

/// Encodes raw binary bytes using standard Base64 without line breaks.
#[inline]
#[must_use]
pub fn encode_base64(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

/// Returns the per-protocol default long-edge pixel ceiling when [`MediaPolicy::max_image_edge_px`]
/// is `None` (`Anthropic = 1568px`, `OpenAI` / `Gemini = 2048px`).
#[inline]
#[must_use]
pub const fn protocol_default_max_image_edge(protocol: WireProtocol) -> u32 {
    match protocol {
        WireProtocol::Anthropic => 1_568,
        WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::Gemini => 2_048,
    }
}

/// Source formats that can be compiled for this protocol. Only standard
/// wire formats can leave the image compiler, even for wildcard models.
#[must_use]
pub fn protocol_supports_inline_mime(protocol: WireProtocol, mime: &str) -> bool {
    let lower = normalize_mime_essence(mime);
    if RasterFormat::from_mime(&lower).is_some() || lower == "application/pdf" {
        return true;
    }
    match protocol {
        WireProtocol::OpenAiChat => {
            matches!(lower.as_str(), "audio/wav" | "audio/mp3" | "audio/mpeg")
        }
        WireProtocol::OpenAiResponses | WireProtocol::Anthropic => false,
        WireProtocol::Gemini => {
            lower.starts_with("image/")
                || lower.starts_with("audio/")
                || lower.starts_with("video/")
        }
    }
}

/// Compiles and budgets all `Part::Blob` references across `items` in **reverse chronological
/// order** so the newest user uploads and tool outputs always win inline media budget ahead of
/// older history.
pub async fn compile_request_media(
    items: &[EventKind],
    blobs: &dyn BlobStore,
    model_spec: &ModelSpec,
    protocol: WireProtocol,
    policy: &MediaPolicy,
    cache: &CompiledMediaCache,
) -> kernel::Result<RequestMediaPlan> {
    let mut blob_refs: Vec<(usize, usize, &BlobId, &str, Option<&str>)> = Vec::new();
    for (item_idx, item) in items.iter().enumerate() {
        let parts = match item {
            EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => parts,
            EventKind::Assistant(_) => continue,
        };
        for (part_idx, part) in parts.iter().enumerate() {
            if let Part::Blob { id, mime, name } = part {
                blob_refs.push((item_idx, part_idx, id, mime.as_str(), name.as_deref()));
            }
        }
    }

    let max_edge_px = policy
        .max_image_edge_px
        .unwrap_or_else(|| protocol_default_max_image_edge(protocol));
    let image_formats = [
        RasterFormat::Jpeg,
        RasterFormat::Png,
        RasterFormat::WebP,
        RasterFormat::Gif,
    ]
    .into_iter()
    // Gemini can receive a converted still, but not an inline GIF.
    .filter(|format| protocol != WireProtocol::Gemini || *format != RasterFormat::Gif)
    .filter(|format| model_spec.supports_mime(format.mime()))
    .collect();
    let profile = MediaCompileKey {
        kind: CompiledMediaKind::Image,
        max_edge_px,
        target_image_bytes: policy.target_image_bytes,
        max_image_bytes: policy.max_image_bytes,
        image_formats,
        max_pdf_bytes: policy.max_pdf_bytes,
        max_pdf_pages: policy.max_pdf_pages,
    };

    let mut remaining_blobs = policy.max_inline_blobs_per_request;
    let mut remaining_bytes = policy.max_inline_total_bytes;
    let mut slots = HashMap::with_capacity(blob_refs.len());

    for (item_idx, part_idx, id, raw_mime, name) in blob_refs.into_iter().rev() {
        let essence = normalize_mime_essence(raw_mime);
        let resolved = if remaining_blobs == 0 {
            ResolvedPart::Text(format_blob_placeholder(
                id,
                &essence,
                name,
                &format!(
                    "request inline media count limit ({}) reached; call read_blob to re-inspect",
                    policy.max_inline_blobs_per_request
                ),
            ))
        } else {
            compile_single_blob(
                SingleBlobInput {
                    id,
                    essence: &essence,
                    name,
                    blobs,
                    model_spec,
                    protocol,
                    policy,
                    profile: &profile,
                    cache,
                },
                &mut remaining_blobs,
                &mut remaining_bytes,
            )
            .await?
        };
        slots.insert((item_idx, part_idx), resolved);
    }

    Ok(RequestMediaPlan { slots })
}

struct SingleBlobInput<'a> {
    id: &'a BlobId,
    essence: &'a str,
    name: Option<&'a str>,
    blobs: &'a dyn BlobStore,
    model_spec: &'a ModelSpec,
    protocol: WireProtocol,
    policy: &'a MediaPolicy,
    profile: &'a MediaCompileKey,
    cache: &'a CompiledMediaCache,
}

async fn compile_single_blob(
    input: SingleBlobInput<'_>,
    remaining_blobs: &mut usize,
    remaining_bytes: &mut usize,
) -> kernel::Result<ResolvedPart> {
    if !protocol_supports_inline_mime(input.protocol, input.essence) {
        return Ok(ResolvedPart::Text(format_blob_placeholder(
            input.id,
            input.essence,
            input.name,
            "not directly viewable on the active provider protocol; inspect with a specialist tool or inform the user that this media format cannot be viewed directly",
        )));
    }
    if !model_supports_source(&input) {
        return Ok(ResolvedPart::Text(format_blob_placeholder(
            input.id,
            input.essence,
            input.name,
            &format!(
                "not directly viewable by active model '{}'; inspect with a specialist tool or inform the user that this media format cannot be viewed directly",
                input.model_spec.id
            ),
        )));
    }

    let meta = match input.blobs.head(input.id).await {
        Ok(meta) => meta,
        Err(KernelError::BlobNotFound(_)) => {
            return Ok(ResolvedPart::Text(format_blob_placeholder(
                input.id,
                input.essence,
                input.name,
                "expired or no longer stored",
            )));
        }
        Err(err) => return Err(err),
    };
    let effective_name = input.name.or(meta.name.as_deref());

    if let Some(reason) = preflight_size_gate(
        input.essence,
        meta.size_bytes,
        *remaining_bytes,
        input.policy,
    ) {
        return Ok(ResolvedPart::Text(format_blob_placeholder(
            input.id,
            input.essence,
            effective_name,
            &reason,
        )));
    }

    let Some(asset) = load_and_compile_asset(&input).await? else {
        return Ok(ResolvedPart::Text(format_blob_placeholder(
            input.id,
            input.essence,
            effective_name,
            "expired or no longer stored",
        )));
    };

    match asset {
        CompiledAsset::Rejected(reason) => Ok(ResolvedPart::Text(format_blob_placeholder(
            input.id,
            input.essence,
            effective_name,
            &reason,
        ))),
        CompiledAsset::Ready { mime, bytes } => {
            if !input.model_spec.supports_mime(&mime)
                || !protocol_supports_inline_mime(input.protocol, &mime)
            {
                return Ok(ResolvedPart::Text(format_blob_placeholder(
                    input.id,
                    &mime,
                    effective_name,
                    "compiled media format is not supported by active model/protocol",
                )));
            }
            if bytes.len() > *remaining_bytes {
                return Ok(ResolvedPart::Text(format_blob_placeholder(
                    input.id,
                    &mime,
                    effective_name,
                    &format!(
                        "size {} bytes exceeds remaining request inline media budget ({} of {} bytes); call read_blob to re-inspect",
                        bytes.len(),
                        *remaining_bytes,
                        input.policy.max_inline_total_bytes
                    ),
                )));
            }
            *remaining_blobs = remaining_blobs.saturating_sub(1);
            *remaining_bytes = remaining_bytes.saturating_sub(bytes.len());
            Ok(ResolvedPart::Binary {
                id: input.id.clone(),
                mime,
                name: effective_name.map(str::to_owned),
                bytes,
            })
        }
    }
}

fn model_supports_source(input: &SingleBlobInput<'_>) -> bool {
    if let Some(source) = RasterFormat::from_mime(input.essence) {
        return input.profile.image_formats.iter().any(|&target| {
            target == source || matches!(target, RasterFormat::Jpeg | RasterFormat::Png)
        });
    }
    input.model_spec.supports_mime(input.essence)
}

fn preflight_size_gate(
    essence: &str,
    size_bytes: u64,
    remaining_bytes: usize,
    policy: &MediaPolicy,
) -> Option<String> {
    if essence.starts_with("image/") {
        if size_bytes > MAX_DECODE_SOURCE_IMAGE_BYTES {
            return Some(format!(
                "raw image size {size_bytes} bytes exceeds safe decode limit ({MAX_DECODE_SOURCE_IMAGE_BYTES} bytes)"
            ));
        }
        return None;
    }

    let limit = if essence == "application/pdf" {
        policy.max_pdf_bytes
    } else {
        policy.max_other_media_bytes
    };
    let limit_u64 = u64::try_from(limit).unwrap_or(u64::MAX);
    if size_bytes > limit_u64 {
        return Some(format!(
            "size {size_bytes} bytes exceeds inline limit ({limit} bytes); inspect with a specialist tool or transfer to a mounted workspace (do not retry read_blob)"
        ));
    }
    let remaining_u64 = u64::try_from(remaining_bytes).unwrap_or(u64::MAX);
    if size_bytes > remaining_u64 {
        return Some(format!(
            "size {size_bytes} bytes exceeds remaining request inline media budget ({remaining_bytes} of {} bytes); call read_blob to re-inspect",
            policy.max_inline_total_bytes
        ));
    }
    None
}

// Reserve before loading original bytes. Cancellation must not free an image
// slot while a blocking decoder still owns its buffers.
static IMAGE_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

async fn load_and_compile_asset(
    input: &SingleBlobInput<'_>,
) -> kernel::Result<Option<CompiledAsset>> {
    let is_image = input.essence.starts_with("image/");
    let is_pdf = input.essence == "application/pdf";

    if is_image || is_pdf {
        let mut profile = input.profile.clone();
        profile.kind = if is_pdf {
            CompiledMediaKind::Pdf
        } else {
            CompiledMediaKind::Image
        };
        let key = CompiledBlobKey {
            blob_id: input.id.clone(),
            profile,
        };
        if let Some(cached) = input.cache.get(&key) {
            return Ok(Some(cached));
        }

        let image_slot = if is_image {
            Some(IMAGE_WORKERS.acquire().await.map_err(|_| {
                KernelError::InvalidArgument("image compiler unavailable".to_owned())
            })?)
        } else {
            None
        };
        let raw = match input.blobs.get(input.id).await {
            Ok(data) => data.bytes,
            Err(KernelError::BlobNotFound(_)) => return Ok(None),
            Err(err) => return Err(err),
        };

        let policy = *input.policy;
        let max_edge_px = input.profile.max_edge_px;
        let image_formats = input.profile.image_formats.clone();

        let compiled = tokio::task::spawn_blocking(move || {
            let _slot = image_slot;
            if is_image {
                compile_image(raw, max_edge_px, &image_formats, &policy)
            } else {
                validate_pdf(raw, &policy)
            }
        })
        .await
        .map_err(|err| {
            KernelError::InvalidArgument(format!("media compilation task failed: {err}"))
        })?;

        input.cache.insert(key, compiled.clone());
        return Ok(Some(compiled));
    }

    match input.blobs.get(input.id).await {
        Ok(data) => Ok(Some(CompiledAsset::Ready {
            mime: input.essence.to_owned(),
            bytes: data.bytes,
        })),
        Err(KernelError::BlobNotFound(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

fn mime_essence(mime: &str) -> &str {
    mime.split(';').next().unwrap_or(mime).trim()
}

fn normalize_mime_essence(mime: &str) -> String {
    let lower = mime_essence(mime).to_ascii_lowercase();
    if lower == "image/jpg" {
        "image/jpeg".to_owned()
    } else {
        lower
    }
}

pub(crate) fn format_inline_blob_header(id: &BlobId, mime: &str, name: Option<&str>) -> String {
    match name {
        Some(filename) if !filename.trim().is_empty() => {
            format!("[attachment blob_id={id} mime={mime} name={filename}]")
        }
        _ => format!("[attachment blob_id={id} mime={mime}]"),
    }
}

fn is_safe_xml_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Neutralizes case-insensitive `</tag` sequences inside untrusted JSON payloads so external
/// content can never break out of its `<tag>...</tag>` prompt boundary.
fn neutralize_closing_xml_tag(text: &str, tag: &str) -> String {
    let needle = format!("</{}", tag.to_ascii_lowercase());
    let lower = text.to_ascii_lowercase();
    if !lower.contains(&needle) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut cursor = 0_usize;
    while let Some(rel) = lower[cursor..].find(&needle) {
        let hit = cursor + rel;
        out.push_str(&text[cursor..hit]);
        out.push_str("&lt;/");
        out.push_str(&text[hit + 2..hit + needle.len()]);
        cursor = hit + needle.len();
    }
    out.push_str(&text[cursor..]);
    out
}

fn format_blob_placeholder(id: &BlobId, mime: &str, name: Option<&str>, reason: &str) -> String {
    match name {
        Some(filename) if !filename.trim().is_empty() => {
            format!("[blob {id} ({filename}, {mime}) unavailable inline: {reason}]")
        }
        _ => format!("[blob {id} ({mime}) unavailable inline: {reason}]"),
    }
}
