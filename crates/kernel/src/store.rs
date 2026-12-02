// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Persistence boundaries (`EventStore`, `StateStore`, `BlobStore`) and pin-before-append helpers.

use std::collections::BTreeSet;

use async_trait::async_trait;
use proto::event::{BlobData, Event, EventKind, Part, Source};
use proto::{BlobId, JobId, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;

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
}

/// Content-addressed multimodal asset and offloaded tool-output store boundary.
#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Stores binary data (deduplicating by SHA-256 and defaulting to ephemeral TTL state).
    async fn put(&self, data: BlobData) -> Result<BlobId>;

    /// Retrieves binary data by [`BlobId`] string slice.
    async fn get(&self, id: &str) -> Result<BlobData>;

    /// Promotes the given [`BlobId`]s from ephemeral TTL state to permanent retention.
    async fn pin(&self, ids: &[BlobId]) -> Result<()>;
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

#[cfg(test)]
mod tests {
    use proto::BlobId;
    use proto::event::{EventKind, Part};

    use super::extract_blob_ids;

    #[test]
    fn extract_blob_ids_deduplicates_and_sorts() {
        let Ok(b2) = BlobId::new("sha256:bbb") else {
            panic!("valid id");
        };
        let Ok(b1) = BlobId::new("sha256:aaa") else {
            panic!("valid id");
        };
        let kind = EventKind::User {
            parts: vec![
                Part::text("check these"),
                Part::blob(b2.clone(), "image/png", None),
                Part::blob(b1.clone(), "image/png", None),
                Part::blob(b2.clone(), "image/png", None),
            ],
        };
        assert_eq!(extract_blob_ids(&kind), vec![b1, b2]);
    }
}
