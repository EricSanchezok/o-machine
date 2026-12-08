// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded deterministic in-memory LRU cache keyed by `(BlobId, MediaCompileKey)`.
//!
//! Because `BlobId` is SHA-256 content-addressed, compiled image/PDF outcomes are pure functions
//! of `(BlobId, MediaCompileKey)`. Caching guarantees `O(1)` lookup across multi-step turns and
//! byte-identical Base64 output to preserve upstream Prompt KV-Caches.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use proto::{BlobId, Bytes};

/// Default maximum cached compiled media entries (`64`).
pub const DEFAULT_MEDIA_CACHE_MAX_ENTRIES: usize = 64;

/// Default maximum total compiled media bytes retained in memory (`32 MiB`).
pub const DEFAULT_MEDIA_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Media compilation pipeline variant distinguishing image normalization from PDF validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CompiledMediaKind {
    /// Image decode, EXIF orientation, resize, and compression pipeline.
    Image,
    /// PDF header, encryption, and page-count pre-flight validation pipeline.
    Pdf,
}

/// Deterministic compilation parameters that affect a cached blob's compiled bytes or validation outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MediaCompileKey {
    pub(crate) kind: CompiledMediaKind,
    pub(crate) max_edge_px: u32,
    pub(crate) target_image_bytes: usize,
    pub(crate) max_image_bytes: usize,
    pub(crate) allow_jpeg: bool,
    pub(crate) max_pdf_bytes: usize,
    pub(crate) max_pdf_pages: usize,
}

/// Content-addressed cache key for one compiled media asset.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CompiledBlobKey {
    pub(crate) blob_id: BlobId,
    pub(crate) profile: MediaCompileKey,
}

/// Deterministic compilation outcome stored in [`CompiledMediaCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompiledAsset {
    /// Pre-flight validated and (for images) normalized/compressed binary payload.
    Ready { mime: String, bytes: Bytes },
    /// Deterministic pre-flight rejection reason (corrupted, encrypted, over-page, still over ceiling).
    Rejected(String),
}

impl CompiledAsset {
    fn estimated_bytes(&self) -> usize {
        match self {
            Self::Ready { mime, bytes } => mime.len().saturating_add(bytes.len()),
            Self::Rejected(reason) => reason.len(),
        }
    }
}

struct CacheEntry {
    asset: CompiledAsset,
    cost_bytes: usize,
    last_used_seq: u64,
}

struct CacheInner {
    entries: HashMap<CompiledBlobKey, CacheEntry>,
    total_bytes: usize,
    seq: u64,
    max_entries: usize,
    max_bytes: usize,
}

/// Thread-safe bounded LRU cache for deterministic compiled media payloads.
pub struct CompiledMediaCache {
    inner: Mutex<CacheInner>,
}

impl Default for CompiledMediaCache {
    fn default() -> Self {
        Self::new(
            DEFAULT_MEDIA_CACHE_MAX_ENTRIES,
            DEFAULT_MEDIA_CACHE_MAX_BYTES,
        )
    }
}

impl std::fmt::Debug for CompiledMediaCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("CompiledMediaCache")
            .field("entries", &guard.entries.len())
            .field("total_bytes", &guard.total_bytes)
            .field("max_entries", &guard.max_entries)
            .field("max_bytes", &guard.max_bytes)
            .finish()
    }
}

impl CompiledMediaCache {
    /// Constructs a [`CompiledMediaCache`] bounded by `max_entries` and `max_bytes`.
    #[must_use]
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                entries: HashMap::new(),
                total_bytes: 0,
                seq: 0,
                max_entries,
                max_bytes,
            }),
        }
    }

    /// Returns the number of cached compiled media entries currently resident in memory.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when no compiled media entries are currently cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn get(&self, key: &CompiledBlobKey) -> Option<CompiledAsset> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.seq = guard.seq.wrapping_add(1);
        let seq = guard.seq;
        let entry = guard.entries.get_mut(key)?;
        entry.last_used_seq = seq;
        Some(entry.asset.clone())
    }

    pub(crate) fn insert(&self, key: CompiledBlobKey, asset: CompiledAsset) {
        let cost = asset.estimated_bytes();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.max_entries == 0 || guard.max_bytes == 0 || cost > guard.max_bytes {
            return;
        }
        if let Some(prev) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.cost_bytes);
        }
        while guard.entries.len() >= guard.max_entries
            || guard.total_bytes.saturating_add(cost) > guard.max_bytes
        {
            let Some(oldest_key) = guard
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_seq)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = guard.entries.remove(&oldest_key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.cost_bytes);
            }
        }
        guard.seq = guard.seq.wrapping_add(1);
        let seq = guard.seq;
        guard.total_bytes = guard.total_bytes.saturating_add(cost);
        guard.entries.insert(
            key,
            CacheEntry {
                asset,
                cost_bytes: cost,
                last_used_seq: seq,
            },
        );
    }
}
