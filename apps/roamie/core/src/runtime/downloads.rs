// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stream directly to the caller with bounded backpressure. Only complete, verified bytes enter the cache.

use super::{
    RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle,
    blob::{MAX_CACHED_ORIGINAL_BYTES, validate_blob_path},
    control::RequestClass,
};
use crate::storage::{Rendition, StorageError};
use proto::BlobId;
pub use sdk::BlobChunk as MediaChunk;
use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Weak},
};
use tokio::sync::{Mutex, OnceCell, OwnedMutexGuard};

mod photos;

const RANGE_BYTES: usize = 512 * 1024;

/// Only in-flight work for this session can be shared. A cancelled owner
/// releases its guard and a waiter rechecks the verified cache.
#[derive(Default)]
pub(super) struct SessionDownloads {
    thumbnail_slot: Arc<Mutex<()>>,
    pending: HashMap<(BlobId, Rendition), Weak<Mutex<()>>>,
    inspections: HashMap<BlobId, Weak<OnceCell<sdk::BlobInspection>>>,
}

// The table never keeps an operation or a successful authorization alive.
// No result survives the last reader, including after cancellation.
fn share_while_active<K: Hash + Eq, V: Default>(table: &mut HashMap<K, Weak<V>>, key: K) -> Arc<V> {
    table.retain(|_, value| value.strong_count() > 0);
    let slot = table.entry(key).or_default();
    if let Some(value) = slot.upgrade() {
        return value;
    }
    let value = Arc::default();
    *slot = Arc::downgrade(&value);
    value
}

impl super::session::Session {
    fn read_cached_media<T>(
        &self,
        store: &crate::storage::LocalStore,
        id: &BlobId,
        choices: &[(Rendition, usize)],
        read: impl FnMut(Rendition, &[u8]) -> T,
    ) -> RuntimeResult<Option<T>> {
        self.stored.chat()?.environment().require_authenticated()?;
        match store.read_cached_rendition(&self.pairing, id, choices, read) {
            Ok(hit) => Ok(hit),
            Err(StorageError::PairingRemoved) => Err(StorageError::PairingRemoved.into()),
            // Cache health cannot block a verified network transfer.
            Err(_) => Ok(None),
        }
    }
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
    /// Download directly to a consumer without populating the cache. Flush each block promptly.
    /// Returning an error stops the transfer. Discard partial output on error or cancellation.
    pub async fn stream_media(
        &self,
        id: &BlobId,
        consume: impl FnMut(MediaChunk<'_>) -> std::io::Result<()> + Send,
    ) -> RuntimeResult<()> {
        validate_blob_path(id)?;
        self.control_for(RequestClass::Download, move |client| async move {
            let meta = client
                .blobs()
                .download_to(id, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES, consume)
                .await
                .map_err(|err| match err {
                    sdk::GatewayError::Io(error) => RuntimeError::from(StorageError::from(error)),
                    error => error.into(),
                })?;
            if meta.size_bytes == 0 {
                return Err(StorageError::MediaTooLarge.into());
            }
            Ok(())
        })
        .await
    }

    pub async fn clear_media_cache(&self) -> RuntimeResult<usize> {
        self.call(|session, resources| Ok(resources.store.clear_media_cache(&session.pairing)?))
            .await
    }

    async fn download_lock(
        &self,
        id: &BlobId,
        rendition: Rendition,
    ) -> RuntimeResult<OwnedMutexGuard<()>> {
        let key = (id.clone(), rendition);
        let slot = self
            .call(move |session, _| Ok(share_while_active(&mut session.downloads.pending, key)))
            .await?;
        Ok(slot.lock_owned().await)
    }

    async fn cached_original(&self, id: &BlobId, limit: usize) -> RuntimeResult<Option<Vec<u8>>> {
        let lookup = id.clone();
        self.call(move |session, resources| {
            session.read_cached_media(
                &resources.store,
                &lookup,
                &[(Rendition::Original, limit)],
                |_, bytes| bytes.to_vec(),
            )
        })
        .await
    }

    /// Supply a temporary viewer file. Large originals stream directly. For
    /// smaller media, allow offline replay and remember only verified downloads.
    pub async fn stream_viewer_original(
        &self,
        id: BlobId,
        mut consume: impl FnMut(MediaChunk<'_>) -> std::io::Result<()> + Send,
    ) -> RuntimeResult<()> {
        let _owner = self.download_lock(&id, Rendition::Original).await?;
        if let Some(cached) = self.cached_original(&id, MAX_CACHED_ORIGINAL_BYTES).await? {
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
            if chunk.offset == 0 && chunk.total_bytes <= MAX_CACHED_ORIGINAL_BYTES {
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
            self.cache_rendition(id, Rendition::Original, bytes).await?;
        }
        Ok(())
    }

    /// Read a downloaded blob offline when present. A cache write failure cannot lose a successful fetch.
    pub async fn media(&self, id: BlobId) -> RuntimeResult<Vec<u8>> {
        let _owner = self.download_lock(&id, Rendition::Original).await?;
        if let Some(bytes) = self
            .cached_original(&id, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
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
        self.cache_rendition(id, Rendition::Original, content).await
    }

    async fn cache_rendition(
        &self,
        id: BlobId,
        rendition: Rendition,
        content: Vec<u8>,
    ) -> RuntimeResult<Vec<u8>> {
        self.call(move |session, resources| {
            let environment = session.stored.chat()?.environment();
            // Both preview sizes can come from a verified offline original.
            // The download path itself validates the connection for remote reads.
            match rendition {
                Rendition::Preview(_) => environment.require_authenticated()?,
                Rendition::Original => environment.require_delivery_connection()?,
            }
            if content.len() <= resources.config.media_budget_bytes
                && let Err(StorageError::PairingRemoved) = resources.store.cache_rendition(
                    &session.pairing,
                    &id,
                    rendition,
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
