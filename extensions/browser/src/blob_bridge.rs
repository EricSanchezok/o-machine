// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary asset bridge transferring screenshots, PDFs, authenticated downloads, and form uploads
//! between `oms`'s `/v1/blobs` endpoint and `oms-ext-browser` with zero persistent temp-file leaks.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use proto::BlobId;
use proto::event::{BlobData, Part};
use rand::Rng as _;
use sdk::{CancelToken, OMachineClient};

use crate::backend::BackendUploadSource;
use crate::contract::{BrowserError, Result};
use crate::layout::{ensure_dir_0700, sanitize_upload_filename};

/// Metadata receipt returned after uploading bytes into `oms` `BlobStore`.
#[derive(Debug, Clone)]
pub struct UploadedBlob {
    /// Content-addressed `BlobId`.
    pub blob_id: String,
    /// Resolved MIME type.
    pub mime: String,
    /// Optional filename recorded with the blob.
    pub name: Option<String>,
    /// Exact byte size uploaded.
    pub size_bytes: u64,
    /// Multimodal [`Part::Blob`] ready to attach to tool results.
    pub part: Part,
}

/// Downloaded blob payload fetched from `oms` `BlobStore`.
#[derive(Debug, Clone)]
pub struct FetchedBlob {
    /// Raw bytes.
    pub bytes: Bytes,
    /// MIME type reported by `BlobStore`.
    pub mime: String,
    /// Optional filename recorded in `BlobStore`.
    pub name: Option<String>,
}

/// Minimal async transport seam for `/v1/blobs` (implemented for [`OMachineClient`] and unit mocks).
#[async_trait]
pub trait BlobBridge: Send + Sync {
    /// Uploads raw bytes into `BlobStore` and returns its content-addressed receipt.
    async fn upload_blob(
        &self,
        bytes: Bytes,
        mime: String,
        name: Option<String>,
        cancel: &CancelToken,
    ) -> Result<UploadedBlob>;

    /// Downloads `blob_id` from `BlobStore` enforcing `max_bytes` before buffering into memory.
    async fn fetch_blob(
        &self,
        blob_id: &str,
        max_bytes: u64,
        cancel: &CancelToken,
    ) -> Result<FetchedBlob>;
}

#[async_trait]
impl BlobBridge for OMachineClient {
    async fn upload_blob(
        &self,
        bytes: Bytes,
        mime: String,
        name: Option<String>,
        cancel: &CancelToken,
    ) -> Result<UploadedBlob> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let blob_data = BlobData::new(mime.clone(), name.clone(), bytes);
        let receipt = cancel
            .run_until_cancelled(self.blobs().upload(blob_data))
            .await
            .ok_or(BrowserError::Cancelled)?
            .map_err(|err| BrowserError::Transport(format!("blob upload failed: {err}")))?;
        let part = Part::blob(receipt.id.clone(), mime.clone(), name.clone());
        Ok(UploadedBlob {
            blob_id: receipt.id.to_string(),
            mime,
            name,
            size_bytes,
            part,
        })
    }

    async fn fetch_blob(
        &self,
        raw_blob_id: &str,
        max_bytes: u64,
        cancel: &CancelToken,
    ) -> Result<FetchedBlob> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let blob_id = BlobId::new(raw_blob_id.trim())
            .map_err(|err| BrowserError::InvalidArgument(format!("invalid blob_id: {err}")))?;
        let meta = cancel
            .run_until_cancelled(self.blobs().head(&blob_id))
            .await
            .ok_or(BrowserError::Cancelled)?
            .map_err(|err| BrowserError::Transport(format!("blob head failed: {err}")))?;
        if max_bytes > 0 && meta.size_bytes > max_bytes {
            return Err(BrowserError::LimitExceeded(format!(
                "blob '{blob_id}' ({} bytes) exceeds max upload limit ({max_bytes} bytes)",
                meta.size_bytes
            )));
        }
        let downloaded = cancel
            .run_until_cancelled(self.blobs().download(&blob_id))
            .await
            .ok_or(BrowserError::Cancelled)?
            .map_err(|err| BrowserError::Transport(format!("blob download failed: {err}")))?;
        Ok(FetchedBlob {
            bytes: downloaded.bytes,
            mime: downloaded.mime,
            name: meta.name,
        })
    }
}

/// RAII staging guard that deletes a temporary staged upload file immediately on drop.
#[derive(Debug)]
pub struct StagedUploadGuard {
    /// Source argument passed to `BrowserBackend::upload`.
    pub source: BackendUploadSource,
    staged_path: Option<PathBuf>,
}

impl Drop for StagedUploadGuard {
    fn drop(&mut self) {
        if let Some(path) = self.staged_path.take() {
            let _ = fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                // Best-effort removal of our per-upload unique subdir.
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

/// Prepares an upload payload for `PinchTab`:
/// - Default (`filename == None && !preserve_name`): zero-disk inline `data:<mime>;base64,...` URI.
/// - When `filename` is explicitly set or `preserve_name == true` with a valid blob name: writes a
///   short-lived `0600` file under `<uploads_dir>/<nonce>/<filename>` cleaned up via RAII drop.
pub fn prepare_upload_source(
    uploads_dir: &Path,
    blob: &FetchedBlob,
    explicit_filename: Option<&str>,
    preserve_name: bool,
) -> Result<StagedUploadGuard> {
    let target_name = match explicit_filename {
        Some(raw) => Some(sanitize_upload_filename(raw)?),
        None if preserve_name => blob
            .name
            .as_deref()
            .and_then(|n| sanitize_upload_filename(n).ok()),
        None => None,
    };

    let Some(filename) = target_name else {
        let b64 = BASE64_STANDARD.encode(&blob.bytes);
        let mime = if blob.mime.trim().is_empty() {
            "application/octet-stream"
        } else {
            blob.mime.trim()
        };
        return Ok(StagedUploadGuard {
            source: BackendUploadSource::DataUri(format!("data:{mime};base64,{b64}")),
            staged_path: None,
        });
    };

    ensure_dir_0700(uploads_dir)?;
    let mut nonce = [0_u8; 8];
    rand::rng().fill_bytes(&mut nonce);
    let subdir_name = format!("u-{}", URL_SAFE_NO_PAD.encode(nonce));
    let subdir = uploads_dir.join(&subdir_name);
    ensure_dir_0700(&subdir)?;
    let file_path = subdir.join(&filename);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&file_path)?;
    file.write_all(&blob.bytes)?;
    file.sync_all()?;

    let relative = format!("uploads/{subdir_name}/{filename}");
    Ok(StagedUploadGuard {
        source: BackendUploadSource::RelativePath(relative),
        staged_path: Some(file_path),
    })
}

/// Detects MIME type from magic bytes, optional server `Content-Type`, and filename extension.
#[must_use]
pub fn resolve_download_mime(
    bytes: &[u8],
    server_content_type: Option<&str>,
    filename: Option<&str>,
) -> String {
    if let Some(kind) = infer::get(bytes) {
        return kind.mime_type().to_owned();
    }
    if let Some(ct) = server_content_type
        && let Some(essence) = ct.split(';').next().map(str::trim)
        && !essence.is_empty()
        && essence != "application/octet-stream"
    {
        return essence.to_ascii_lowercase();
    }
    if let Some(name) = filename
        && let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str())
    {
        return match ext.to_ascii_lowercase().as_str() {
            "csv" => "text/csv",
            "json" => "application/json",
            "txt" | "log" => "text/plain",
            "md" => "text/markdown",
            "html" | "htm" => "text/html",
            "xml" => "application/xml",
            "svg" => "image/svg+xml",
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            _ => "application/octet-stream",
        }
        .to_owned();
    }
    "application/octet-stream".to_owned()
}
