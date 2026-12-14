// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 11 (`blob`) runtime operations and shared local-file attachment upload helpers used
//! identically by Foreground channel chat (`runtime/chat.rs`) and specialist Bots (`runtime/bot/`).

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use proto::control::BlobDisposition;
use proto::event::{BlobData, Part};
use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES};
use sdk::{GatewayError, OMachineClient};
use tokio::io::AsyncReadExt as _;

use crate::contract::{
    BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput,
    BlobReadTextInput, BlobReadTextOutput, ChatPart, DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES,
    MAX_BLOB_TEXT_PREVIEW_BYTES,
};
use crate::error::{HomieError, Result};
use crate::runtime::chat::{
    DEFAULT_PRESIGN_TTL_SECS, detect_attachment_mime, resolve_presigned_url,
};
use crate::runtime::{HomieRuntime, SharedRuntime};

const MAX_DOWNLOAD_FILENAME_CHARS: usize = 180;
const MAX_COLLISION_ATTEMPTS: u32 = 999;

impl HomieRuntime {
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
        let cache_bucket = self
            .shared
            .store
            .layout()
            .blob_cache_dir()
            .join(blob_cache_key(&blob_id));

        if let Some(suggested) = input.suggested_name.as_deref() {
            let pre_name = sanitize_download_filename(Some(suggested), input.mime.as_deref());
            let cached_path = cache_bucket.join(&pre_name);
            if tokio::fs::metadata(&cached_path)
                .await
                .is_ok_and(|meta| meta.is_file())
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
            Ok(target_path)
        })
        .await
        .map_err(|err| HomieError::Store(format!("blob cache worker panicked: {err}")))??;

        Ok(BlobOpenNativeOutput {
            opened_path: written_path.display().to_string(),
        })
    }
}

/// Sanitizes an attachment filename into a safe single path component across macOS, Linux, and
/// Windows, deriving a clean fallback name and extension from `mime` when absent.
#[must_use]
pub fn sanitize_download_filename(suggested: Option<&str>, mime: Option<&str>) -> String {
    let raw_leaf = suggested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.rsplit(['/', '\\']).find(|part| !part.is_empty()))
        .unwrap_or("");

    let mut cleaned: String = raw_leaf
        .chars()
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

    clamp_filename_chars(&cleaned, MAX_DOWNLOAD_FILENAME_CHARS)
}

fn parse_blob_id(raw: &str) -> Result<BlobId> {
    BlobId::new(raw.trim()).map_err(|err| HomieError::InvalidArgument(err.to_string()))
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

fn clamp_filename_chars(filename: &str, max_chars: usize) -> String {
    if filename.chars().count() <= max_chars {
        return filename.to_owned();
    }
    let (stem, ext) = split_filename_stem_ext(filename);
    let ext_str = ext.unwrap_or("");
    let ext_chars = ext_str.chars().count();
    if ext_chars > 0 && ext_chars < max_chars {
        let keep_stem: String = stem.chars().take(max_chars - ext_chars).collect();
        format!("{keep_stem}{ext_str}")
    } else {
        filename.chars().take(max_chars).collect()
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

/// Single-source uploaded attachment batch ready for protocol transmission and optimistic UI state.
#[derive(Debug, Default)]
pub(crate) struct UploadedAttachments {
    /// Protocol `Part::Blob` references to transmit to `oms`.
    pub(crate) proto_parts: Vec<Part>,
    /// Optimistic UI `ChatPart::Attachment` items (with presigned URLs when available).
    pub(crate) ui_parts: Vec<ChatPart>,
    /// Newly minted `(blob_id, full_presigned_url, expires_at_ms)` tuples for local cache warming.
    pub(crate) presigned: Vec<(String, String, i64)>,
}

/// Reads user-approved local files at `attachment_paths`, enforces size bounds, detects MIME
/// types (including OOXML ZIP/media sniffing), uploads via `POST /v1/blobs`, and eagerly mints
/// short-lived inline presigned URLs.
pub(crate) async fn upload_attachment_parts(
    shared: &SharedRuntime,
    client: &OMachineClient,
    attachment_paths: &[String],
) -> Result<UploadedAttachments> {
    let mut out = UploadedAttachments::default();
    let max_bytes = DEFAULT_MAX_BLOB_UPLOAD_BYTES;
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);

    for raw_path in attachment_paths {
        let canonical = tokio::fs::canonicalize(Path::new(raw_path))
            .await
            .map_err(|_| {
                HomieError::InvalidArgument(
                    "attachment file is unavailable or was not approved by user selection"
                        .to_owned(),
                )
            })?;
        if !shared.is_attachment_path_approved(&canonical) {
            return Err(HomieError::InvalidArgument(
                "attachment path was not approved via native file picker or drag-and-drop"
                    .to_owned(),
            ));
        }
        let meta = tokio::fs::metadata(&canonical).await?;
        if !meta.is_file() {
            return Err(HomieError::InvalidArgument(
                "attachment path must refer to a regular file".to_owned(),
            ));
        }
        if meta.len() > max_bytes_u64 {
            return Err(HomieError::InvalidArgument(format!(
                "attachment exceeds maximum allowed upload size of {} MiB",
                max_bytes / (1024 * 1024)
            )));
        }

        let file = tokio::fs::File::open(&canonical).await?;
        let mut raw_bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take(max_bytes_u64.saturating_add(1))
            .read_to_end(&mut raw_bytes)
            .await?;
        if raw_bytes.len() > max_bytes {
            return Err(HomieError::InvalidArgument(format!(
                "attachment exceeds maximum allowed upload size of {} MiB",
                max_bytes / (1024 * 1024)
            )));
        }

        let mime = detect_attachment_mime(&canonical, &raw_bytes);
        let name = canonical
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        let receipt = client
            .blobs()
            .upload(BlobData::new(mime, name, Bytes::from(raw_bytes)))
            .await?;
        let presigned_url = match client
            .blobs()
            .presign(
                &receipt.id,
                Some(DEFAULT_PRESIGN_TTL_SECS),
                BlobDisposition::Inline,
            )
            .await
        {
            Ok(ticket) => {
                let full = resolve_presigned_url(&client.active_endpoint(), &ticket.url_path);
                out.presigned.push((
                    receipt.id.as_str().to_owned(),
                    full.clone(),
                    ticket.expires_at_ms,
                ));
                Some(full)
            }
            Err(_) => None,
        };
        out.proto_parts.push(Part::Blob {
            id: receipt.id.clone(),
            mime: receipt.mime.clone(),
            name: receipt.name.clone(),
        });
        out.ui_parts.push(ChatPart::Attachment {
            blob_id: receipt.id.as_str().to_owned(),
            mime: receipt.mime,
            name: receipt.name,
            presigned_url,
        });
    }
    Ok(out)
}
