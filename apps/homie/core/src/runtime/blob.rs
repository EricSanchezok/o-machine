// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared local-file attachment upload (`BlobsApi::upload`) and inline `blob.presign` helper
//! used identically by Foreground channel chat (`runtime/chat.rs`) and specialist Bots
//! (`runtime/bot/`).

use std::path::Path;

use bytes::Bytes;
use proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES;
use proto::control::BlobDisposition;
use proto::event::{BlobData, Part};
use sdk::OMachineClient;
use tokio::io::AsyncReadExt as _;

use crate::contract::ChatPart;
use crate::error::{HomieError, Result};
use crate::runtime::SharedRuntime;
use crate::runtime::chat::{
    DEFAULT_PRESIGN_TTL_SECS, detect_attachment_mime, resolve_presigned_url,
};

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
