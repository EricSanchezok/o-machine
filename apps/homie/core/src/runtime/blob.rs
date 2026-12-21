// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 11 (`blob`): eager staged attachment compression & concurrent streaming uploads,
//! authenticated UTF-8 text preview, Chrome-style collision-free Downloads save, and cached native
//! OS opening shared identically across Foreground chat, specialist Bots, and Pet composers.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use proto::cancel::CancelToken;
use proto::control::BlobDisposition;
use proto::event::{BlobData, Part};
use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES};
use sdk::{GatewayError, OMachineClient};
use tokio::io::AsyncReadExt as _;

use crate::contract::{
    BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput,
    BlobPresignInput, BlobPresignOutput, BlobReadTextInput, BlobReadTextOutput,
    BlobStageUploadsInput, BlobUploadItem, BlobUploadStage, ChatPart, ConnectionState,
    DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES, HomieEvent, MAX_BLOB_TEXT_PREVIEW_BYTES,
};
use crate::error::{HomieError, Result};
use crate::runtime::chat::{
    DEFAULT_PRESIGN_TTL_SECS, detect_attachment_mime, resolve_presigned_url,
};
use crate::runtime::image_compress::{is_compressible_raster_mime, optimize_image_for_upload};
use crate::runtime::{HomieRuntime, RuntimeState, SharedRuntime};

pub(crate) const MAX_CONCURRENT_BLOB_UPLOADS: usize = 4;

const MAX_DOWNLOAD_FILENAME_BYTES: usize = 180;
const MAX_STAGED_BLOB_UPLOADS: usize = 128;
const MAX_COLLISION_ATTEMPTS: u32 = 999;
const MAX_BLOB_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BLOB_CACHE_BUCKETS: usize = 200;
const PROGRESS_EMIT_MIN_INTERVAL: Duration = Duration::from_millis(50);
const PROGRESS_EMIT_MIN_DELTA: f32 = 0.03;
const STREAM_PROGRESS_CEILING: f32 = 0.92;
const PRESIGN_PROGRESS_MARK: f32 = 0.95;
const PROTOCOL_BLOB_PATH_PREFIX: &str = "/v1/blobs/";
const PROTOCOL_OPEN_RANGE_MAX_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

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
    /// Raw response body bytes (empty for `HEAD` and error statuses).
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
    let Some(raw) = range_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return ProtocolByteRangeOutcome::Full;
    };
    let Some(spec) = raw
        .strip_prefix("bytes=")
        .or_else(|| raw.strip_prefix("BYTES="))
    else {
        return ProtocolByteRangeOutcome::Full;
    };
    let spec = spec.trim();
    if spec.is_empty() || spec.contains(',') {
        return ProtocolByteRangeOutcome::Full;
    }
    let Some((raw_start, raw_end)) = spec.split_once('-') else {
        return ProtocolByteRangeOutcome::Full;
    };
    let start_str = raw_start.trim();
    let end_str = raw_end.trim();

    if total_bytes == 0 {
        return ProtocolByteRangeOutcome::Unsatisfiable;
    }
    let last_byte = total_bytes - 1;

    if start_str.is_empty() {
        let Ok(suffix_len) = end_str.parse::<u64>() else {
            return ProtocolByteRangeOutcome::Full;
        };
        if suffix_len == 0 {
            return ProtocolByteRangeOutcome::Unsatisfiable;
        }
        let start = total_bytes.saturating_sub(suffix_len);
        return ProtocolByteRangeOutcome::Range {
            start,
            end: last_byte,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return ProtocolByteRangeOutcome::Full;
    };
    if start >= total_bytes {
        return ProtocolByteRangeOutcome::Unsatisfiable;
    }

    if end_str.is_empty() {
        let capped_end = start
            .saturating_add(PROTOCOL_OPEN_RANGE_MAX_CHUNK_BYTES - 1)
            .min(last_byte);
        return ProtocolByteRangeOutcome::Range {
            start,
            end: capped_end,
        };
    }

    let Ok(requested_end) = end_str.parse::<u64>() else {
        return ProtocolByteRangeOutcome::Full;
    };
    if requested_end < start {
        return ProtocolByteRangeOutcome::Unsatisfiable;
    }
    ProtocolByteRangeOutcome::Range {
        start,
        end: requested_end.min(last_byte),
    }
}

#[derive(Debug)]
pub(crate) struct StagedBlobUpload {
    pub(crate) item: BlobUploadItem,
    pub(crate) canonical_path: PathBuf,
    pub(crate) session_gen: u64,
    pub(crate) presigned_expires_at_ms: Option<i64>,
    pub(crate) attempt_gen: u64,
    pub(crate) cancel: CancelToken,
}

/// Verified ready attachments resolved from staged `upload_ids` for zero-wait message dispatch.
#[derive(Debug, Default)]
pub(crate) struct ResolvedReadyUploads {
    /// Protocol `Part::Blob` references to transmit to `oms`.
    pub(crate) proto_parts: Vec<Part>,
    /// Optimistic UI `ChatPart::Attachment` items (with presigned URLs when available).
    pub(crate) ui_parts: Vec<ChatPart>,
    /// Newly minted `(blob_id, full_presigned_url, expires_at_ms)` tuples for local cache warming.
    pub(crate) presigned: Vec<(String, String, i64)>,
}

struct UploadWorkerJob {
    seq: u64,
    attempt_gen: u64,
    canonical_path: PathBuf,
    client: OMachineClient,
    session_gen: u64,
    session_cancel: CancelToken,
    cancel: CancelToken,
}

impl HomieRuntime {
    /// Returns all currently tracked staged composer attachment uploads in insertion order.
    pub fn blob_upload_snapshot(&self) -> Vec<BlobUploadItem> {
        self.shared.read_state().blob_upload_snapshot()
    }

    /// Validates approved local paths, registers them immediately in `RuntimeState.blob_uploads`,
    /// emits `HomieEvent::BlobUploadsChanged`, and launches concurrent background image
    /// compression + streaming upload workers.
    pub async fn stage_blob_uploads(
        &self,
        input: &BlobStageUploadsInput,
    ) -> Result<Vec<BlobUploadItem>> {
        let validated = self.validate_approved_upload_paths(&input.paths).await?;
        if validated.is_empty() {
            return Ok(Vec::new());
        }

        let active_session = self
            .active_session()
            .ok()
            .filter(|_| self.shared.read_state().connection == ConnectionState::Connected);
        let prepared_entries = inspect_staged_files(validated, active_session.is_some()).await;

        let mut created_items = Vec::with_capacity(prepared_entries.len());
        let mut jobs = Vec::with_capacity(prepared_entries.len());
        let snapshot = {
            let mut guard = self.shared.write_state();
            let current_session_gen = self
                .shared
                .session_gen
                .load(std::sync::atomic::Ordering::Acquire);
            for inspected in prepared_entries {
                let seq = self.shared.next_upload_seq();
                let cancel = CancelToken::new();
                let (stage, error) = match inspected.immediate_error {
                    Some(msg) => (BlobUploadStage::Failed, Some(msg)),
                    None => (BlobUploadStage::Preparing, None),
                };
                let item = BlobUploadItem {
                    upload_id: format!("upl_{seq}"),
                    local_path: inspected.raw_path,
                    name: inspected.display_name,
                    mime: inspected.initial_mime,
                    is_image: inspected.is_image,
                    stage,
                    progress: 0.0,
                    original_bytes: inspected.original_bytes,
                    uploaded_bytes: None,
                    blob_id: None,
                    presigned_url: None,
                    error,
                };
                let session_gen = active_session
                    .as_ref()
                    .map_or(current_session_gen, |s| s.generation);
                if stage == BlobUploadStage::Preparing
                    && let Some(ref session) = active_session
                {
                    jobs.push(UploadWorkerJob {
                        seq,
                        attempt_gen: 1,
                        canonical_path: inspected.canonical.clone(),
                        client: session.client.clone(),
                        session_gen: session.generation,
                        session_cancel: session.cancel.clone(),
                        cancel: cancel.clone(),
                    });
                }
                created_items.push(item.clone());
                guard.blob_uploads.insert(
                    seq,
                    StagedBlobUpload {
                        item,
                        canonical_path: inspected.canonical,
                        session_gen,
                        presigned_expires_at_ms: None,
                        attempt_gen: 1,
                        cancel,
                    },
                );
            }
            evict_excess_staged_uploads(&mut guard.blob_uploads, MAX_STAGED_BLOB_UPLOADS);
            guard.blob_upload_snapshot()
        };

        self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        for job in jobs {
            spawn_staged_upload_worker(Arc::clone(&self.shared), job);
        }
        Ok(created_items)
    }

    async fn validate_approved_upload_paths(
        &self,
        raw_paths: &[String],
    ) -> Result<Vec<(String, PathBuf)>> {
        let mut validated = Vec::with_capacity(raw_paths.len());
        for raw_path in raw_paths {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canonical = tokio::fs::canonicalize(Path::new(trimmed))
                .await
                .map_err(|_| {
                    HomieError::InvalidArgument(
                        "attachment file is unavailable or was not approved by user selection"
                            .to_owned(),
                    )
                })?;
            if !self.shared.is_attachment_path_approved(&canonical) {
                return Err(HomieError::InvalidArgument(
                    "attachment path was not approved via native file picker or drag-and-drop"
                        .to_owned(),
                ));
            }
            validated.push((trimmed.to_owned(), canonical));
        }
        Ok(validated)
    }

    /// Immediately cancels an in-flight or staged attachment upload and removes it from staging.
    pub fn cancel_blob_upload(&self, upload_id: &str) {
        let Some(seq) = parse_upload_seq(upload_id) else {
            return;
        };
        let removed_and_snap = {
            let mut guard = self.shared.write_state();
            guard
                .blob_uploads
                .remove(&seq)
                .map(|entry| (entry.cancel, guard.blob_upload_snapshot()))
        };
        if let Some((cancel, snapshot)) = removed_and_snap {
            cancel.cancel();
            self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        }
    }

    /// Retries a failed staged attachment upload in place, preserving its `upload_id` and order.
    pub fn retry_blob_upload(&self, upload_id: &str) -> Result<BlobUploadItem> {
        let seq = parse_upload_seq(upload_id).ok_or_else(|| {
            HomieError::InvalidArgument("invalid attachment upload ID".to_owned())
        })?;
        let active_session = self
            .active_session()
            .ok()
            .filter(|_| self.shared.read_state().connection == ConnectionState::Connected);

        let Some(session) = active_session else {
            let (item, snapshot) = {
                let mut guard = self.shared.write_state();
                let Some(entry) = guard.blob_uploads.get_mut(&seq) else {
                    return Err(HomieError::InvalidArgument(
                        "attachment upload was not found or already removed".to_owned(),
                    ));
                };
                entry.item.stage = BlobUploadStage::Failed;
                entry.item.progress = 0.0;
                entry.item.error = Some("当前未连接到 O-Machine，连接后可点击重试".to_owned());
                (entry.item.clone(), guard.blob_upload_snapshot())
            };
            self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
            return Ok(item);
        };

        let (item, snapshot, prev_cancel, job) = {
            let mut guard = self.shared.write_state();
            let Some(entry) = guard.blob_uploads.get_mut(&seq) else {
                return Err(HomieError::InvalidArgument(
                    "attachment upload was not found or already removed".to_owned(),
                ));
            };
            let old_cancel = std::mem::replace(&mut entry.cancel, CancelToken::new());
            entry.attempt_gen = entry.attempt_gen.saturating_add(1);
            entry.session_gen = session.generation;
            entry.presigned_expires_at_ms = None;
            entry.item.stage = BlobUploadStage::Preparing;
            entry.item.progress = 0.0;
            entry.item.uploaded_bytes = None;
            entry.item.blob_id = None;
            entry.item.presigned_url = None;
            entry.item.error = None;

            let job = UploadWorkerJob {
                seq,
                attempt_gen: entry.attempt_gen,
                canonical_path: entry.canonical_path.clone(),
                client: session.client.clone(),
                session_gen: session.generation,
                session_cancel: session.cancel.clone(),
                cancel: entry.cancel.clone(),
            };
            let item = entry.item.clone();
            let snap = guard.blob_upload_snapshot();
            (item, snap, old_cancel, job)
        };

        prev_cancel.cancel();
        self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        spawn_staged_upload_worker(Arc::clone(&self.shared), job);
        Ok(item)
    }

    /// Reads a bounded UTF-8 text slice of a server blob over the authenticated Blob Plane for
    /// in-app document/code/CSV preview, stripping an optional UTF-8 BOM (`\u{feff}`) and cleanly
    /// avoiding mid-codepoint truncation at the range boundary.
    pub async fn read_blob_text(&self, input: &BlobReadTextInput) -> Result<BlobReadTextOutput> {
        let blob_id = parse_blob_id(&input.blob_id)?;
        let cap = input
            .max_bytes
            .unwrap_or(DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES)
            .clamp(1, MAX_BLOB_TEXT_PREVIEW_BYTES);
        let client = self.active_session()?.client;

        let (bytes, total_bytes) = match client.blobs().download_range(&blob_id, 0, cap - 1).await {
            Ok(pair) => pair,
            Err(GatewayError::RangeNotSatisfiable { total_bytes: 0 }) => (Bytes::new(), 0),
            Err(err) => return Err(err.into()),
        };

        let fetched_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let truncated = total_bytes > fetched_len;
        let decode_slice = if truncated {
            trim_incomplete_utf8_tail(&bytes)
        } else {
            &bytes
        };
        let raw_text = String::from_utf8_lossy(decode_slice);
        let text = raw_text
            .strip_prefix('\u{feff}')
            .unwrap_or(raw_text.as_ref())
            .to_owned();

        Ok(BlobReadTextOutput {
            blob_id: blob_id.as_str().to_owned(),
            text,
            total_bytes,
            truncated,
        })
    }

    /// Downloads a server blob directly into the user's configured download directory using
    /// Chrome-style atomic collision-free naming (`report.md`, `report (1).md`, ...).
    pub async fn download_blob(&self, input: &BlobDownloadInput) -> Result<BlobDownloadOutput> {
        let blob_id = parse_blob_id(&input.blob_id)?;
        let client = self.active_session()?.client;
        let blob = client.blobs().download(&blob_id).await?;

        let effective_name = input.suggested_name.as_deref().or(blob.name.as_deref());
        let effective_mime = input.mime.as_deref().or(Some(blob.mime.as_str()));
        let sanitized = sanitize_download_filename(effective_name, effective_mime);
        let download_dir = self.resolved_download_dir();
        let byte_len = u64::try_from(blob.bytes.len()).unwrap_or(u64::MAX);
        let payload = blob.bytes;

        let (saved_path, file_name) = tokio::task::spawn_blocking(move || {
            allocate_and_write_unique_file(&download_dir, &sanitized, &payload)
        })
        .await
        .map_err(|err| HomieError::Store(format!("download worker panicked: {err}")))??;

        Ok(BlobDownloadOutput {
            saved_path: saved_path.display().to_string(),
            file_name,
            byte_len,
        })
    }

    /// Materializes a server blob into Homie's content-addressed local cache
    /// (`<homie_dir>/cache/blobs/<hash_prefix>/<sanitized_name>`) for native OS preview, reusing
    /// the cached file immediately when already present on disk.
    pub async fn prepare_native_blob_file(
        &self,
        input: &BlobOpenNativeInput,
    ) -> Result<BlobOpenNativeOutput> {
        let blob_id = parse_blob_id(&input.blob_id)?;
        let cache_root = self.shared.store.layout().blob_cache_dir().to_path_buf();
        let cache_bucket = cache_root.join(blob_cache_key(&blob_id));

        if let Some(suggested) = input.suggested_name.as_deref() {
            let pre_name = sanitize_download_filename(Some(suggested), input.mime.as_deref());
            let cached_path = cache_bucket.join(&pre_name);
            if tokio::fs::symlink_metadata(&cached_path)
                .await
                .is_ok_and(|meta| meta.file_type().is_file())
            {
                return Ok(BlobOpenNativeOutput {
                    opened_path: cached_path.display().to_string(),
                });
            }
        }

        let client = self.active_session()?.client;
        let blob = client.blobs().download(&blob_id).await?;
        let effective_name = input.suggested_name.as_deref().or(blob.name.as_deref());
        let effective_mime = input.mime.as_deref().or(Some(blob.mime.as_str()));
        let sanitized = sanitize_download_filename(effective_name, effective_mime);
        let target_path = cache_bucket.join(&sanitized);
        let payload = blob.bytes;

        let written_path = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
            std::fs::create_dir_all(&cache_bucket)?;
            host::fs::write_bytes_atomic(&target_path, &payload)
                .map_err(|err| HomieError::Store(format!("write cached blob failed: {err}")))?;
            prune_blob_cache_dir(&cache_root, MAX_BLOB_CACHE_BYTES, MAX_BLOB_CACHE_BUCKETS);
            Ok(target_path)
        })
        .await
        .map_err(|err| HomieError::Store(format!("blob cache worker panicked: {err}")))??;

        Ok(BlobOpenNativeOutput {
            opened_path: written_path.display().to_string(),
        })
    }

    /// Mints (or returns a fresh cached) short-lived inline presigned download URL for any
    /// content-addressed `BlobId`, updating matching chat/Bot attachment caches in place.
    pub async fn presign_blob(&self, input: &BlobPresignInput) -> Result<BlobPresignOutput> {
        let session = self.active_session()?;
        let blob_id = parse_blob_id(&input.blob_id)?;
        let blob_id_str = blob_id.as_str();

        if !input.force_refresh {
            let cached = {
                let guard = self.shared.read_state();
                guard.chat.cached_presigned_url(blob_id_str).or_else(|| {
                    guard
                        .bots
                        .active_open_thread()
                        .and_then(|thread| thread.cached_presigned_url(blob_id_str))
                })
            };
            if let Some((presigned_url, expires_at_ms)) = cached {
                return Ok(BlobPresignOutput {
                    blob_id: blob_id_str.to_owned(),
                    presigned_url,
                    expires_at_ms,
                });
            }
        }

        let receipt = session
            .client
            .blobs()
            .presign(
                &blob_id,
                Some(DEFAULT_PRESIGN_TTL_SECS),
                BlobDisposition::Inline,
            )
            .await?;
        let presigned_url =
            resolve_presigned_url(&session.client.active_endpoint(), &receipt.url_path);

        if self.shared.is_current_session(session.generation) {
            let mut guard = self.shared.write_state();
            guard
                .chat
                .record_presigned_url(blob_id_str, &presigned_url, receipt.expires_at_ms);
            if let Some(thread) = guard.bots.active_open_thread_mut() {
                thread.record_presigned_url(blob_id_str, &presigned_url, receipt.expires_at_ms);
            }
        }

        Ok(BlobPresignOutput {
            blob_id: blob_id_str.to_owned(),
            presigned_url,
            expires_at_ms: receipt.expires_at_ms,
        })
    }

    /// Serves a `WebView` `om-blob` custom URI scheme request (`GET` / `HEAD`, including HTTP
    /// `Range` seeking for `<audio>` / `<video>`) over the active authenticated [`OMachineClient`].
    pub async fn fetch_protocol_blob(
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
        let blobs = session.client.blobs();

        if is_head {
            return match blobs.head(&blob_id).await {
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
            let meta = match blobs.head(&blob_id).await {
                Ok(meta) => meta,
                Err(err) => return map_protocol_gateway_error(&err),
            };
            match parse_protocol_byte_range(range_header, meta.size_bytes) {
                ProtocolByteRangeOutcome::Unsatisfiable => {
                    return ProtocolBlobResponse::range_not_satisfiable(meta.size_bytes);
                }
                ProtocolByteRangeOutcome::Range { start, end } => {
                    return match blobs.download_range(&blob_id, start, end).await {
                        Ok((slice, total_bytes)) => {
                            let body = slice.to_vec();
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

        match blobs.download(&blob_id).await {
            Ok(blob) => {
                let body = blob.bytes.to_vec();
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

    /// Non-destructively validates that every `upload_id` exists in the active session and is in
    /// [`BlobUploadStage::Ready`], returning ready protocol and UI attachment parts.
    pub(crate) fn resolve_ready_uploads(
        &self,
        session_gen: u64,
        upload_ids: &[String],
    ) -> Result<ResolvedReadyUploads> {
        if upload_ids.is_empty() {
            return Ok(ResolvedReadyUploads::default());
        }
        let guard = self.shared.read_state();
        let mut out = ResolvedReadyUploads::default();
        for raw_id in upload_ids {
            let seq = parse_upload_seq(raw_id).ok_or_else(|| {
                HomieError::InvalidArgument(
                    "attachment upload ID is invalid or expired; please re-attach".to_owned(),
                )
            })?;
            let Some(entry) = guard.blob_uploads.get(&seq) else {
                return Err(HomieError::InvalidArgument(
                    "attachment upload is missing or expired; please re-attach".to_owned(),
                ));
            };
            if entry.session_gen != session_gen {
                return Err(HomieError::InvalidArgument(
                    "attachment belongs to a previous server session; please re-attach".to_owned(),
                ));
            }
            match entry.item.stage {
                BlobUploadStage::Preparing | BlobUploadStage::Uploading => {
                    return Err(HomieError::InvalidArgument(
                        "wait until all attachments finish uploading before sending".to_owned(),
                    ));
                }
                BlobUploadStage::Failed => {
                    return Err(HomieError::InvalidArgument(
                        "remove or retry failed attachments before sending".to_owned(),
                    ));
                }
                BlobUploadStage::Ready => {
                    let raw_blob_id = entry.item.blob_id.as_deref().ok_or_else(|| {
                        HomieError::InvalidArgument("ready attachment missing blob ID".to_owned())
                    })?;
                    let blob_id = parse_blob_id(raw_blob_id)?;
                    let name = Some(entry.item.name.clone()).filter(|s| !s.is_empty());
                    let now_ms = i64::try_from(
                        SystemTime::now()
                            .duration_since(SystemTime::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis(),
                    )
                    .unwrap_or(i64::MAX);
                    let fresh_url = match (
                        entry.item.presigned_url.as_ref(),
                        entry.presigned_expires_at_ms,
                    ) {
                        (Some(url), Some(exp)) if exp > now_ms => {
                            out.presigned
                                .push((blob_id.as_str().to_owned(), url.clone(), exp));
                            Some(url.clone())
                        }
                        _ => None,
                    };
                    out.proto_parts.push(Part::Blob {
                        id: blob_id.clone(),
                        mime: entry.item.mime.clone(),
                        name: name.clone(),
                    });
                    out.ui_parts.push(ChatPart::Attachment {
                        blob_id: blob_id.as_str().to_owned(),
                        mime: entry.item.mime.clone(),
                        name,
                        presigned_url: fresh_url,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Removes successfully dispatched staged uploads from `RuntimeState.blob_uploads` and emits
    /// the updated snapshot.
    pub(crate) fn consume_ready_uploads(&self, upload_ids: &[String]) {
        if upload_ids.is_empty() {
            return;
        }
        let mut removed_cancels = Vec::new();
        let maybe_snapshot = {
            let mut guard = self.shared.write_state();
            let mut changed = false;
            for raw_id in upload_ids {
                if let Some(seq) = parse_upload_seq(raw_id)
                    && let Some(entry) = guard.blob_uploads.remove(&seq)
                {
                    removed_cancels.push(entry.cancel);
                    changed = true;
                }
            }
            changed.then(|| guard.blob_upload_snapshot())
        };
        for cancel in removed_cancels {
            cancel.cancel();
        }
        if let Some(snapshot) = maybe_snapshot {
            self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        }
    }
}

struct InspectedStagedFile {
    raw_path: String,
    canonical: PathBuf,
    display_name: String,
    initial_mime: String,
    is_image: bool,
    original_bytes: u64,
    immediate_error: Option<String>,
}

async fn inspect_staged_files(
    validated: Vec<(String, PathBuf)>,
    connected: bool,
) -> Vec<InspectedStagedFile> {
    let max_bytes = DEFAULT_MAX_BLOB_UPLOAD_BYTES;
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut out = Vec::with_capacity(validated.len());
    for (raw_path, canonical) in validated {
        let meta = tokio::fs::metadata(&canonical).await.ok();
        let is_file = meta.as_ref().is_some_and(std::fs::Metadata::is_file);
        let original_bytes = meta.as_ref().map_or(0, std::fs::Metadata::len);
        let display_name = canonical
            .file_name()
            .and_then(|s| s.to_str())
            .map_or_else(|| "attachment".to_owned(), str::to_owned);
        let initial_mime = detect_attachment_mime(&canonical, &[]);
        let is_image = is_compressible_raster_mime(&initial_mime);
        let immediate_error = if !is_file {
            Some("仅支持上传常规文件".to_owned())
        } else if original_bytes > max_bytes_u64 {
            Some(format!("附件超过 {} MiB 上限", max_bytes / (1024 * 1024)))
        } else if !connected {
            Some("当前未连接到 O-Machine，连接后可点击重试".to_owned())
        } else {
            None
        };
        out.push(InspectedStagedFile {
            raw_path,
            canonical,
            display_name,
            initial_mime,
            is_image,
            original_bytes,
            immediate_error,
        });
    }
    out
}

fn spawn_staged_upload_worker(shared: Arc<SharedRuntime>, job: UploadWorkerJob) {
    tokio::spawn(async move {
        let permit = tokio::select! {
            () = job.cancel.cancelled() => return,
            () = job.session_cancel.cancelled() => return,
            res = Arc::clone(&shared.blob_upload_sem).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => return,
            },
        };
        let _permit = permit;
        run_staged_upload_pipeline(shared, job).await;
    });
}

async fn run_staged_upload_pipeline(shared: Arc<SharedRuntime>, job: UploadWorkerJob) {
    if is_job_stale(&shared, &job) {
        return;
    }

    let max_bytes = DEFAULT_MAX_BLOB_UPLOAD_BYTES;
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let prepared =
        match prepare_local_file(&job.canonical_path, max_bytes, max_bytes_u64, &job).await {
            Ok(Some(payload)) if !is_job_stale(&shared, &job) => payload,
            Ok(_) => return,
            Err(err) => {
                if !is_job_stale(&shared, &job) {
                    mark_upload_failed(&shared, &job, err);
                }
                return;
            }
        };

    let upload_byte_len = u64::try_from(prepared.bytes.len()).unwrap_or(u64::MAX);
    let prepared_mime = prepared.mime.clone();
    let prepared_name = prepared.name.clone();
    update_upload_if_current(&shared, &job, |entry| {
        entry.item.stage = BlobUploadStage::Uploading;
        entry.item.progress = 0.0;
        entry.item.mime.clone_from(&prepared_mime);
        if let Some(ref next_name) = prepared_name {
            entry.item.name.clone_from(next_name);
        }
        entry.item.uploaded_bytes = Some(upload_byte_len);
        entry.item.error = None;
    });

    let Some(receipt) = stream_upload_payload(&shared, &job, prepared).await else {
        return;
    };
    finalize_staged_upload(&shared, &job, receipt).await;
}

async fn stream_upload_payload(
    shared: &Arc<SharedRuntime>,
    job: &UploadWorkerJob,
    prepared: crate::runtime::image_compress::PreparedBlobPayload,
) -> Option<sdk::BlobUploadReceipt> {
    let throttle = Arc::new(Mutex::new((
        Instant::now()
            .checked_sub(PROGRESS_EMIT_MIN_INTERVAL)
            .unwrap_or_else(Instant::now),
        -1.0_f32,
    )));
    let cb_shared = Arc::clone(shared);
    let cb_seq = job.seq;
    let cb_attempt = job.attempt_gen;
    let cb_session = job.session_gen;
    let cb_cancel = job.cancel.clone();
    let cb_session_cancel = job.session_cancel.clone();

    let blobs = job.client.blobs();
    let upload_fut = blobs.upload_with_progress(
        BlobData::new(prepared.mime, prepared.name, prepared.bytes),
        move |sent, total| {
            if cb_cancel.is_cancelled()
                || cb_session_cancel.is_cancelled()
                || !cb_shared.is_current_session(cb_session)
            {
                return;
            }
            let mapped = compute_stream_progress(sent, total);
            let should_emit = {
                let mut state = throttle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let now = Instant::now();
                if sent == total
                    || state.1 < 0.0
                    || (mapped - state.1) >= PROGRESS_EMIT_MIN_DELTA
                    || now.duration_since(state.0) >= PROGRESS_EMIT_MIN_INTERVAL
                {
                    *state = (now, mapped);
                    true
                } else {
                    false
                }
            };
            if should_emit {
                let snapshot = {
                    let mut guard = cb_shared.write_state();
                    if let Some(entry) = guard.blob_uploads.get_mut(&cb_seq)
                        && entry.attempt_gen == cb_attempt
                        && entry.item.stage == BlobUploadStage::Uploading
                    {
                        entry.item.progress = mapped.max(entry.item.progress);
                        Some(guard.blob_upload_snapshot())
                    } else {
                        None
                    }
                };
                if let Some(snap) = snapshot {
                    cb_shared.emit(HomieEvent::BlobUploadsChanged(snap));
                }
            }
        },
    );

    let outcome = tokio::select! {
        () = job.cancel.cancelled() => return None,
        () = job.session_cancel.cancelled() => return None,
        res = upload_fut => res,
    };
    if is_job_stale(shared, job) {
        return None;
    }
    match outcome {
        Ok(receipt) => Some(receipt),
        Err(err) => {
            mark_upload_failed(shared, job, err.to_string());
            None
        }
    }
}

async fn finalize_staged_upload(
    shared: &Arc<SharedRuntime>,
    job: &UploadWorkerJob,
    receipt: sdk::BlobUploadReceipt,
) {
    update_upload_if_current(shared, job, |entry| {
        entry.item.progress = PRESIGN_PROGRESS_MARK;
    });

    let blobs = job.client.blobs();
    let presign_fut = blobs.presign(
        &receipt.id,
        Some(DEFAULT_PRESIGN_TTL_SECS),
        BlobDisposition::Inline,
    );
    let presigned = tokio::select! {
        () = job.cancel.cancelled() => return,
        () = job.session_cancel.cancelled() => return,
        res = presign_fut => match res {
            Ok(ticket) => Some((
                resolve_presigned_url(&job.client.active_endpoint(), &ticket.url_path),
                ticket.expires_at_ms,
            )),
            Err(err) => {
                tracing::debug!(error = %err, blob_id = %receipt.id, "staged upload presign skipped");
                None
            }
        },
    };
    if is_job_stale(shared, job) {
        return;
    }

    update_upload_if_current(shared, job, |entry| {
        entry.item.stage = BlobUploadStage::Ready;
        entry.item.progress = 1.0;
        entry.item.blob_id = Some(receipt.id.as_str().to_owned());
        entry.item.mime.clone_from(&receipt.mime);
        if let Some(ref receipt_name) = receipt.name {
            entry.item.name.clone_from(receipt_name);
        }
        entry.item.uploaded_bytes = Some(receipt.size_bytes);
        if let Some((ref url, exp)) = presigned {
            entry.item.presigned_url = Some(url.clone());
            entry.presigned_expires_at_ms = Some(exp);
        }
        entry.item.error = None;
    });
}

fn compute_stream_progress(sent: u64, total: u64) -> f32 {
    if total == 0 {
        return STREAM_PROGRESS_CEILING;
    }
    let permille = u128::from(sent.min(total))
        .saturating_mul(1_000)
        .checked_div(u128::from(total))
        .unwrap_or(1_000);
    let clamped = u16::try_from(permille).unwrap_or(1_000).min(1_000);
    (f32::from(clamped) / 1_000.0) * STREAM_PROGRESS_CEILING
}

async fn prepare_local_file(
    canonical_path: &Path,
    max_bytes: usize,
    max_bytes_u64: u64,
    job: &UploadWorkerJob,
) -> std::result::Result<Option<crate::runtime::image_compress::PreparedBlobPayload>, String> {
    let meta = tokio::fs::symlink_metadata(canonical_path)
        .await
        .map_err(|err| format!("无法读取文件：{err}"))?;
    if !meta.file_type().is_file() {
        return Err("仅支持上传常规文件".to_owned());
    }
    if meta.len() > max_bytes_u64 {
        return Err(format!("附件超过 {} MiB 上限", max_bytes / (1024 * 1024)));
    }

    let read_fut = async {
        let file = tokio::fs::File::open(canonical_path)
            .await
            .map_err(|err| format!("无法打开文件：{err}"))?;
        let mut raw_bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take(max_bytes_u64.saturating_add(1))
            .read_to_end(&mut raw_bytes)
            .await
            .map_err(|err| format!("读取文件失败：{err}"))?;
        if raw_bytes.len() > max_bytes {
            return Err(format!("附件超过 {} MiB 上限", max_bytes / (1024 * 1024)));
        }
        Ok(raw_bytes)
    };
    let raw_bytes = tokio::select! {
        () = job.cancel.cancelled() => return Ok(None),
        () = job.session_cancel.cancelled() => return Ok(None),
        res = read_fut => res?,
    };

    let detected_mime = detect_attachment_mime(canonical_path, &raw_bytes);
    let file_name = canonical_path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned);

    let bytes = Bytes::from(raw_bytes);
    if !is_compressible_raster_mime(&detected_mime) {
        return Ok(Some(crate::runtime::image_compress::PreparedBlobPayload {
            bytes,
            mime: detected_mime,
            name: file_name,
            compressed: false,
        }));
    }

    let compress_task = tokio::task::spawn_blocking(move || {
        optimize_image_for_upload(bytes, &detected_mime, file_name)
    });
    tokio::select! {
        () = job.cancel.cancelled() => Ok(None),
        () = job.session_cancel.cancelled() => Ok(None),
        res = compress_task => res
            .map(Some)
            .map_err(|err| format!("图片压缩任务异常：{err}")),
    }
}

fn is_job_stale(shared: &SharedRuntime, job: &UploadWorkerJob) -> bool {
    if job.cancel.is_cancelled()
        || job.session_cancel.is_cancelled()
        || !shared.is_current_session(job.session_gen)
    {
        return true;
    }
    let guard = shared.read_state();
    !is_current_attempt(&guard, job.seq, job.attempt_gen)
}

fn is_current_attempt(state: &RuntimeState, seq: u64, attempt_gen: u64) -> bool {
    state
        .blob_uploads
        .get(&seq)
        .is_some_and(|entry| entry.attempt_gen == attempt_gen)
}

fn update_upload_if_current(
    shared: &SharedRuntime,
    job: &UploadWorkerJob,
    mutate: impl FnOnce(&mut StagedBlobUpload),
) {
    let snapshot = {
        let mut guard = shared.write_state();
        if let Some(entry) = guard.blob_uploads.get_mut(&job.seq)
            && entry.attempt_gen == job.attempt_gen
        {
            mutate(entry);
            Some(guard.blob_upload_snapshot())
        } else {
            None
        }
    };
    if let Some(snap) = snapshot {
        shared.emit(HomieEvent::BlobUploadsChanged(snap));
    }
}

fn mark_upload_failed(shared: &SharedRuntime, job: &UploadWorkerJob, message: String) {
    update_upload_if_current(shared, job, |entry| {
        entry.item.stage = BlobUploadStage::Failed;
        entry.item.progress = 0.0;
        entry.item.error = Some(message);
    });
}

fn parse_upload_seq(upload_id: &str) -> Option<u64> {
    upload_id.trim().strip_prefix("upl_")?.parse::<u64>().ok()
}

fn evict_excess_staged_uploads(
    uploads: &mut std::collections::BTreeMap<u64, StagedBlobUpload>,
    max_entries: usize,
) {
    while uploads.len() > max_entries {
        let victim = uploads
            .iter()
            .find(|(_, entry)| {
                matches!(
                    entry.item.stage,
                    BlobUploadStage::Ready | BlobUploadStage::Failed
                )
            })
            .map(|(seq, _)| *seq)
            .or_else(|| uploads.keys().next().copied());
        let Some(seq) = victim else {
            break;
        };
        if let Some(removed) = uploads.remove(&seq) {
            removed.cancel.cancel();
        }
    }
}

/// Returns `true` when `path` carries a macOS executable/application package bundle suffix
/// (such as `.app`, `.workflow`, `.action`, `.pkg`, or `.bundle`).
#[must_use]
pub fn is_macos_package_bundle(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "app"
            | "workflow"
            | "action"
            | "pkg"
            | "mpkg"
            | "bundle"
            | "prefpane"
            | "qlgenerator"
            | "mdimporter"
            | "framework"
            | "plugin"
            | "xpc"
            | "kext"
            | "saver"
            | "wdgt"
            | "osax"
            | "appex"
            | "inetloc"
            | "webloc"
    )
}

/// Returns `true` when `path` has an extension on Homie's safe non-executable preview allowlist
/// (documents, PDF, media, plain text, or archives). Scripts, executables, shortcuts, HTML/SVG,
/// and macOS bundles return `false` so callers reveal them in the file manager instead of running
/// OS `open`/`ShellExecute`.
#[must_use]
pub fn is_safe_native_open_extension(path: &Path) -> bool {
    if is_macos_package_bundle(path) {
        return false;
    }
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "tif"
            | "tiff"
            | "ico"
            | "heic"
            | "heif"
            | "avif"
            | "mp3"
            | "wav"
            | "ogg"
            | "m4a"
            | "flac"
            | "aac"
            | "mp4"
            | "mov"
            | "webm"
            | "mkv"
            | "avi"
            | "pdf"
            | "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "log"
            | "rtf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "pages"
            | "numbers"
            | "key"
            | "epub"
            | "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "7z"
            | "rar"
    )
}

const fn is_bidi_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.trim_end_matches(['.', ' ']).to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes an attachment filename into a safe single path component across macOS, Linux, and
/// Windows, stripping `BiDi` overrides, escaping Windows reserved device names, clamping by UTF-8
/// byte length (leaving headroom for atomic temp and dedup suffixes), and deriving a fallback
/// name/extension from `mime` when absent.
#[must_use]
pub fn sanitize_download_filename(suggested: Option<&str>, mime: Option<&str>) -> String {
    let raw_leaf = suggested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.rsplit(['/', '\\']).find(|part| !part.is_empty()))
        .unwrap_or("");

    let mut cleaned: String = raw_leaf
        .chars()
        .filter(|ch| !is_bidi_format_char(*ch))
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();

    cleaned = cleaned
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned();

    let fallback_ext = mime.and_then(extension_for_mime);

    if cleaned.is_empty() {
        return match fallback_ext {
            Some(ext) => format!("attachment.{ext}"),
            None => "attachment".to_owned(),
        };
    }

    if !cleaned.contains('.')
        && let Some(ext) = fallback_ext
    {
        cleaned.push('.');
        cleaned.push_str(ext);
    }

    let mut clamped = clamp_filename_bytes(&cleaned, MAX_DOWNLOAD_FILENAME_BYTES);
    let (stem, ext) = split_filename_stem_ext(&clamped);
    if is_windows_reserved_stem(stem) {
        let prefixed = format!("_{clamped}");
        clamped = clamp_filename_bytes(&prefixed, MAX_DOWNLOAD_FILENAME_BYTES);
    } else if ext.is_none() && is_windows_reserved_stem(&clamped) {
        clamped = format!("_{clamped}");
    }
    clamped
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
        GatewayError::InvalidArgument(msg) => ProtocolBlobResponse::error(400, msg.clone()),
        _ => ProtocolBlobResponse::error(502, err.to_string()),
    }
}

fn parse_blob_id(raw: &str) -> Result<BlobId> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.'))
    {
        return Err(HomieError::InvalidArgument(format!(
            "invalid blob_id '{raw}'"
        )));
    }
    BlobId::new(trimmed).map_err(|err| HomieError::InvalidArgument(err.to_string()))
}

/// Evicts oldest-modified bucket directories inside `cache_root` until both `max_bytes` and
/// `max_buckets` bounds are satisfied.
pub fn prune_blob_cache_dir(cache_root: &Path, max_bytes: u64, max_buckets: usize) {
    let Ok(entries) = std::fs::read_dir(cache_root) else {
        return;
    };
    let mut buckets: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let path = entry.path();
        let (size, modified) = measure_cache_bucket(&path);
        total_bytes = total_bytes.saturating_add(size);
        buckets.push((path, size, modified));
    }

    if total_bytes <= max_bytes && buckets.len() <= max_buckets {
        return;
    }

    buckets.sort_by_key(|(_, _, modified)| *modified);
    let mut remaining = buckets.len();
    for (path, size, _) in buckets {
        if total_bytes <= max_bytes && remaining <= max_buckets {
            break;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(size);
            remaining = remaining.saturating_sub(1);
        }
    }
}

fn measure_cache_bucket(bucket: &Path) -> (u64, SystemTime) {
    let mut total: u64 = 0;
    let mut newest = std::fs::metadata(bucket)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    if let Ok(entries) = std::fs::read_dir(bucket) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                continue;
            }
            if let Ok(meta) = std::fs::symlink_metadata(entry.path()) {
                if meta.file_type().is_file() {
                    total = total.saturating_add(meta.len());
                }
                if let Ok(mtime) = meta.modified()
                    && mtime > newest
                {
                    newest = mtime;
                }
            }
        }
    }
    (total, newest)
}

fn blob_cache_key(blob_id: &BlobId) -> String {
    let raw = blob_id.as_str();
    let stripped = raw.strip_prefix("sha256:").unwrap_or(raw);
    let key: String = stripped
        .chars()
        .take(24)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if key.is_empty() {
        "blob".to_owned()
    } else {
        key
    }
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    let min_idx = bytes.len().saturating_sub(4);
    let mut lead_idx = bytes.len() - 1;
    while lead_idx > min_idx && (bytes[lead_idx] & 0xC0) == 0x80 {
        lead_idx -= 1;
    }
    let lead = bytes[lead_idx];
    let expected_len = match lead {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return bytes,
    };
    if bytes.len() - lead_idx < expected_len {
        &bytes[..lead_idx]
    } else {
        bytes
    }
}

fn allocate_and_write_unique_file(
    dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<(PathBuf, String)> {
    std::fs::create_dir_all(dir)?;
    let (stem, ext) = split_filename_stem_ext(filename);

    for attempt in 0..=MAX_COLLISION_ATTEMPTS {
        let candidate_name = if attempt == 0 {
            filename.to_owned()
        } else if let Some(ext_with_dot) = ext {
            format!("{stem} ({attempt}){ext_with_dot}")
        } else {
            format!("{stem} ({attempt})")
        };
        let candidate_path = dir.join(&candidate_name);

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate_path)
        {
            Ok(mut file) => {
                let write_res = (|| -> std::io::Result<()> {
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    Ok(())
                })();
                if let Err(err) = write_res {
                    drop(file);
                    let _ = std::fs::remove_file(&candidate_path);
                    return Err(HomieError::Io(err));
                }
                return Ok((candidate_path, candidate_name));
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(HomieError::Io(err)),
        }
    }

    Err(HomieError::Store(format!(
        "too many existing copies of '{filename}' in '{}'",
        dir.display()
    )))
}

fn split_filename_stem_ext(filename: &str) -> (&str, Option<&str>) {
    match filename.rfind('.') {
        Some(idx) if idx > 0 && idx < filename.len() - 1 => {
            (&filename[..idx], Some(&filename[idx..]))
        }
        _ => (filename, None),
    }
}

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> &str {
    if raw.len() <= max_bytes {
        return raw;
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    &raw[..end]
}

fn clamp_filename_bytes(filename: &str, max_bytes: usize) -> String {
    if filename.len() <= max_bytes {
        return filename.to_owned();
    }
    let (stem, ext) = split_filename_stem_ext(filename);
    let ext_str = ext.unwrap_or("");
    if !ext_str.is_empty() && ext_str.len() < max_bytes {
        let budget = max_bytes - ext_str.len();
        let kept_stem = truncate_utf8_bytes(stem, budget)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if kept_stem.is_empty() {
            format!("attachment{ext_str}")
        } else {
            format!("{kept_stem}{ext_str}")
        }
    } else {
        let kept = truncate_utf8_bytes(filename, max_bytes)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if kept.is_empty() {
            "attachment".to_owned()
        } else {
            kept.to_owned()
        }
    }
}

fn extension_for_mime(raw_mime: &str) -> Option<&'static str> {
    let base = raw_mime
        .split(';')
        .next()
        .map_or("", str::trim)
        .to_ascii_lowercase();
    match base.as_str() {
        "text/markdown" | "text/x-markdown" => Some("md"),
        "text/plain" => Some("txt"),
        "text/csv" => Some("csv"),
        "text/tab-separated-values" => Some("tsv"),
        "text/html" => Some("html"),
        "text/css" => Some("css"),
        "text/javascript" | "application/javascript" => Some("js"),
        "text/typescript" | "application/typescript" => Some("ts"),
        "text/xml" | "application/xml" => Some("xml"),
        "application/json" => Some("json"),
        "application/yaml" | "text/yaml" | "text/x-yaml" => Some("yaml"),
        "application/toml" | "text/toml" => Some("toml"),
        "application/pdf" => Some("pdf"),
        "application/zip" => Some("zip"),
        "application/gzip" => Some("gz"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/svg+xml" => Some("svg"),
        "video/mp4" => Some("mp4"),
        "video/quicktime" => Some("mov"),
        "video/webm" => Some("webm"),
        "audio/mpeg" => Some("mp3"),
        "audio/wav" => Some("wav"),
        "audio/ogg" => Some("ogg"),
        _ => None,
    }
}
