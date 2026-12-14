// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 11 (`blob`): authenticated attachment text preview, Chrome-style direct download into
//! the configured downloads directory, and cached native OS opening.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Default maximum UTF-8 text preview slice (`2 MiB`).
pub const DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Hard upper bound for in-app text preview downloads (`4 MiB`).
pub const MAX_BLOB_TEXT_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

/// Request payload for `homie_blob_read_text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BlobReadTextInput {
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
