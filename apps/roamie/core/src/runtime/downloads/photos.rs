// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Route native photo views through the pairing cache and bounded downloads.

use crate::{
    runtime::{
        RuntimeResult, SessionHandle,
        blob::validate_blob_path,
        control::RequestClass,
        image_compress::{MAX_THUMBNAIL_SOURCE, decoder_slot, render_thumbnail, supports_photo},
    },
    storage::StorageError,
};
use proto::BlobId;
use tokio::sync::SemaphorePermit;

impl SessionHandle {
    /// Quotes, menus and adjacent gallery pages only consult verified local bytes.
    pub async fn cached_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        let permit = decoder_slot().await?;
        let Some(bytes) = self.read_cached_media(&id, MAX_THUMBNAIL_SOURCE).await? else {
            return Ok(None);
        };
        self.render_session_thumbnail(bytes, permit).await
    }

    /// Read a visible photo without holding the shared decoder over the network.
    /// Serialize automatic misses per runtime so the viewer and other transfers
    /// keep capacity. A waiter can reuse a preceding tile's verified download.
    pub async fn visible_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        let download_slot = self
            .call(|_, resources| Ok(resources.photo_download_slot.clone()))
            .await?;
        let download = if let Ok(guard) = download_slot.try_lock() {
            guard
        } else {
            // A cache hit should never wait for an unrelated network read.
            if let Some(image) = self.cached_photo_thumbnail(id.clone()).await? {
                return Ok(Some(image));
            }
            download_slot.lock().await
        };
        let cached = self.read_cached_media(&id, MAX_THUMBNAIL_SOURCE).await?;
        let bytes = if let Some(bytes) = cached {
            bytes
        } else if let Some(bytes) = self.download_photo_source(&id).await? {
            bytes
        } else {
            return Ok(None);
        };
        let permit = decoder_slot().await?;
        drop(download);
        self.render_session_thumbnail(bytes, permit).await
    }

    async fn render_session_thumbnail(
        &self,
        bytes: Vec<u8>,
        permit: SemaphorePermit<'static>,
    ) -> RuntimeResult<Option<Vec<u8>>> {
        let thumbnail = render_thumbnail(bytes, permit).await?;
        self.call(move |session, _| {
            session
                .stored
                .chat()?
                .environment()
                .require_authenticated()?;
            Ok(thumbnail)
        })
        .await
    }

    /// Only a settled conversation tile can request this read. A message's
    /// declared media type alone cannot authorize an automatic body transfer.
    async fn download_photo_source(&self, id: &BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        validate_blob_path(id)?;
        let content = self
            .control_with_admission(
                |_, link, resources| {
                    resources.host.require_online()?;
                    link.requests.reserve(RequestClass::Download)
                },
                |client, _| async move {
                    let meta = client.blobs().head(id).await?;
                    let length = usize::try_from(meta.size_bytes)
                        .map_err(|_| StorageError::MediaTooLarge)?;
                    if !(1..=MAX_THUMBNAIL_SOURCE).contains(&length)
                        || !meta.mime.parse().is_ok_and(|mime| supports_photo(&mime))
                    {
                        return Ok(None);
                    }
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(length).is_err() {
                        // Automatic previews are optional. Never start a transfer
                        // if its complete, verified result cannot fit in memory.
                        return Ok(None);
                    }
                    client
                        .blobs()
                        .download_to(id, length, |chunk| {
                            bytes.extend_from_slice(chunk.bytes);
                            Ok(())
                        })
                        .await?;
                    Ok(Some(bytes))
                },
            )
            .await?;
        match content {
            Some(bytes) => self.remember_download(id.clone(), bytes).await.map(Some),
            None => Ok(None),
        }
    }
}
