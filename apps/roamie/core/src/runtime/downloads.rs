// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep one network range in flight. Only the buffered reader publishes to the cache.

use super::{
    RuntimeError, RuntimeResult, SessionHandle, blob::validate_blob_path, control::RequestClass,
};
use crate::storage::StorageError;
use proto::BlobId;
use sha2::{Digest, Sha256};

const RANGE_BYTES: usize = 512 * 1024;

/// A borrowed range. Treat bytes as provisional until the entire operation returns success.
pub struct MediaChunk<'a> {
    pub offset: usize,
    pub total_bytes: usize,
    pub bytes: &'a [u8],
}

impl SessionHandle {
    /// Download directly to a consumer without populating the cache. Flush each range promptly.
    /// Returning an error stops the transfer. Discard partial output on error or cancellation.
    pub async fn stream_media(
        &self,
        id: &BlobId,
        mut consume: impl FnMut(MediaChunk<'_>) -> std::io::Result<()> + Send,
    ) -> RuntimeResult<()> {
        validate_blob_path(id)?;
        self.control_for(RequestClass::Download, move |client| async move {
            let blobs = client.blobs();
            let size = blobs.head(id).await?.size_bytes;
            let total_bytes = usize::try_from(size).map_err(|_| StorageError::MediaTooLarge)?;
            if !(1..=proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES).contains(&total_bytes) {
                return Err(StorageError::MediaTooLarge.into());
            }
            let mut digest = Sha256::new();
            for offset in (0..total_bytes).step_by(RANGE_BYTES) {
                let end = (offset + RANGE_BYTES).min(total_bytes);
                let (bytes, total) = blobs
                    .download_range(id, offset as u64, (end - 1) as u64)
                    .await?;
                if total != size || bytes.len() != end - offset {
                    return Err(RuntimeError::Protocol);
                }
                digest.update(&bytes);
                consume(MediaChunk {
                    offset,
                    total_bytes,
                    bytes: &bytes,
                })
                .map_err(StorageError::from)?;
            }
            if id.as_str() != super::blob::content_id(&digest.finalize()) {
                return Err(RuntimeError::Protocol);
            }
            Ok(())
        })
        .await
    }

    pub async fn clear_media_cache(&self) -> RuntimeResult<usize> {
        self.call(|session, resources| Ok(resources.store.clear_media_cache(&session.pairing)?))
            .await
    }

    /// Read a downloaded blob offline when present. A cache write failure cannot lose a successful fetch.
    pub async fn media(&self, id: BlobId) -> RuntimeResult<Vec<u8>> {
        let lookup = id.clone();
        let cached = self
            .call(move |session, resources| {
                session
                    .stored
                    .chat()?
                    .environment()
                    .require_authenticated()?;
                match resources.store.cached_media(&session.pairing, &lookup) {
                    Ok(hit) => Ok(hit),
                    Err(StorageError::PairingRemoved) => Err(StorageError::PairingRemoved.into()),
                    Err(_) => Ok(None),
                }
            })
            .await?;
        if let Some(bytes) = cached {
            return Ok(bytes);
        }
        let mut content = Vec::new();
        self.stream_media(&id, |chunk| {
            if chunk.offset == 0 {
                content
                    .try_reserve_exact(chunk.total_bytes)
                    .map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
            }
            content.extend_from_slice(chunk.bytes);
            Ok(())
        })
        .await?;
        self.call(move |session, resources| {
            session
                .stored
                .chat()?
                .environment()
                .require_delivery_connection()?;
            if content.len() <= resources.config.media_budget_bytes
                && let Err(StorageError::PairingRemoved) = resources.store.cache_media(
                    &session.pairing,
                    &id,
                    &content,
                    resources.config.media_budget_bytes,
                )
            {
                return Err(StorageError::PairingRemoved.into());
            }
            Ok(content)
        })
        .await
    }
}
