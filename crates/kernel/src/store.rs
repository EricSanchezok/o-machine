// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Persistence boundaries (`EventStore`, `StateStore`, `BlobStore`) and pin-before-append helpers.

use std::collections::BTreeSet;

use async_trait::async_trait;
use proto::event::{BlobData, Event, EventKind, Part, Source};
use proto::{BlobId, Bytes, JobId, Value};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{KernelError, Result, StoreErrorKind};

/// Draft event submitted to [`EventStore::append`] (`id` and `created_at` are assigned atomically).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// `None` for the foreground main timeline; `Some(job_id)` for a background job sub-tape.
    pub job_id: Option<JobId>,
    /// Associated external channel (`None` for internal background sub-tape steps).
    pub source: Option<Source>,
    /// Event payload.
    pub kind: EventKind,
    /// `true` if generation was preempted mid-stream before natural completion.
    pub interrupted: bool,
    /// Optional client idempotency key deduplicated under `(source_id, idempotency_key)`.
    pub idempotency_key: Option<String>,
}

impl NewEvent {
    /// Constructs a main-timeline draft event (`job_id = None`).
    #[inline]
    pub fn main(source: Option<Source>, kind: EventKind, interrupted: bool) -> Self {
        Self {
            job_id: None,
            source,
            kind,
            interrupted,
            idempotency_key: None,
        }
    }

    /// Constructs a background job sub-tape draft event (`job_id = Some(job_id)`, `source = None`).
    #[inline]
    pub fn job(job_id: JobId, kind: EventKind, interrupted: bool) -> Self {
        Self {
            job_id: Some(job_id),
            source: None,
            kind,
            interrupted,
            idempotency_key: None,
        }
    }
}

/// Atomic deduplication result of [`EventStore::append`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendOutcome {
    /// A brand-new event row was persisted on the tape.
    Created(Event),
    /// Matched an existing `(source_id, idempotency_key)` entry without inserting a duplicate.
    Duplicate(Event),
}

impl AppendOutcome {
    /// Borrows the persisted [`Event`] regardless of whether it was newly created or deduplicated.
    #[inline]
    pub fn event(&self) -> &Event {
        match self {
            Self::Created(event) | Self::Duplicate(event) => event,
        }
    }

    /// Consumes the outcome and returns the persisted [`Event`].
    #[inline]
    pub fn into_event(self) -> Event {
        match self {
            Self::Created(event) | Self::Duplicate(event) => event,
        }
    }

    /// Returns `true` when [`AppendOutcome::Duplicate`] was returned.
    #[inline]
    pub fn is_duplicate(&self) -> bool {
        matches!(self, Self::Duplicate(_))
    }
}

/// Strongly typed timeline selector preventing ambiguous `Option` filter combinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeline<'a> {
    /// Foreground main timeline (`None` reads unified global memory; `Some` filters by channel).
    Main { source_id: Option<&'a str> },
    /// Isolated trajectory sub-tape of a single background job.
    Job(&'a str),
}

/// Authoritative append-only event tape boundary.
#[async_trait]
pub trait EventStore: Send + Sync {
    /// Appends an event atomically, deduplicating external inputs when `idempotency_key` is set.
    async fn append(&self, event: NewEvent) -> Result<AppendOutcome>;

    /// Lists up to `limit` events in ascending `id` order strictly after `since_id`.
    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> Result<Vec<Event>>;

    /// Returns up to the latest `limit` events on `timeline` in ascending `id` order.
    async fn tail(&self, timeline: Timeline<'_>, limit: usize) -> Result<Vec<Event>>;

    /// Returns up to `limit` events on `timeline` within `[start_id, end_id]` inclusive in ascending order.
    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> Result<Vec<Event>>;
}

/// Derived key-value state and hot-reloadable configuration store boundary.
#[async_trait]
pub trait StateStore: Send + Sync {
    /// Reads the JSON value associated with `key`, if present.
    async fn get(&self, key: &str) -> Result<Option<Value>>;

    /// Inserts or overwrites `key` with `value`.
    async fn set(&self, key: &str, value: Value) -> Result<()>;

    /// Atomically writes `next` iff the stored value at `key` structurally equals `expected`
    /// (`expected = None` inserts only when `key` is absent; `Some(prev)` updates only when unchanged).
    ///
    /// Implementations compare JSON values structurally (ignoring formatting whitespace and key order,
    /// matching `serde_json::Value` and PostgreSQL `JSONB` equality). Returns `Ok(true)` if `next` was
    /// written, or `Ok(false)` if the current value did not match `expected`.
    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> Result<bool>;

    /// Deletes `key` (idempotent no-op if absent).
    async fn delete(&self, key: &str) -> Result<()>;

    /// Scans up to `limit` `(key, value)` pairs matching `prefix` in lexicographical key order.
    async fn scan(&self, prefix: &str, limit: usize) -> Result<Vec<(String, Value)>>;
}

impl dyn StateStore + '_ {
    /// Reads and deserializes a JSON value stored at `key`, returning `Ok(None)` if absent.
    pub async fn get_typed<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let Some(raw) = self.get(key).await? else {
            return Ok(None);
        };
        serde_json::from_value(raw).map(Some).map_err(|e| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("deserialize state key '{key}': {e}"),
            )
        })
    }

    /// Serializes `value` as JSON and writes it to `key`.
    pub async fn set_typed<T: Serialize + Sync>(&self, key: &str, value: &T) -> Result<()> {
        let raw = serde_json::to_value(value).map_err(|e| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("serialize state key '{key}': {e}"),
            )
        })?;
        self.set(key, raw).await
    }

    /// Atomically serializes and writes `next` iff the current JSON value at `key` equals `expected`.
    pub async fn compare_and_set_typed<T: Serialize + Sync>(
        &self,
        key: &str,
        expected: Option<&T>,
        next: &T,
    ) -> Result<bool> {
        let expected_raw = match expected {
            Some(val) => Some(serde_json::to_value(val).map_err(|e| {
                KernelError::store(
                    StoreErrorKind::Serialization,
                    format!("serialize expected state key '{key}': {e}"),
                )
            })?),
            None => None,
        };
        let next_raw = serde_json::to_value(next).map_err(|e| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("serialize next state key '{key}': {e}"),
            )
        })?;
        self.compare_and_set(key, expected_raw.as_ref(), next_raw)
            .await
    }
}

/// Lightweight binary asset descriptor returned by [`BlobStore::head`] without loading payload bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMeta {
    /// Content-addressed blob identifier.
    pub id: BlobId,
    /// Media type (e.g. `"image/png"`, `"text/plain; charset=utf-8"`).
    pub mime: String,
    /// Optional original filename or label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Total byte length of the stored binary payload.
    pub size_bytes: u64,
    /// `true` once permanently anchored via [`BlobStore::pin`]; `false` while governed by ephemeral TTL.
    pub pinned: bool,
}

/// Content-addressed multimodal asset and offloaded tool-output store boundary.
// Source: containerd Content Store GC & Lease Grace Periods — https://github.com/containerd/containerd/blob/main/docs/garbage-collection.md
// Derived: refreshing ephemeral touch timestamps on deduplicated `put` + cutoff-based `sweep_expired`
// prevents TOCTOU races between concurrent blob upload/dedup and `pin`-before-`append`.
#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Stores binary data deduplicated by content digest, defaulting to ephemeral TTL state.
    ///
    /// Even when deduplicating an already-stored unpinned digest, implementations MUST refresh its
    /// last-touched timestamp so a concurrent [`BlobStore::sweep_expired`] cannot collect a freshly
    /// uploaded blob in the window before [`BlobStore::pin`].
    async fn put(&self, data: BlobData) -> Result<BlobId>;

    /// Retrieves full binary payload and metadata by [`BlobId`].
    async fn get(&self, id: &BlobId) -> Result<BlobData>;

    /// Inspects blob metadata and byte length without loading payload bytes into memory.
    async fn head(&self, id: &BlobId) -> Result<BlobMeta>;

    /// Reads up to `limit` bytes starting at `offset` without loading the full blob into RAM
    /// (disk/object backends override with positional `pread` or HTTP `Range` requests).
    async fn get_range(&self, id: &BlobId, offset: u64, limit: usize) -> Result<Bytes> {
        let blob = self.get(id).await?;
        let total = blob.bytes.len();
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
        let end = start.saturating_add(limit).min(total);
        Ok(blob.bytes.slice(start..end))
    }

    /// Promotes the given [`BlobId`]s from ephemeral TTL state to permanent retention.
    async fn pin(&self, ids: &[BlobId]) -> Result<()>;

    /// Garbage-collects unpinned ephemeral blobs whose last-touched timestamp is strictly older
    /// than `cutoff_ms`, returning the count of removed blobs.
    async fn sweep_expired(&self, cutoff_ms: i64) -> Result<u64>;
}

/// Collects unique [`BlobId`]s referenced anywhere inside `kind` in deterministic sorted order.
pub(crate) fn extract_blob_ids(kind: &EventKind) -> Vec<BlobId> {
    let parts = match kind {
        EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => parts.as_slice(),
        EventKind::Assistant(turn) => turn.parts.as_slice(),
    };
    let mut unique = BTreeSet::new();
    for part in parts {
        if let Part::Blob { id, .. } = part {
            unique.insert(id.clone());
        }
    }
    unique.into_iter().collect()
}

/// Enforces the pin-before-append invariant for `Timeline::Main` events, skipping I/O when no blobs exist.
pub(crate) async fn pin_event_blobs(blobs: &dyn BlobStore, kind: &EventKind) -> Result<()> {
    let ids = extract_blob_ids(kind);
    if ids.is_empty() {
        return Ok(());
    }
    blobs.pin(&ids).await
}
