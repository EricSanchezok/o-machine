// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private still images. Source ownership stays in the blob store, including
//! eviction and grant revocation. Only bounded derived bytes live here.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{
    HeaderMap, HeaderValue, StatusCode,
    header::{CACHE_CONTROL, CONTENT_TYPE, VARY},
};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use image::{DynamicImage, ImageFormat, codecs::jpeg::JpegEncoder};
use kernel::gateway::BlobAccessGrant;
use proto::{BlobId, store::BlobMeta};
use raster::{AnimationPolicy, DecodeBudget};
use tokio::sync::Semaphore;

use super::{apply_cache_headers, authenticate_and_authorize_blob};
use crate::error::{GatewayError, Result};
use crate::protocol::{
    BLOB_PREVIEW_VERSION, BlobPreview, HEADER_BLOB_PREVIEW_SIZE, HEADER_BLOB_PREVIEW_VERSION,
    HEADER_BLOB_SOURCE,
};
use crate::server::{
    MaybePeerIp, ServerState,
    auth::{error_response, map_kernel_error},
};

const MAX_SOURCE: u64 = 24 * 1024 * 1024;
const DECODE_BUDGET: DecodeBudget = DecodeBudget {
    max_edge: 8192,
    max_bytes: 80 * 1024 * 1024,
};
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const CACHE_ENTRIES: usize = 256;

#[derive(Clone)]
struct EncodedPreview {
    bytes: Bytes,
    mime: &'static str,
    etag: String,
}

#[derive(Clone)]
enum PreviewOutcome {
    Image(EncodedPreview),
    Unsupported,
}

impl PreviewOutcome {
    fn byte_size(&self) -> usize {
        match self {
            Self::Image(image) => image.bytes.len(),
            Self::Unsupported => 0,
        }
    }
}

struct PreviewEntry {
    id: BlobId,
    size: BlobPreview,
    outcome: PreviewOutcome,
}

/// An explicit open does not wait behind an album of thumbnails. Each lane
/// coalesces misses by rechecking the cache once it owns the decoder.
pub(in crate::server) struct PreviewCache {
    entries: Mutex<VecDeque<PreviewEntry>>,
    queue: Semaphore,
    thumbnails: Arc<Semaphore>,
    viewers: Arc<Semaphore>,
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            queue: Semaphore::new(24),
            thumbnails: Arc::new(Semaphore::new(1)),
            viewers: Arc::new(Semaphore::new(1)),
        }
    }
}

impl PreviewCache {
    fn lookup(&self, id: &BlobId, size: BlobPreview) -> Option<PreviewOutcome> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = entries
            .iter()
            .position(|entry| entry.id == *id && entry.size == size)?;
        let entry = entries.remove(index)?;
        let outcome = entry.outcome.clone();
        entries.push_back(entry);
        Some(outcome)
    }

    fn insert(&self, entry: PreviewEntry) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut used = entries
            .iter()
            .map(|item| item.outcome.byte_size())
            .sum::<usize>()
            + entry.outcome.byte_size();
        while entries.len() >= CACHE_ENTRIES || used > CACHE_BYTES {
            let Some(old) = entries.pop_front() else {
                break;
            };
            used -= old.outcome.byte_size();
        }
        entries.push_back(entry);
    }

    async fn get_or_render(
        self: &Arc<Self>,
        state: &ServerState,
        grant: &BlobAccessGrant,
        meta: &BlobMeta,
        size: BlobPreview,
    ) -> Result<PreviewOutcome> {
        let Some(format) = source_format(meta) else {
            return Ok(PreviewOutcome::Unsupported);
        };
        if let Some(hit) = self.lookup(&meta.id, size) {
            return Ok(hit);
        }
        let _queued = self
            .queue
            .try_acquire()
            .map_err(|_| GatewayError::RateLimited {
                retry_after_secs: Some(1),
                message: "image preview queue is full".to_owned(),
            })?;
        let lane = match size {
            BlobPreview::Thumbnail => &self.thumbnails,
            BlobPreview::Viewer => &self.viewers,
        };
        let slot = lane
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| GatewayError::Closed("preview decoder is closed".to_owned()))?;
        if let Some(hit) = self.lookup(&meta.id, size) {
            return Ok(hit);
        }
        let source_bytes = usize::try_from(meta.size_bytes)
            .map_err(|_| GatewayError::Codec("invalid preview size".to_owned()))?;
        let bytes = state
            .kernel
            .gateway()
            .download_blob_range_granted(grant, &meta.id, 0, source_bytes)
            .await
            .map_err(|e| map_kernel_error(&e))?;
        let id = meta.id.clone();
        let cache = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // Complete publication before another request can enter the lane,
            // even if the original HTTP request disconnects during decoding.
            let _slot = slot;
            if bytes.len() != source_bytes || BlobId::from_content(&bytes) != id {
                return Err(GatewayError::Codec(
                    "preview source integrity check failed".to_owned(),
                ));
            }
            let outcome = match encode_preview(&bytes, format, size) {
                Some(preview) => PreviewOutcome::Image(preview),
                None => PreviewOutcome::Unsupported,
            };
            cache.insert(PreviewEntry {
                id,
                size,
                outcome: outcome.clone(),
            });
            Ok(outcome)
        })
        .await
        .map_err(|_| GatewayError::Codec("image preview failed".to_owned()))?
    }
}

fn source_format(meta: &BlobMeta) -> Option<ImageFormat> {
    if !(1..=MAX_SOURCE).contains(&meta.size_bytes) {
        return None;
    }
    let mime = meta.mime.split(';').next()?.trim();
    match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/png" => Some(ImageFormat::Png),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

fn encode_preview(bytes: &[u8], format: ImageFormat, size: BlobPreview) -> Option<EncodedPreview> {
    let mut decoder = DECODE_BUDGET.open(bytes, format, AnimationPolicy::Skip)?;
    let (width, height) = decoder.dimensions();
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    let edge = size.max_edge();
    if width.max(height) > edge {
        image = image.thumbnail(edge, edge);
    }
    image.apply_orientation(orientation);

    let mut encoded = Vec::new();
    if image.color().has_alpha() {
        image = DynamicImage::ImageRgba8(image.into_rgba8());
    }
    let transparent = image
        .as_rgba8()
        .is_some_and(|rgba| rgba.pixels().any(|pixel| pixel[3] < 255));
    let mime = if transparent {
        image
            .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
            .ok()?;
        "image/png"
    } else {
        let quality = match size {
            BlobPreview::Thumbnail => 76,
            BlobPreview::Viewer => 86,
        };
        JpegEncoder::new_with_quality(&mut encoded, quality)
            .encode_image(&image.into_rgb8())
            .ok()?;
        "image/jpeg"
    };
    if encoded.len() > size.max_bytes() {
        return None;
    }
    let etag = format!("\"{}\"", BlobId::from_content(&encoded));
    Some(EncodedPreview {
        bytes: Bytes::from(encoded),
        mime,
        etag,
    })
}

pub(in crate::server) async fn handle(
    State(state): State<ServerState>,
    MaybePeerIp(ip): MaybePeerIp,
    headers: HeaderMap,
    Path((raw_id, raw_size)): Path<(String, String)>,
) -> Response {
    let grant = match authenticate_and_authorize_blob(&state, ip, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(size) = BlobPreview::from_path(&raw_size) else {
        return error_response(&GatewayError::NotFound("unknown preview size".to_owned()));
    };
    if !proto::id::is_valid_sha256_digest(&raw_id) {
        return error_response(&GatewayError::InvalidArgument(
            "invalid blob digest".to_owned(),
        ));
    }
    let Ok(id) = BlobId::new(&raw_id) else {
        return error_response(&GatewayError::InvalidArgument(
            "invalid blob identifier".to_owned(),
        ));
    };
    let gateway = state.kernel.gateway();
    let meta = match gateway.head_blob_granted(&grant, &id).await {
        Ok(meta) => meta,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };
    let result = state
        .previews
        .get_or_render(&state, &grant, &meta, size)
        .await;
    if let Err(err) = gateway.check_blob_grant_active(&grant) {
        return error_response(&map_kernel_error(&err));
    }
    let preview = match result {
        Ok(PreviewOutcome::Image(image)) => image,
        Ok(PreviewOutcome::Unsupported) => {
            return (
                StatusCode::NO_CONTENT,
                [
                    (CACHE_CONTROL, "private, no-store"),
                    (VARY, "Authorization"),
                ],
            )
                .into_response();
        }
        Err(err) => return error_response(&err),
    };
    let Ok(source) = HeaderValue::from_str(id.as_str()) else {
        return error_response(&GatewayError::InvalidArgument(
            "invalid preview source".to_owned(),
        ));
    };
    let mut response = preview.bytes.into_response();
    let headers = response.headers_mut();
    apply_cache_headers(headers, &preview.etag, meta.pinned, false);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(preview.mime));
    headers.insert(HEADER_BLOB_SOURCE, source);
    headers.insert(
        HEADER_BLOB_PREVIEW_SIZE,
        HeaderValue::from_static(size.as_str()),
    );
    headers.insert(
        HEADER_BLOB_PREVIEW_VERSION,
        HeaderValue::from_static(BLOB_PREVIEW_VERSION),
    );
    response
}
