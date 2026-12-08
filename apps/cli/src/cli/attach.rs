// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared local file loader, MIME detector, and zero-Base64 `BlobData` uploader producing
//! [`proto::event::Part::Blob`] references for both `om chat` (`/attach`) and `om ask` (`--attach`).

use std::path::Path;

use bytes::Bytes;
use proto::event::{BlobData, Part};
use sdk::{BlobUploadReceipt, OMachineClient};

use crate::error::{CliError, Result};

/// Reads a local file from disk, infers its MIME type, uploads it directly via `POST /v1/blobs`,
/// and returns both the [`Part::Blob`] reference and [`BlobUploadReceipt`].
pub async fn upload_attachment(
    client: &OMachineClient,
    path: &Path,
) -> Result<(Part, BlobUploadReceipt)> {
    let raw = tokio::fs::read(path).await.map_err(|err| {
        CliError::InvalidArgument(format!(
            "cannot read attachment '{}': {err}",
            path.display()
        ))
    })?;
    let name = path.file_name().and_then(|s| s.to_str()).map(str::to_owned);
    let mime = detect_attachment_mime(path, &raw).to_owned();
    let receipt = client
        .blobs()
        .upload(BlobData::new(mime.clone(), name.clone(), Bytes::from(raw)))
        .await?;
    let part = Part::blob(
        receipt.id.clone(),
        receipt.mime.clone(),
        receipt.name.clone(),
    );
    Ok((part, receipt))
}

/// Detects a standard IANA MIME type using magic-byte inspection first, falling back to
/// extension matching via [`infer_mime_type`].
#[must_use]
pub fn detect_attachment_mime(path: &Path, bytes: &[u8]) -> &'static str {
    if let Some(kind) = infer::get(bytes) {
        return kind.mime_type();
    }
    infer_mime_type(path)
}

/// Infers a clean standard IANA MIME type from a file's extension, defaulting to
/// `"application/octet-stream"`.
#[must_use]
pub fn infer_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("m4a") => "audio/mp4",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("json") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("csv") => "text/csv",
        Some("md" | "markdown") => "text/markdown",
        Some(
            "txt" | "log" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "c" | "h" | "cpp"
            | "sh",
        ) => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("xml") => "application/xml",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        _ => "application/octet-stream",
    }
}
