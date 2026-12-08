// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary asset bridge (`pull_blob` / `push_blob`) transferring zero-Base64 raw payloads between
//! `oms`'s `BlobStore` (`/v1/blobs` via [`sdk::OMachineClient`]) and a `cap-std`-confined
//! [`WorkspaceDir`], with full cooperative [`CancelToken`] support.

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use proto::BlobId;
use proto::event::{BlobData, Part};
use sdk::{CancelToken, GatewayError, OMachineClient};
use serde::{Deserialize, Serialize};

use crate::contract::{Result, WorkspaceError};
use crate::path::{WorkspaceDir, sanitize_relative_path};

/// Parsed input arguments for `pull_blob`.
#[derive(Debug, Clone, Deserialize)]
pub struct PullBlobRequest {
    /// Target `BlobId` stored in `oms` `BlobStore`.
    pub blob_id: String,
    /// Relative destination path inside the mounted workspace.
    pub path: String,
    /// When `true`, replaces an existing regular file at `path` (default `false`).
    #[serde(default)]
    pub overwrite: bool,
}

/// Structured receipt returned by `pull_blob`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullBlobResponse {
    /// Downloaded `BlobId`.
    pub blob_id: String,
    /// Normalized workspace-relative destination path.
    pub path: String,
    /// Content MIME type reported by `BlobStore`.
    pub mime: String,
    /// Exact byte size written to disk.
    pub size_bytes: u64,
}

/// Parsed input arguments for `push_blob`.
#[derive(Debug, Clone, Deserialize)]
pub struct PushBlobRequest {
    /// Relative source file path inside the mounted workspace.
    pub path: String,
    /// Optional explicit MIME type (auto-detected via `infer` + text heuristics when omitted).
    #[serde(default)]
    pub mime: Option<String>,
    /// Optional filename metadata recorded on the uploaded blob (defaults to path basename).
    #[serde(default)]
    pub name: Option<String>,
    /// When `true`, appends a multimodal [`Part::Blob`] alongside the JSON receipt so the model
    /// can inspect a workspace image, PDF, audio, or video directly in context (defaults to
    /// `false` for all file types so pure artifact uploads never incur unintended media tokens).
    #[serde(default)]
    pub attach: bool,
}

/// Structured receipt returned by `push_blob`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushBlobResponse {
    /// Content-addressed `BlobId` returned by `oms`.
    pub blob_id: String,
    /// Normalized workspace-relative source path.
    pub path: String,
    /// Resolved MIME type uploaded to `BlobStore`.
    pub mime: String,
    /// Optional filename recorded with the blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Exact uploaded byte size.
    pub size_bytes: u64,
    /// `true` when a multimodal `Part::Blob` was attached to this capability result.
    pub attached: bool,
}

/// Typed outcome of [`push_blob`] separating structured receipt metadata from an optional
/// multimodal [`Part::Blob`] attachment (assembled into wire `Vec<Part>` by `handler`).
#[derive(Debug, Clone)]
pub struct PushBlobOutput {
    /// JSON receipt describing the uploaded blob.
    pub response: PushBlobResponse,
    /// Optional multimodal [`Part::Blob`] appended to the tool response when `attached == true`.
    pub attachment: Option<Part>,
}

/// Downloads a blob from `oms` and atomically writes it inside `workspace_dir`, honoring `cancel`.
pub async fn pull_blob(
    workspace_dir: Arc<WorkspaceDir>,
    omachine: &OMachineClient,
    req: PullBlobRequest,
    max_transfer_bytes: u64,
    cancel: &CancelToken,
) -> Result<PullBlobResponse> {
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let blob_id = BlobId::new(req.blob_id.trim())
        .map_err(|err| WorkspaceError::InvalidArgument(format!("invalid blob_id: {err}")))?;
    // Validate destination path before performing any network blob transfer.
    let _ = sanitize_relative_path(&req.path, false)?;

    let meta = cancel
        .run_until_cancelled(omachine.blobs().head(&blob_id))
        .await
        .ok_or(WorkspaceError::Cancelled)?
        .map_err(|err| map_blob_gateway_error(&blob_id, "head", err))?;

    if max_transfer_bytes > 0 && meta.size_bytes > max_transfer_bytes {
        return Err(WorkspaceError::LimitExceeded(format!(
            "blob '{blob_id}' ({} bytes) exceeds max_blob_transfer_bytes ({max_transfer_bytes} bytes)",
            meta.size_bytes
        )));
    }

    let downloaded = cancel
        .run_until_cancelled(omachine.blobs().download(&blob_id))
        .await
        .ok_or(WorkspaceError::Cancelled)?
        .map_err(|err| map_blob_gateway_error(&blob_id, "download", err))?;

    let actual_len = u64::try_from(downloaded.bytes.len()).unwrap_or(u64::MAX);
    if max_transfer_bytes > 0 && actual_len > max_transfer_bytes {
        return Err(WorkspaceError::LimitExceeded(format!(
            "blob '{blob_id}' ({actual_len} bytes) exceeds max_blob_transfer_bytes ({max_transfer_bytes} bytes)"
        )));
    }
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let target_path = req.path.clone();
    let overwrite = req.overwrite;
    let payload = downloaded.bytes;
    let written_rel = tokio::task::spawn_blocking(move || {
        workspace_dir.write_file_atomic(&target_path, &payload, overwrite)
    })
    .await
    .map_err(|err| WorkspaceError::Process(format!("blob write task panicked: {err}")))??;

    Ok(PullBlobResponse {
        blob_id: blob_id.to_string(),
        path: written_rel.to_string_lossy().replace('\\', "/"),
        mime: downloaded.mime,
        size_bytes: actual_len,
    })
}

/// Reads a confined regular file from `workspace_dir`, detects its MIME type, uploads it to
/// `oms` `BlobStore` (honoring `cancel`), and returns a typed [`PushBlobOutput`].
pub async fn push_blob(
    workspace_dir: Arc<WorkspaceDir>,
    omachine: &OMachineClient,
    req: PushBlobRequest,
    max_transfer_bytes: u64,
    cancel: &CancelToken,
) -> Result<PushBlobOutput> {
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let source_path = req.path.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        workspace_dir.read_regular_file(&source_path, max_transfer_bytes)
    })
    .await
    .map_err(|err| WorkspaceError::Process(format!("blob read task panicked: {err}")))??;

    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let mime = req
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || detect_mime(Path::new(&req.path), &bytes),
            ToOwned::to_owned,
        );
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            Path::new(&req.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        });

    let upload_data = BlobData::new(mime.clone(), name.clone(), Bytes::from(bytes));
    let receipt = cancel
        .run_until_cancelled(omachine.blobs().upload(upload_data))
        .await
        .ok_or(WorkspaceError::Cancelled)?
        .map_err(|err| WorkspaceError::Transport(format!("blob upload failed: {err}")))?;

    let attach = req.attach;
    let normalized_path = req.path.replace('\\', "/");
    let response = PushBlobResponse {
        blob_id: receipt.id.to_string(),
        path: normalized_path,
        mime: mime.clone(),
        name: name.clone(),
        size_bytes,
        attached: attach,
    };
    let attachment = attach.then(|| Part::blob(receipt.id, mime, name));

    Ok(PushBlobOutput {
        response,
        attachment,
    })
}

/// Detects an accurate IANA MIME type using `infer` magic-byte inspection first, falling back to
/// common text/source extensions and UTF-8 sniffing before `"application/octet-stream"`.
#[must_use]
pub fn detect_mime(path: &Path, bytes: &[u8]) -> String {
    if let Some(kind) = infer::get(bytes) {
        return kind.mime_type().to_owned();
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        let mapped = match lower.as_str() {
            "txt" | "log" => Some("text/plain; charset=utf-8"),
            "md" | "markdown" => Some("text/markdown; charset=utf-8"),
            "json" | "jsonl" => Some("application/json"),
            "csv" => Some("text/csv; charset=utf-8"),
            "tsv" => Some("text/tab-separated-values; charset=utf-8"),
            "html" | "htm" => Some("text/html; charset=utf-8"),
            "css" => Some("text/css; charset=utf-8"),
            "js" | "mjs" | "cjs" => Some("text/javascript; charset=utf-8"),
            "ts" | "tsx" => Some("text/typescript; charset=utf-8"),
            "py" => Some("text/x-python; charset=utf-8"),
            "rs" => Some("text/x-rust; charset=utf-8"),
            "toml" => Some("application/toml"),
            "yaml" | "yml" => Some("application/yaml"),
            "xml" => Some("application/xml"),
            "svg" => Some("image/svg+xml"),
            "sh" | "bash" => Some("text/x-shellscript; charset=utf-8"),
            "sql" => Some("application/sql"),
            _ => None,
        };
        if let Some(m) = mapped {
            return m.to_owned();
        }
    }

    let sample = &bytes[..bytes.len().min(4096)];
    if !sample.is_empty() && !sample.contains(&0) && std::str::from_utf8(sample).is_ok() {
        return "text/plain; charset=utf-8".to_owned();
    }
    "application/octet-stream".to_owned()
}

fn map_blob_gateway_error(blob_id: &BlobId, op: &str, err: GatewayError) -> WorkspaceError {
    match err {
        GatewayError::NotFound(_) => {
            WorkspaceError::NotFound(format!("blob '{blob_id}' not found"))
        }
        GatewayError::Unauthorized(msg) => WorkspaceError::Unauthorized(msg),
        GatewayError::InvalidArgument(msg) => WorkspaceError::InvalidArgument(msg),
        other => WorkspaceError::Transport(format!("blob {op} failed: {other}")),
    }
}
