// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary media bridge streaming captured `OMBF` media frames into `oms`'s content-addressed
//! `/v1/blobs` endpoint as multimodal [`Part::Blob`] attachments (ADR 0014).

use async_trait::async_trait;
use bytes::Bytes;
use proto::BlobId;
use proto::event::{BlobData, Part};
use sdk::{CancelToken, OMachineClient};

use crate::contract::{EmbodiedError, Result};

/// Metadata receipt returned after uploading media bytes into `oms` `BlobStore`.
#[derive(Debug, Clone)]
pub struct UploadedBlob {
    /// Content-addressed [`BlobId`].
    pub blob_id: BlobId,
    /// MIME type.
    pub mime: String,
    /// Optional filename recorded with the blob.
    pub name: Option<String>,
    /// Exact byte size uploaded.
    pub size_bytes: u64,
    /// Multimodal [`Part::Blob`] ready to attach to tool results or `bot.talk`.
    pub part: Part,
}

/// Minimal async transport seam for `/v1/blobs` (implemented for [`OMachineClient`] and test doubles).
#[async_trait]
pub trait BlobBridge: Send + Sync {
    /// Uploads raw binary media bytes into `BlobStore` honoring `cancel`.
    async fn upload_blob(
        &self,
        bytes: Bytes,
        mime: String,
        name: Option<String>,
        cancel: &CancelToken,
    ) -> Result<UploadedBlob>;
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
            return Err(EmbodiedError::Cancelled);
        }
        let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let blob_data = BlobData::new(mime.clone(), name.clone(), bytes);
        let receipt = cancel
            .run_until_cancelled(self.blobs().upload(blob_data))
            .await
            .ok_or(EmbodiedError::Cancelled)?
            .map_err(|err| EmbodiedError::Transport(format!("blob upload failed: {err}")))?;
        let part = Part::blob(receipt.id.clone(), mime.clone(), name.clone());
        Ok(UploadedBlob {
            blob_id: receipt.id,
            mime,
            name,
            size_bytes,
            part,
        })
    }
}
