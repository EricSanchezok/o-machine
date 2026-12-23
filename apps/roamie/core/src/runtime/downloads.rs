// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep one network range in flight. Only complete, verified bytes enter the cache.

use super::{
    RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle, blob::validate_blob_path,
    control::RequestClass, image_compress::MAX_THUMBNAIL_SOURCE,
};
use crate::storage::StorageError;
use proto::BlobId;
use sha2::{Digest, Sha256};

mod photos;

const RANGE_BYTES: usize = 512 * 1024;

/// A borrowed range. Treat bytes as provisional until the entire operation returns success.
pub struct MediaChunk<'a> {
    pub offset: usize,
    pub total_bytes: usize,
    pub bytes: &'a [u8],
}

impl RoamieRuntime {
    pub async fn media_cache_bytes(&self, instance: String) -> RuntimeResult<u64> {
        self.call(move |worker| {
            let pairing = worker.selection.authenticated_pairing(&instance)?;
            Ok(worker.resources.store.media_cache_bytes(pairing)?)
        })
        .await
    }

    pub async fn clear_media_cache(&self, instance: String) -> RuntimeResult<usize> {
        self.call(move |worker| {
            let pairing = worker.selection.authenticated_pairing(&instance)?;
            Ok(worker.resources.store.clear_media_cache(pairing)?)
        })
        .await
    }
}

impl SessionHandle {
    /// Download directly to a consumer without populating the cache. Flush each range promptly.
    /// Returning an error stops the transfer. Discard partial output on error or cancellation.
    pub async fn stream_media(
        &self,
        id: &BlobId,
        consume: impl FnMut(MediaChunk<'_>) -> std::io::Result<()> + Send,
    ) -> RuntimeResult<()> {
        validate_blob_path(id)?;
        self.control_for(RequestClass::Download, move |client| async move {
            let size = client.blobs().head(id).await?.size_bytes;
            read_verified_ranges(&client, id, size, consume).await
        })
        .await
    }

    pub async fn clear_media_cache(&self) -> RuntimeResult<usize> {
        self.call(|session, resources| Ok(resources.store.clear_media_cache(&session.pairing)?))
            .await
    }

    async fn read_cached_media(
        &self,
        id: &BlobId,
        max_bytes: usize,
    ) -> RuntimeResult<Option<Vec<u8>>> {
        let lookup = id.clone();
        self.call(move |session, resources| {
            session
                .stored
                .chat()?
                .environment()
                .require_authenticated()?;
            match resources
                .store
                .cached_media_with_limit(&session.pairing, &lookup, max_bytes)
            {
                Ok(hit) => Ok(hit),
                Err(StorageError::PairingRemoved) => Err(StorageError::PairingRemoved.into()),
                Err(_) => Ok(None),
            }
        })
        .await
    }

    /// Supply a temporary viewer file. Large originals stream directly. For
    /// smaller media, allow offline replay and remember only verified downloads.
    pub async fn stream_preview(
        &self,
        id: BlobId,
        mut consume: impl FnMut(MediaChunk<'_>) -> std::io::Result<()> + Send,
    ) -> RuntimeResult<()> {
        if let Some(cached) = self.read_cached_media(&id, MAX_THUMBNAIL_SOURCE).await? {
            for (index, bytes) in cached.chunks(RANGE_BYTES).enumerate() {
                consume(MediaChunk {
                    offset: index * RANGE_BYTES,
                    total_bytes: cached.len(),
                    bytes,
                })
                .map_err(StorageError::from)?;
            }
            // A native writer can block while another device becomes active.
            return self
                .call(|session, _| {
                    session
                        .stored
                        .chat()?
                        .environment()
                        .require_authenticated()?;
                    Ok(())
                })
                .await;
        }
        let mut cache = None;
        self.stream_media(&id, |chunk| {
            if chunk.offset == 0 && chunk.total_bytes <= MAX_THUMBNAIL_SOURCE {
                let mut buffer = Vec::new();
                if buffer.try_reserve_exact(chunk.total_bytes).is_ok() {
                    cache = Some(buffer);
                }
            }
            if let Some(buffer) = &mut cache {
                buffer.extend_from_slice(chunk.bytes);
            }
            consume(chunk)
        })
        .await?;
        if let Some(bytes) = cache {
            self.remember_download(id, bytes).await?;
        }
        Ok(())
    }

    /// Read a downloaded blob offline when present. A cache write failure cannot lose a successful fetch.
    pub async fn media(&self, id: BlobId) -> RuntimeResult<Vec<u8>> {
        if let Some(bytes) = self
            .read_cached_media(&id, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
            .await?
        {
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
        self.remember_download(id, content).await
    }

    async fn remember_download(&self, id: BlobId, content: Vec<u8>) -> RuntimeResult<Vec<u8>> {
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

async fn read_verified_ranges(
    client: &sdk::OMachineClient,
    id: &BlobId,
    size: u64,
    mut consume: impl FnMut(MediaChunk<'_>) -> std::io::Result<()> + Send,
) -> RuntimeResult<()> {
    let blobs = client.blobs();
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
}
