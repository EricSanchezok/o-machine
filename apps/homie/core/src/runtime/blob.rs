// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared local-file attachment upload (`BlobsApi::upload`) and inline `blob.presign` helper
//! used identically by Foreground channel chat (`runtime/chat.rs`) and specialist Bots
//! (`runtime/bot/`).

use std::path::Path;

use bytes::Bytes;
use proto::control::BlobDisposition;
use proto::event::{BlobData, Part};
use sdk::OMachineClient;

use crate::contract::ChatPart;
use crate::error::Result;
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

/// Reads local files at `attachment_paths`, detects MIME types (including OOXML ZIP/media
/// sniffing), uploads via `POST /v1/blobs`, and eagerly mints short-lived inline presigned URLs.
pub(crate) async fn upload_attachment_parts(
    client: &OMachineClient,
    attachment_paths: &[String],
) -> Result<UploadedAttachments> {
    let mut out = UploadedAttachments::default();
    for raw_path in attachment_paths {
        let path = Path::new(raw_path);
        let raw_bytes = tokio::fs::read(path).await?;
        let mime = detect_attachment_mime(path, &raw_bytes);
        let name = path.file_name().and_then(|s| s.to_str()).map(str::to_owned);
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
