// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 11 (`blob`): eager staged attachment compression & streaming upload lifecycle,
//! authenticated attachment text preview, Chrome-style direct download into the configured
//! downloads directory, and cached native OS opening.

use std::fmt;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Default maximum UTF-8 text preview slice (`2 MiB`).
pub const DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Hard upper bound for in-app text preview downloads (`4 MiB`).
pub const MAX_BLOB_TEXT_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

/// Lifecycle stage of one staged composer attachment upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BlobUploadStage {
    /// Reading approved local file and compressing raster images locally.
    Preparing,
    /// Streaming payload bytes to `POST /v1/blobs` (with real chunked `progress` in `0.0..=1.0`).
    Uploading,
    /// Uploaded or verified from history on the active server and ready for dispatch.
    Ready,
    /// Validation, compression, or network upload failed; user may retry or remove.
    Failed,
}

/// Authoritative reactive state for one staged local attachment across Panel and Pet composers.
#[derive(Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobUploadItem {
    /// Stable monotonic client staging identifier (`upl_<seq>`).
    pub upload_id: String,
    /// Approved local path for retry. Empty for a ready conversation reference.
    pub local_path: String,
    /// Human-readable display filename (extension synced when transcoded, e.g. `.png` -> `.jpg`).
    pub name: String,
    /// Detected or transcoded MIME type (`image/jpeg`, `application/pdf`, etc.).
    pub mime: String,
    /// `true` when this attachment is a raster image eligible for client-side compression.
    pub is_image: bool,
    /// Current pipeline stage (`preparing` | `uploading` | `ready` | `failed`).
    pub stage: BlobUploadStage,
    /// Normalized progress (`0.0` while preparing, `0.0..=0.95` while uploading, `1.0` when ready).
    pub progress: f32,
    /// Original file size on disk in bytes.
    #[ts(type = "number")]
    pub original_bytes: u64,
    /// Final uploaded payload size in bytes after optional compression (`None` before upload starts).
    #[ts(type = "number | null")]
    pub uploaded_bytes: Option<u64>,
    /// The session that verified this ready blob. Omitted before readiness and on invalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Content-addressed server blob ID once uploaded (`None` until `ready`).
    pub blob_id: Option<String>,
    /// Optional short-lived original for the optimistic message. Thumbnails use blob preview.
    pub presigned_url: Option<String>,
    /// Concise user-facing failure reason when `stage == Failed`.
    pub error: Option<String>,
}

impl fmt::Debug for BlobUploadItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobUploadItem")
            .field("upload_id", &self.upload_id)
            .field("local_path", &self.local_path)
            .field("name", &self.name)
            .field("mime", &self.mime)
            .field("is_image", &self.is_image)
            .field("stage", &self.stage)
            .field("progress", &self.progress)
            .field("original_bytes", &self.original_bytes)
            .field("uploaded_bytes", &self.uploaded_bytes)
            .field("session", &self.session)
            .field("blob_id", &self.blob_id)
            .field(
                "presigned_url",
                &self.presigned_url.as_ref().map(|_| "[REDACTED]"),
            )
            .field("error", &self.error)
            .finish()
    }
}

/// Request payload for `homie_blob_stage_uploads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobStageUploadsInput {
    /// Active session when the files were selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Approved local file paths picked via native dialog or dropped onto a Homie window.
    pub paths: Vec<String>,
}

/// Request payload for `homie_blob_read_text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobReadTextInput {
    /// Select the same authenticated session as the source library page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Content-addressed blob identifier (`sha256:...`).
    pub blob_id: String,
    /// Optional maximum byte cap (clamped to `1..=MAX_BLOB_TEXT_PREVIEW_BYTES`).
    #[ts(type = "number | null")]
    pub max_bytes: Option<u64>,
}

/// Decoded UTF-8 preview payload returned by `homie_blob_read_text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobReadTextOutput {
    /// Content-addressed blob identifier.
    pub blob_id: String,
    /// UTF-8 text content (optional leading UTF-8 BOM stripped cleanly).
    pub text: String,
    /// Total authoritative blob size in bytes reported by the server.
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// `true` when the blob exceeded `max_bytes` and only a clean UTF-8 prefix was returned.
    pub truncated: bool,
}

/// Request payload for `homie_blob_download`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobDownloadInput {
    /// Bind a library action to the session which supplied the selected file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Content-addressed blob identifier (`sha256:...`).
    pub blob_id: String,
    /// Optional original filename hint from message metadata.
    pub suggested_name: Option<String>,
    /// Optional MIME hint used to derive a fallback extension when `suggested_name` lacks one.
    pub mime: Option<String>,
}

/// Saved local download result returned by `homie_blob_download`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobDownloadOutput {
    /// Absolute local filesystem path written inside the configured downloads directory.
    pub saved_path: String,
    /// Final collision-free filename written on disk (e.g. `brief.md` or `brief (1).md`).
    pub file_name: String,
    /// Total written payload length in bytes.
    #[ts(type = "number")]
    pub byte_len: u64,
}

/// Request payload for `homie_blob_open_native`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobOpenNativeInput {
    /// Bind a library action to the session which supplied the selected file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Content-addressed blob identifier (`sha256:...`).
    pub blob_id: String,
    /// Optional original filename hint so macOS/OS selects the right default application.
    pub suggested_name: Option<String>,
    /// Optional MIME hint used to derive a fallback extension when `suggested_name` lacks one.
    pub mime: Option<String>,
}

/// Result returned by `homie_blob_open_native`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobOpenNativeOutput {
    /// Local content-addressed cache path opened by the OS default application.
    pub opened_path: String,
}

/// Request payload for `homie_blob_presign` (unified across chat media refresh and extension blobs).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobPresignInput {
    /// Reject a delayed refresh if the displayed session has since been replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Content-addressed `BlobId` (`sha256:...`).
    pub blob_id: String,
    /// When `true`, bypasses any in-memory cached ticket and mints a fresh presigned URL from `oms`.
    #[serde(default)]
    pub force_refresh: bool,
    /// On retry of a local URL, require that the handle was issued for this session and blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub previous_local_handle: Option<String>,
}

impl fmt::Debug for BlobPresignInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobPresignInput")
            .field("blob_id", &self.blob_id)
            .field("force_refresh", &self.force_refresh)
            .finish_non_exhaustive()
    }
}

/// Short-lived inline presigned download URL returned by `homie_blob_presign`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobPresignOutput {
    /// Canonical `BlobId`.
    pub blob_id: String,
    /// Direct server URL with a short-lived ticket, or a session-bound local media URL.
    pub presigned_url: String,
    /// Server-reported expiration timestamp (Unix ms).
    #[ts(type = "number")]
    pub expires_at_ms: i64,
}

impl fmt::Debug for BlobPresignOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobPresignOutput")
            .field("blob_id", &self.blob_id)
            .field("presigned_url", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSize {
    Thumbnail,
    Viewer,
}

/// The `WebView` receives an opaque, short-lived URL scoped to one rendition.
#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BlobPreviewInput {
    pub session: String,
    pub blob_id: String,
    pub size: PreviewSize,
}
