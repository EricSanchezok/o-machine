// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private still images. Source ownership stays in the blob store, including
//! eviction and grant revocation. Only bounded derived bytes live here.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use image::{
    DynamicImage, ImageDecoder, ImageFormat, Limits,
    codecs::{
        jpeg::{JpegDecoder, JpegEncoder},
        png::PngDecoder,
        webp::WebPDecoder,
    },
};
use kernel::gateway::BlobAccessGrant;
use proto::{BlobId, store::BlobMeta};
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
const MAX_DECODED: u64 = 80 * 1024 * 1024;
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const CACHE_ENTRIES: usize = 256;

#[derive(Clone)]
struct Still {
    bytes: Bytes,
    mime: &'static str,
    etag: String,
}

struct Cached {
    id: BlobId,
    kind: BlobPreview,
    still: Still,
}

/// An explicit open does not wait behind an album of thumbnails. Each lane
/// coalesces misses by rechecking the cache once it owns the decoder.
pub(in crate::server) struct Previews {
    images: Mutex<VecDeque<Cached>>,
    queue: Semaphore,
    thumbnails: Arc<Semaphore>,
    viewers: Arc<Semaphore>,
}

impl Default for Previews {
    fn default() -> Self {
        Self {
            images: Mutex::default(),
            queue: Semaphore::new(24),
            thumbnails: Arc::new(Semaphore::new(1)),
            viewers: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Previews {
    fn lookup(&self, id: &BlobId, kind: BlobPreview) -> Option<Still> {
        let mut images = self
            .images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = images
            .iter()
            .position(|image| image.id == *id && image.kind == kind)?;
        let image = images.remove(index)?;
        let still = image.still.clone();
        images.push_back(image);
        Some(still)
    }

    fn insert(&self, image: Cached) {
        let mut images = self
            .images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut used = images
            .iter()
            .map(|item| item.still.bytes.len())
            .sum::<usize>()
            + image.still.bytes.len();
        while images.len() >= CACHE_ENTRIES || used > CACHE_BYTES {
            let Some(old) = images.pop_front() else { break };
            used -= old.still.bytes.len();
        }
        images.push_back(image);
    }

    async fn render(
        &self,
        state: &ServerState,
        grant: &BlobAccessGrant,
        meta: &BlobMeta,
        kind: BlobPreview,
    ) -> Result<Option<Still>> {
        let Some(format) = source_format(meta) else {
            return Ok(None);
        };
        if let Some(hit) = self.lookup(&meta.id, kind) {
            return Ok(Some(hit));
        }
        let _queued = self
            .queue
            .try_acquire()
            .map_err(|_| GatewayError::RateLimited {
                retry_after_secs: Some(1),
                message: "image preview queue is full".to_owned(),
            })?;
        let lane = match kind {
            BlobPreview::Thumbnail => &self.thumbnails,
            BlobPreview::Viewer => &self.viewers,
        };
        let slot = lane
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| GatewayError::Closed("preview decoder is closed".to_owned()))?;
        if let Some(hit) = self.lookup(&meta.id, kind) {
            return Ok(Some(hit));
        }
        let size = usize::try_from(meta.size_bytes)
            .map_err(|_| GatewayError::Codec("invalid preview size".to_owned()))?;
        let bytes = state
            .kernel
            .gateway()
            .download_blob_range_granted(grant, &meta.id, 0, size)
            .await
            .map_err(|e| map_kernel_error(&e))?;
        let id = meta.id.clone();
        let (result, _slot) = tokio::task::spawn_blocking(move || {
            // Retain admission through decoding even after the request is cancelled.
            let still = if bytes.len() == size && BlobId::from_content(&bytes) == id {
                decode(&bytes, format, kind)
            } else {
                None
            };
            (still, slot)
        })
        .await
        .map_err(|_| GatewayError::Codec("image preview failed".to_owned()))?;
        if let Some(still) = result.as_ref() {
            self.insert(Cached {
                id: meta.id.clone(),
                kind,
                still: still.clone(),
            });
        }
        Ok(result)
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

fn decode(bytes: &[u8], format: ImageFormat, kind: BlobPreview) -> Option<Still> {
    let input = Cursor::new(bytes);
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODED);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    let mut decoder: Box<dyn ImageDecoder> = match format {
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(input).ok()?),
        ImageFormat::Png => {
            let png = PngDecoder::with_limits(input, limits.clone()).ok()?;
            if png.is_apng().ok()? {
                return None;
            }
            Box::new(png)
        }
        ImageFormat::WebP => {
            let webp = WebPDecoder::new(input).ok()?;
            if webp.has_animation() {
                return None;
            }
            Box::new(webp)
        }
        _ => return None,
    };
    decoder.set_limits(limits).ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > 20 * 1024 * 1024
        || decoder.total_bytes() > MAX_DECODED
    {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    let edge = kind.max_edge();
    if width.max(height) > edge {
        image = image.thumbnail(edge, edge);
    }
    image.apply_orientation(orientation);

    let mut encoded = Vec::new();
    let transparent =
        image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel[3] < 255);
    let mime = if transparent {
        DynamicImage::ImageRgba8(image.into_rgba8())
            .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
            .ok()?;
        "image/png"
    } else {
        let quality = match kind {
            BlobPreview::Thumbnail => 76,
            BlobPreview::Viewer => 86,
        };
        JpegEncoder::new_with_quality(&mut encoded, quality)
            .encode_image(&image.into_rgb8())
            .ok()?;
        "image/jpeg"
    };
    if encoded.len() > kind.max_bytes() {
        return None;
    }
    let etag = format!("\"{}\"", BlobId::from_content(&encoded));
    Some(Still {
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
    let Some(kind) = BlobPreview::from_path(&raw_size) else {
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
    let result = state.previews.render(&state, &grant, &meta, kind).await;
    if let Err(err) = gateway.check_blob_grant_active(&grant) {
        return error_response(&map_kernel_error(&err));
    }
    let still = match result {
        Ok(Some(image)) => image,
        Ok(None) => return StatusCode::NO_CONTENT.into_response(),
        Err(err) => return error_response(&err),
    };
    let Ok(source) = HeaderValue::from_str(id.as_str()) else {
        return error_response(&GatewayError::InvalidArgument(
            "invalid preview source".to_owned(),
        ));
    };
    let mut response = still.bytes.into_response();
    let headers = response.headers_mut();
    apply_cache_headers(headers, &still.etag, meta.pinned, false);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(still.mime));
    headers.insert(HEADER_BLOB_SOURCE, source);
    headers.insert(
        HEADER_BLOB_PREVIEW_SIZE,
        HeaderValue::from_static(kind.as_str()),
    );
    headers.insert(
        HEADER_BLOB_PREVIEW_VERSION,
        HeaderValue::from_static(BLOB_PREVIEW_VERSION),
    );
    response
}
