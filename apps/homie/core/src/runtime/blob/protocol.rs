// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Session-bound local media handles for `WebView` GET, HEAD, and byte-range requests.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES};
use rand::RngExt as _;
use sdk::{BlobPresignReceipt, BlobPreview, ByteRange, GatewayError, OMachineClient};

use crate::contract::{BlobPreviewInput, PreviewSize};
use crate::error::{HomieError, Result};
use crate::runtime::chat::now_epoch_ms;
use crate::runtime::{HomieRuntime, SharedRuntime};

const PROTOCOL_BLOB_PATH_PREFIX: &str = "/v1/blobs/";
const PROTOCOL_OPEN_RANGE_MAX_CHUNK_BYTES: NonZeroU64 =
    NonZeroU64::new(4 * 1024 * 1024).expect("positive chunk limit");

const MAX_LOCAL_HANDLES: usize = 2_048;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Rendition {
    Original,
    Preview(BlobPreview),
}

struct LocalBlobHandle {
    rendition: Rendition,
    id: BlobId,
    expires_at_ms: i64,
    deadline: Instant,
}

/// Resolves attachment URLs for one paired session. A new session owns a separate handle table.
/// Capture this handle before requesting a presign receipt so a late reply cannot bind a URL
/// to another machine.
#[derive(Clone)]
pub struct SessionBlobUrls {
    handles: Arc<Mutex<HashMap<String, LocalBlobHandle>>>,
    thumbnails: Arc<tokio::sync::Semaphore>,
    viewers: Arc<tokio::sync::Semaphore>,
}

impl Default for SessionBlobUrls {
    fn default() -> Self {
        Self {
            handles: Arc::default(),
            thumbnails: Arc::new(tokio::sync::Semaphore::new(3)),
            viewers: Arc::new(tokio::sync::Semaphore::new(2)),
        }
    }
}

impl SessionBlobUrls {
    /// Keeps direct URLs intact. Iroh attachments get an opaque, expiring, session-local handle
    /// instead of exposing the server's bearer ticket to the `WebView`.
    pub fn resolve_attachment_url(&self, endpoint: &str, receipt: &BlobPresignReceipt) -> String {
        if !proto::is_iroh_endpoint(endpoint) {
            return resolve_presigned_url(endpoint, &receipt.url_path);
        }
        self.issue(&receipt.id, Rendition::Original, receipt.expires_at_ms)
    }

    fn issue(&self, id: &BlobId, rendition: Rendition, expires_at_ms: i64) -> String {
        let mut handles = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        // Keep the latest entries after expiry so a retry can still prove its session and blob.
        if handles.len() >= MAX_LOCAL_HANDLES
            && let Some(oldest) = handles
                .iter()
                .min_by_key(|(_, grant)| grant.deadline)
                .map(|(key, _)| key.clone())
        {
            handles.remove(&oldest);
        }
        let handle = format!("{:032x}", rand::rng().random::<u128>());
        handles.insert(
            handle.clone(),
            LocalBlobHandle {
                id: id.clone(),
                rendition,
                expires_at_ms,
                deadline: now + Duration::from_secs(super::DEFAULT_PRESIGN_TTL_SECS),
            },
        );
        let origin = local_blob_protocol_origin();
        format!("{origin}{PROTOCOL_BLOB_PATH_PREFIX}{id}?handle={handle}")
    }

    pub(super) fn issued_for(&self, handle: &str, id: &BlobId) -> bool {
        self.handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(handle)
            .is_some_and(|grant| &grant.id == id && grant.rendition == Rendition::Original)
    }

    pub(super) fn can_reuse_url(&self, url: &str, id: &BlobId) -> bool {
        !is_local_attachment_url(url)
            || local_handle(url)
                .is_some_and(|handle| self.authorize(handle, id) == Some(Rendition::Original))
    }

    fn authorize(&self, handle: &str, id: &BlobId) -> Option<Rendition> {
        self.handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(handle)
            .filter(|grant| {
                &grant.id == id
                    && grant.deadline > Instant::now()
                    && grant.expires_at_ms > now_epoch_ms()
            })
            .map(|grant| grant.rendition)
    }
}

pub(in crate::runtime) fn is_local_attachment_url(url: &str) -> bool {
    url.starts_with(local_blob_protocol_origin())
}

fn local_handle(path: &str) -> Option<&str> {
    let (_, query) = path.split_once('?')?;
    query.strip_prefix("handle=")
}

impl SharedRuntime {
    pub(in crate::runtime) fn attachment_url(
        &self,
        generation: u64,
        receipt: &BlobPresignReceipt,
    ) -> Result<String> {
        let session = self
            .session
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = session
            .as_ref()
            .filter(|s| {
                s.generation == generation
                    && self.is_current_session(generation)
                    && !s.cancel.is_cancelled()
            })
            .ok_or(HomieError::NotConnected)?;
        Ok(current
            .blob_urls
            .resolve_attachment_url(&current.client.active_endpoint(), receipt))
    }
}

/// HTTP response payload produced for Homie's local `om-blob` Tauri URI scheme protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolBlobResponse {
    /// HTTP status code (`200`, `206`, `400`, `403`, `404`, `405`, `416`, `502`, `503`).
    pub status: u16,
    /// Canonical MIME `Content-Type` header value.
    pub content_type: String,
    /// Optional RFC 9110 `Content-Range` header value (`206` or `416`).
    pub content_range: Option<String>,
    /// Optional `Content-Length` header value (for `HEAD`, `200`, and `206`).
    pub content_length: Option<u64>,
    /// Whether `Accept-Ranges: bytes` should be emitted.
    pub accept_ranges: bool,
    /// Raw response body bytes (always empty for `HEAD`).
    pub body: Vec<u8>,
}

impl ProtocolBlobResponse {
    fn error(status: u16, message: impl Into<String>) -> Self {
        let body = message.into().into_bytes();
        let len = u64::try_from(body.len()).unwrap_or(u64::MAX);
        Self {
            status,
            content_type: "text/plain; charset=utf-8".to_owned(),
            content_range: None,
            content_length: Some(len),
            accept_ranges: false,
            body,
        }
    }

    fn range_not_satisfiable(total_bytes: u64) -> Self {
        Self {
            status: 416,
            content_type: "text/plain; charset=utf-8".to_owned(),
            content_range: Some(format!("bytes */{total_bytes}")),
            content_length: Some(0),
            accept_ranges: true,
            body: Vec::new(),
        }
    }
}

/// Result of parsing a single RFC 9110 HTTP `Range: bytes=...` header against a known blob size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolByteRangeOutcome {
    /// No valid `bytes=` single-range request (serve full `200 OK`).
    Full,
    /// Satisfiable inclusive byte range `[start, end]`.
    Range {
        /// Inclusive start byte offset.
        start: u64,
        /// Inclusive end byte offset.
        end: u64,
    },
    /// Syntactically valid `bytes=` range that does not overlap `[0, total_bytes)`.
    Unsatisfiable,
}

/// Strictly validates a local `om-blob` request path and extracts its content-addressed [`BlobId`].
///
/// Only `/v1/blobs/sha256:<64-lowercase-hex>` (or `WebView` percent-encoded `sha256%3A<64-hex>`)
/// is permitted; any traversal, extra path segments, or non-`sha256` identifiers are rejected.
pub fn parse_protocol_blob_id(raw_path: &str) -> std::result::Result<BlobId, &'static str> {
    let path_only = raw_path.split('?').next().unwrap_or(raw_path);
    let Some(segment) = path_only.strip_prefix(PROTOCOL_BLOB_PATH_PREFIX) else {
        return Err("invalid blob protocol path");
    };
    if segment.is_empty()
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains("..")
    {
        return Err("invalid blob identifier segment");
    }
    let digest = segment
        .strip_prefix("sha256:")
        .or_else(|| segment.strip_prefix("sha256%3A"))
        .or_else(|| segment.strip_prefix("sha256%3a"))
        .ok_or("blob protocol requires sha256 content-addressed id")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err("blob sha256 digest must be 64 lowercase hex characters");
    }
    BlobId::new(format!("sha256:{digest}")).map_err(|_| "invalid blob id")
}

/// Parses an optional HTTP `Range` header against `total_bytes` for progressive media playback.
#[must_use]
pub fn parse_protocol_byte_range(
    range_header: Option<&str>,
    total_bytes: u64,
) -> ProtocolByteRangeOutcome {
    let Some(header) = range_header else {
        return ProtocolByteRangeOutcome::Full;
    };
    match ByteRange::parse_with_open_end_limit(
        header,
        total_bytes,
        PROTOCOL_OPEN_RANGE_MAX_CHUNK_BYTES,
    ) {
        Ok(ByteRange { start, end }) => ProtocolByteRangeOutcome::Range { start, end },
        Err(GatewayError::RangeNotSatisfiable { .. }) => ProtocolByteRangeOutcome::Unsatisfiable,
        // A WebView may request multiple ranges. Fall back to a full response for unsupported syntax.
        Err(_) => ProtocolByteRangeOutcome::Full,
    }
}

/// Formats a direct presigned URL or the unbound path of an Iroh attachment.
/// An unbound path cannot authorize a local request. Use [`HomieRuntime::presign_blob`]
/// for a renderable URL tied to the active session.
pub fn resolve_presigned_url(base_endpoint: &str, url_path: &str) -> String {
    if proto::is_iroh_endpoint(base_endpoint) {
        let path_without_query = url_path.split('?').next().unwrap_or(url_path);
        let origin = local_blob_protocol_origin();
        if path_without_query.starts_with('/') {
            return format!("{origin}{path_without_query}");
        }
        return format!("{origin}/{path_without_query}");
    }
    let trimmed_base = base_endpoint.trim_end_matches('/');
    if url_path.starts_with('/') {
        format!("{trimmed_base}{url_path}")
    } else {
        format!("{trimmed_base}/{url_path}")
    }
}

const fn local_blob_protocol_origin() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "http://om-blob.localhost"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "om-blob://localhost"
    }
}

impl HomieRuntime {
    /// Issue only a local capability. Neither direct nor Iroh previews expose a
    /// presign receipt to the `WebView`, and neither can be renewed as an original.
    pub fn blob_preview_url(&self, input: &BlobPreviewInput) -> Result<String> {
        let session = self.blob_session(Some(&input.session))?;
        let id = super::parse_blob_id(&input.blob_id)?;
        if !proto::id::is_valid_sha256_digest(id.as_str()) {
            return Err(HomieError::InvalidArgument("invalid preview source".into()));
        }
        let kind = match input.size {
            PreviewSize::Thumbnail => BlobPreview::Thumbnail,
            PreviewSize::Viewer => BlobPreview::Viewer,
        };
        let expiry = now_epoch_ms().saturating_add_unsigned(super::DEFAULT_PRESIGN_TTL_SECS * 1000);
        Ok(session
            .blob_urls
            .issue(&id, Rendition::Preview(kind), expiry))
    }

    /// Captures the current session's attachment resolver for native renderers.
    pub fn session_blob_urls(&self) -> Result<SessionBlobUrls> {
        Ok(self.active_session()?.blob_urls)
    }

    /// Serves a `WebView` `om-blob` custom URI scheme request (`GET` / `HEAD`, including HTTP
    /// `Range` seeking for `<audio>` / `<video>`) over the active authenticated [`OMachineClient`].
    pub async fn fetch_protocol_blob(
        &self,
        method: &str,
        raw_path: &str,
        range_header: Option<&str>,
    ) -> ProtocolBlobResponse {
        let mut response = self
            .serve_protocol_blob(method, raw_path, range_header)
            .await;
        if method.eq_ignore_ascii_case("HEAD") {
            response.body.clear();
        }
        response
    }

    async fn serve_protocol_blob(
        &self,
        method: &str,
        raw_path: &str,
        range_header: Option<&str>,
    ) -> ProtocolBlobResponse {
        let is_head = if method.eq_ignore_ascii_case("GET") {
            false
        } else if method.eq_ignore_ascii_case("HEAD") {
            true
        } else {
            return ProtocolBlobResponse::error(405, "method not allowed");
        };

        let blob_id = match parse_protocol_blob_id(raw_path) {
            Ok(id) => id,
            Err(msg) => return ProtocolBlobResponse::error(400, msg),
        };
        let Ok(session) = self.active_session() else {
            return ProtocolBlobResponse::error(503, "not connected to an O-Machine server");
        };
        let Some(handle) = local_handle(raw_path) else {
            return ProtocolBlobResponse::error(403, "missing local attachment handle");
        };
        let Some(rendition) = session
            .blob_urls
            .authorize(handle, &blob_id)
            .filter(|_| self.shared.is_current_session(session.generation))
        else {
            return ProtocolBlobResponse::error(403, "invalid or expired local attachment handle");
        };

        let download = async {
            match rendition {
                Rendition::Original => {
                    fetch_from_gateway(&session.client, &blob_id, is_head, range_header).await
                }
                Rendition::Preview(kind) => {
                    let slots = match kind {
                        BlobPreview::Thumbnail => &session.blob_urls.thumbnails,
                        BlobPreview::Viewer => &session.blob_urls.viewers,
                    };
                    let Ok(_slot) = slots.acquire().await else {
                        return ProtocolBlobResponse::error(503, "media unavailable");
                    };
                    if session.blob_urls.authorize(handle, &blob_id) != Some(rendition) {
                        return ProtocolBlobResponse::error(403, "preview expired");
                    }
                    fetch_preview(&session.client, &blob_id, kind).await
                }
            }
        };
        match session.cancel.run_until_cancelled(download).await {
            Some(response) if self.shared.is_current_session(session.generation) => response,
            _ => ProtocolBlobResponse::error(403, "attachment session has ended"),
        }
    }
}

// Never interpret an old server's original-file response as a preview. Verify
// encoded bounds in the SDK and the advertised pixel bounds before WebView decode.
async fn fetch_preview(
    client: &OMachineClient,
    id: &BlobId,
    kind: BlobPreview,
) -> ProtocolBlobResponse {
    let blobs = client.blobs();
    let unavailable = || ProtocolBlobResponse::error(404, "preview unavailable");
    match blobs.inspect(id).await {
        Ok(info) if info.supports_previews => {}
        Ok(_) => return unavailable(),
        Err(error) => return map_protocol_gateway_error(&error),
    }
    let image = match blobs.download_preview(id, kind).await {
        Ok(Some(data)) => data,
        Ok(None) => return unavailable(),
        Err(error) => return map_protocol_gateway_error(&error),
    };
    let format = match image.mime.as_str() {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        _ => return unavailable(),
    };
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&image.bytes), format);
    let limit = 1..=kind.max_edge();
    if !reader
        .into_dimensions()
        .is_ok_and(|(width, height)| limit.contains(&width) && limit.contains(&height))
    {
        return unavailable();
    }
    ProtocolBlobResponse {
        status: 200,
        content_type: image.mime,
        content_range: None,
        content_length: Some(image.bytes.len() as u64),
        accept_ranges: false,
        body: image.bytes.to_vec(),
    }
}

async fn fetch_from_gateway(
    client: &OMachineClient,
    blob_id: &BlobId,
    is_head: bool,
    range_header: Option<&str>,
) -> ProtocolBlobResponse {
    let blobs = client.blobs();

    if is_head {
        return match blobs.head(blob_id).await {
            Ok(meta) => ProtocolBlobResponse {
                status: 200,
                content_type: meta.mime,
                content_range: None,
                content_length: Some(meta.size_bytes),
                accept_ranges: true,
                body: Vec::new(),
            },
            Err(err) => map_protocol_gateway_error(&err),
        };
    }

    if range_header.is_some() {
        let meta = match blobs.head(blob_id).await {
            Ok(meta) => meta,
            Err(err) => return map_protocol_gateway_error(&err),
        };
        match parse_protocol_byte_range(range_header, meta.size_bytes) {
            ProtocolByteRangeOutcome::Unsatisfiable => {
                return ProtocolBlobResponse::range_not_satisfiable(meta.size_bytes);
            }
            ProtocolByteRangeOutcome::Range { start, end } => {
                if end.saturating_sub(start) >= DEFAULT_MAX_BLOB_UPLOAD_BYTES as u64 {
                    return ProtocolBlobResponse::error(413, "requested range too large");
                }
                return match blobs.download_range(blob_id, start, end).await {
                    Ok((slice, total_bytes)) => {
                        let body = Vec::from(slice);
                        let len = u64::try_from(body.len()).unwrap_or(u64::MAX);
                        let actual_end = start.saturating_add(len).saturating_sub(1);
                        ProtocolBlobResponse {
                            status: 206,
                            content_type: meta.mime,
                            content_range: Some(format!(
                                "bytes {start}-{actual_end}/{total_bytes}"
                            )),
                            content_length: Some(len),
                            accept_ranges: true,
                            body,
                        }
                    }
                    Err(err) => map_protocol_gateway_error(&err),
                };
            }
            ProtocolByteRangeOutcome::Full => {}
        }
    }

    match blobs
        .download_bounded(blob_id, DEFAULT_MAX_BLOB_UPLOAD_BYTES)
        .await
    {
        Ok(blob) => {
            let body = Vec::from(blob.bytes);
            let len = u64::try_from(body.len()).unwrap_or(u64::MAX);
            ProtocolBlobResponse {
                status: 200,
                content_type: blob.mime,
                content_range: None,
                content_length: Some(len),
                accept_ranges: true,
                body,
            }
        }
        Err(err) => map_protocol_gateway_error(&err),
    }
}

fn map_protocol_gateway_error(err: &GatewayError) -> ProtocolBlobResponse {
    match err {
        GatewayError::NotFound(msg) => ProtocolBlobResponse::error(404, msg.clone()),
        GatewayError::RangeNotSatisfiable { total_bytes } => {
            ProtocolBlobResponse::range_not_satisfiable(*total_bytes)
        }
        GatewayError::Unauthorized(msg) | GatewayError::Forbidden(msg) => {
            ProtocolBlobResponse::error(403, msg.clone())
        }
        GatewayError::PayloadTooLarge { .. } => {
            ProtocolBlobResponse::error(413, "attachment too large")
        }
        GatewayError::InvalidArgument(msg) => ProtocolBlobResponse::error(400, msg.clone()),
        _ => ProtocolBlobResponse::error(502, err.to_string()),
    }
}
