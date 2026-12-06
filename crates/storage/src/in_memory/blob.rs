// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM [`BlobStore`] with canonical SHA-256 content addressing, zero-copy range slices,
//! atomic all-or-nothing `pin`, and TOCTOU-safe ephemeral TTL sweeping.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use kernel::store::{BlobMeta, BlobStore, BlobWriter};
use kernel::{Clock, KernelError, SystemClock};
use proto::event::BlobData;
use proto::{BlobId, Bytes};

use super::{read_lock, write_lock};
use crate::digest::content_blob_id;

struct StoredBlob {
    data: BlobData,
    last_touched_at: i64,
    pin_owners: BTreeSet<String>,
}

impl StoredBlob {
    fn is_pinned(&self) -> bool {
        !self.pin_owners.is_empty()
    }
}

fn validate_pin_owner(owner: &str) -> kernel::Result<&str> {
    let trimmed = owner.trim();
    if trimmed.is_empty() {
        return Err(KernelError::InvalidArgument(
            "blob pin owner must not be empty".to_owned(),
        ));
    }
    Ok(trimmed)
}

/// Pure-RAM, concurrency-safe implementation of [`BlobStore`].
pub struct InMemoryBlobStore {
    clock: Arc<dyn Clock>,
    blobs: Arc<RwLock<HashMap<BlobId, StoredBlob>>>,
}

impl InMemoryBlobStore {
    /// Creates an empty [`InMemoryBlobStore`] stamped by [`SystemClock`].
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock::new()))
    }

    /// Creates an empty [`InMemoryBlobStore`] stamped by `clock`.
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            blobs: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl Default for InMemoryBlobStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for InMemoryBlobStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let map = read_lock(&self.blobs);
        f.debug_struct("InMemoryBlobStore")
            .field("blobs", &map.len())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl BlobStore for InMemoryBlobStore {
    async fn put(&self, data: BlobData) -> kernel::Result<BlobId> {
        let id = content_blob_id(&data.bytes);
        let now_ms = self.clock.now_ms();

        let mut map = write_lock(&self.blobs);
        map.entry(id.clone())
            .and_modify(|existing| {
                existing.last_touched_at = existing.last_touched_at.max(now_ms);
            })
            .or_insert(StoredBlob {
                data,
                last_touched_at: now_ms,
                pin_owners: BTreeSet::new(),
            });
        Ok(id)
    }

    async fn begin_put(
        &self,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> kernel::Result<Box<dyn BlobWriter>> {
        Ok(Box::new(InMemoryBlobWriter {
            clock: Arc::clone(&self.clock),
            blobs: Arc::clone(&self.blobs),
            mime,
            name,
            max_bytes,
            buf: Vec::new(),
        }))
    }

    async fn get(&self, id: &BlobId) -> kernel::Result<BlobData> {
        let map = read_lock(&self.blobs);
        map.get(id)
            .map(|entry| entry.data.clone())
            .ok_or_else(|| KernelError::BlobNotFound(id.clone()))
    }

    async fn head(&self, id: &BlobId) -> kernel::Result<BlobMeta> {
        let map = read_lock(&self.blobs);
        let entry = map
            .get(id)
            .ok_or_else(|| KernelError::BlobNotFound(id.clone()))?;
        Ok(BlobMeta {
            id: id.clone(),
            mime: entry.data.mime.clone(),
            name: entry.data.name.clone(),
            size_bytes: u64::try_from(entry.data.bytes.len()).unwrap_or(u64::MAX),
            pinned: entry.is_pinned(),
        })
    }

    async fn get_range(&self, id: &BlobId, offset: u64, limit: usize) -> kernel::Result<Bytes> {
        let map = read_lock(&self.blobs);
        let entry = map
            .get(id)
            .ok_or_else(|| KernelError::BlobNotFound(id.clone()))?;
        if limit == 0 {
            return Ok(Bytes::new());
        }
        let total = entry.data.bytes.len();
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
        let end = start.saturating_add(limit).min(total);
        Ok(entry.data.bytes.slice(start..end))
    }

    async fn pin(&self, owner: &str, ids: &[BlobId]) -> kernel::Result<()> {
        let owner = validate_pin_owner(owner)?;
        if ids.is_empty() {
            return Ok(());
        }
        let mut map = write_lock(&self.blobs);
        for id in ids {
            if !map.contains_key(id) {
                return Err(KernelError::BlobNotFound(id.clone()));
            }
        }
        for id in ids {
            if let Some(entry) = map.get_mut(id) {
                entry.pin_owners.insert(owner.to_owned());
            }
        }
        Ok(())
    }

    async fn unpin(&self, owner: &str, ids: &[BlobId]) -> kernel::Result<u64> {
        let owner = validate_pin_owner(owner)?;
        if ids.is_empty() {
            return Ok(0);
        }
        let now_ms = self.clock.now_ms();
        let mut map = write_lock(&self.blobs);
        let mut removed = 0_u64;
        for id in ids {
            if let Some(entry) = map.get_mut(id)
                && entry.pin_owners.remove(owner)
            {
                removed = removed.saturating_add(1);
                if !entry.is_pinned() {
                    entry.last_touched_at = entry.last_touched_at.max(now_ms);
                }
            }
        }
        Ok(removed)
    }

    async fn clear_pins(&self, owner: &str) -> kernel::Result<u64> {
        let owner = validate_pin_owner(owner)?;
        let now_ms = self.clock.now_ms();
        let mut map = write_lock(&self.blobs);
        let mut removed = 0_u64;
        for entry in map.values_mut() {
            if entry.pin_owners.remove(owner) {
                removed = removed.saturating_add(1);
                if !entry.is_pinned() {
                    entry.last_touched_at = entry.last_touched_at.max(now_ms);
                }
            }
        }
        Ok(removed)
    }

    async fn clear_pins_by_prefix(&self, owner_prefix: &str) -> kernel::Result<u64> {
        let prefix = validate_pin_owner(owner_prefix)?;
        let now_ms = self.clock.now_ms();
        let mut map = write_lock(&self.blobs);
        let mut removed = 0_u64;
        for entry in map.values_mut() {
            let before = entry.pin_owners.len();
            entry.pin_owners.retain(|o| !o.starts_with(prefix));
            let delta = before.saturating_sub(entry.pin_owners.len());
            if delta > 0 {
                removed = removed.saturating_add(u64::try_from(delta).unwrap_or(u64::MAX));
                if !entry.is_pinned() {
                    entry.last_touched_at = entry.last_touched_at.max(now_ms);
                }
            }
        }
        Ok(removed)
    }

    async fn delete_unpinned(&self, id: &BlobId) -> kernel::Result<bool> {
        let mut map = write_lock(&self.blobs);
        if map.get(id).is_some_and(|entry| !entry.is_pinned()) {
            map.remove(id);
            return Ok(true);
        }
        Ok(false)
    }

    async fn sweep_expired(&self, cutoff_ms: i64) -> kernel::Result<u64> {
        let mut map = write_lock(&self.blobs);
        let before = map.len();
        map.retain(|_, entry| entry.is_pinned() || entry.last_touched_at >= cutoff_ms);
        let removed = before.saturating_sub(map.len());
        Ok(u64::try_from(removed).unwrap_or(u64::MAX))
    }
}

struct InMemoryBlobWriter {
    clock: Arc<dyn Clock>,
    blobs: Arc<RwLock<HashMap<BlobId, StoredBlob>>>,
    mime: String,
    name: Option<String>,
    max_bytes: u64,
    buf: Vec<u8>,
}

#[async_trait]
impl BlobWriter for InMemoryBlobWriter {
    async fn write_chunk(&mut self, chunk: Bytes) -> kernel::Result<()> {
        let next_len = u64::try_from(self.buf.len())
            .unwrap_or(u64::MAX)
            .checked_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| {
                KernelError::InvalidArgument(format!(
                    "blob upload exceeds max size of {} bytes",
                    self.max_bytes
                ))
            })?;
        if next_len > self.max_bytes {
            return Err(KernelError::InvalidArgument(format!(
                "blob upload exceeds max size of {} bytes",
                self.max_bytes
            )));
        }
        self.buf.extend_from_slice(&chunk);
        Ok(())
    }

    async fn finish(self: Box<Self>) -> kernel::Result<BlobMeta> {
        let bytes = Bytes::from(self.buf);
        let id = content_blob_id(&bytes);
        let now_ms = self.clock.now_ms();
        let data = BlobData::new(self.mime, self.name, bytes);

        let mut map = write_lock(&self.blobs);
        let entry = map
            .entry(id.clone())
            .and_modify(|existing| {
                existing.last_touched_at = existing.last_touched_at.max(now_ms);
            })
            .or_insert(StoredBlob {
                data,
                last_touched_at: now_ms,
                pin_owners: BTreeSet::new(),
            });
        Ok(BlobMeta {
            id,
            mime: entry.data.mime.clone(),
            name: entry.data.name.clone(),
            size_bytes: u64::try_from(entry.data.bytes.len()).unwrap_or(u64::MAX),
            pinned: entry.is_pinned(),
        })
    }
}
