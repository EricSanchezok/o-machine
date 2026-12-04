// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Five orthogonal persistence boundaries (`EventStore`, `BotStore`, `StateStore`, `BlobStore`,
//! `SecretStore`), three-timeline `Timeline` isolation, and pin-before-append helpers.

use std::collections::BTreeSet;

use async_trait::async_trait;
use proto::event::{BlobData, Event, EventKind, EventStream, Part, Source};
use proto::{BlobId, BotId, Bytes, SourceId, Value};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{KernelError, Result, StoreErrorKind};
use crate::telemetry::{Usage, UsageSummary};

/// Draft event submitted to [`EventStore::append`] (`id` and `created_at` are assigned atomically).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// Owning timeline partition (`Foreground`, `Bot(id)`, or `Channel(id)`).
    pub stream: EventStream,
    /// Associated external channel or actor origin (`None` for purely internal assistant/tool steps).
    pub source: Option<Source>,
    /// Event payload.
    pub kind: EventKind,
    /// `true` if generation or tool execution was preempted mid-step before natural completion.
    pub interrupted: bool,
    /// Optional client idempotency key deduplicated under `(stream, idempotency_key)`.
    pub idempotency_key: Option<String>,
}

impl NewEvent {
    /// Constructs a Foreground consciousness draft event (`EventStream::Foreground`).
    #[inline]
    pub fn foreground(source: Option<Source>, kind: EventKind, interrupted: bool) -> Self {
        Self {
            stream: EventStream::Foreground,
            source,
            kind,
            interrupted,
            idempotency_key: None,
        }
    }

    /// Constructs a specialist `Bot` sub-tape draft event (`EventStream::Bot(bot_id)`).
    #[inline]
    pub fn bot(bot_id: BotId, source: Option<Source>, kind: EventKind, interrupted: bool) -> Self {
        Self {
            stream: EventStream::Bot(bot_id),
            source,
            kind,
            interrupted,
            idempotency_key: None,
        }
    }

    /// Constructs a user-facing external channel ledger event (`EventStream::Channel(channel_id)`).
    #[inline]
    pub fn channel(
        channel_id: SourceId,
        source: Option<Source>,
        kind: EventKind,
        idempotency_key: Option<String>,
    ) -> Self {
        Self {
            stream: EventStream::Channel(channel_id),
            source,
            kind,
            interrupted: false,
            idempotency_key,
        }
    }
}

/// Atomic deduplication result of [`EventStore::append`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendOutcome {
    /// A brand-new event row was persisted on the tape.
    Created(Event),
    /// Matched an existing `(stream, idempotency_key)` entry without inserting a duplicate.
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

/// Strongly typed selector over the three disjoint [`EventStream`] partitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeline<'a> {
    /// Singleton Foreground mind consciousness tape.
    Foreground,
    /// Isolated trajectory sub-tape of a specialist `Bot`.
    Bot(&'a str),
    /// User-visible external channel conversation ledger (`DataClientFrame::Sync`).
    Channel(&'a str),
}

impl Timeline<'_> {
    /// Returns `true` when `stream` belongs to this [`Timeline`] partition.
    #[inline]
    pub fn matches(&self, stream: &EventStream) -> bool {
        match (self, stream) {
            (Self::Foreground, EventStream::Foreground) => true,
            (Self::Bot(want), EventStream::Bot(got)) => got.as_str() == *want,
            (Self::Channel(want), EventStream::Channel(got)) => got.as_str() == *want,
            _ => false,
        }
    }
}

/// Authoritative append-only event tape boundary.
#[async_trait]
pub trait EventStore: Send + Sync {
    /// Appends an event atomically, deduplicating external inputs when `idempotency_key` is set.
    async fn append(&self, event: NewEvent) -> Result<AppendOutcome>;

    /// Lists up to `limit` events on `timeline` in ascending `id` order strictly after `since_id`.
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

/// Lifecycle state of a specialist `Bot` persisted in [`BotStore`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStatus {
    /// Sleeping at zero RAM/coroutine cost, ready to wake on incoming `talk`.
    #[default]
    Idle,
    /// Actively executing or queued for a `BotPool` concurrency slot.
    Running,
    /// Last run terminated due to an unhandled provider, crash, or stuck-loop error.
    Failed,
    /// Last run was explicitly halted via `stop` (`Bot` remains addressable via `talk`).
    Cancelled,
    /// Soft-archived via `close`; evicted from the 64-slot live roster and closed to new `talk`s.
    Closed,
}

impl BotStatus {
    /// Returns `true` when the `Bot` is actively `Running`.
    #[inline]
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    /// Returns `true` when the `Bot` has been retired via `close`.
    #[inline]
    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }

    /// Stable lowercase status label matching serde representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Closed => "closed",
        }
    }
}

/// Deterministic anchor holding the most recent `EventKind::User` message delivered to a `Bot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAnchor {
    /// `Event::id` of the anchored `User` message on `Timeline::Bot(id)`.
    pub event_id: u64,
    /// Original `Part` payload (preserving sender attribution prefix).
    pub parts: Vec<Part>,
}

/// Authoritative persistent record of a specialist `Bot` stored in [`BotStore`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotRecord {
    /// Unique persistent `Bot` identifier.
    pub id: BotId,
    /// Short human- and model-readable handle (e.g. `"mc-companion"`, `"sqlite-dev"`).
    pub name: String,
    /// One-sentence responsibility shown in Foreground's `Zone 3B` 64-slot roster and Bot's `Zone 0B`.
    pub role: String,
    /// Detailed role instructions combined with `role` inside Bot's static `Zone 0B` system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Current lifecycle state.
    pub status: BotStatus,
    /// Concise 1-2 sentence status note from the Bot's latest run or error (rendered in the 64-slot roster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    /// Highest `Event::id` on `Timeline::Bot(id)` folded into `compacted_summary` (`0` = uncompacted).
    #[serde(default)]
    pub compacted_through_id: u64,
    /// Single-block rolling compaction summary of `Timeline::Bot(id)` up through `compacted_through_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_summary: Option<String>,
    /// Latest `User` message anchor deterministically re-inserted when `event_id <= compacted_through_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<BotAnchor>,
    /// Cumulative token and USD spend across all runs of this `Bot`.
    #[serde(default)]
    pub total_usage: UsageSummary,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Last status/activity update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

/// Compact `Bot` descriptor rendered in Foreground's 64-slot `Zone 3B` roster and `query_bots` pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSummary {
    /// Unique `Bot` identifier.
    pub id: BotId,
    /// Short handle.
    pub name: String,
    /// One-sentence responsibility summary.
    pub role: String,
    /// Current lifecycle state.
    pub status: BotStatus,
    /// Concise 1-2 sentence status note from the Bot's latest run or error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    /// Last update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

impl From<&BotRecord> for BotSummary {
    fn from(rec: &BotRecord) -> Self {
        Self {
            id: rec.id.clone(),
            name: rec.name.clone(),
            role: rec.role.clone(),
            status: rec.status,
            status_note: rec.status_note.clone(),
            updated_at: rec.updated_at,
        }
    }
}

/// Keyset pagination cursor ordering Bots deterministically by `(updated_at DESC, id DESC)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCursor {
    /// `updated_at` timestamp of the last item in the previous page.
    pub updated_at: i64,
    /// Tie-breaking `BotId` of the last item in the previous page.
    pub id: BotId,
}

/// Filter and pagination parameters for [`BotStore::query`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotQuery {
    /// Optional status filter (`None` searches all statuses including `Closed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<BotStatus>,
    /// Optional case-insensitive substring matched against `name`, `role`, and `status_note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    /// Optional keyset cursor returned by a prior [`BotPage`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<BotCursor>,
    /// Maximum items to return.
    pub limit: usize,
}

/// Paginated result returned by [`BotStore::query`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPage {
    /// Matching `BotSummary` items ordered by `(updated_at DESC, id DESC)`.
    pub items: Vec<BotSummary>,
    /// Keyset cursor for fetching the next page (`None` when exhausted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<BotCursor>,
}

/// Persistent specialist `Bot` metadata, compaction cursor, and indexed roster/search store boundary.
#[async_trait]
pub trait BotStore: Send + Sync {
    /// Fetches a full [`BotRecord`] by `id`, if it exists.
    async fn get(&self, id: &BotId) -> Result<Option<BotRecord>>;

    /// Inserts a brand-new [`BotRecord`] once on `spawn`.
    ///
    /// Returns `Err(KernelError::Store { kind: StoreErrorKind::Conflict, .. })` if `record.id` already exists.
    async fn create(&self, record: &BotRecord) -> Result<()>;

    /// Transitions `BotRecord::status` and optionally updates `status_note` without touching
    /// static profile fields, compaction state, anchor, or `total_usage`.
    ///
    /// - `status_note == Some(note)` replaces `BotRecord::status_note`; `None` preserves the existing note.
    /// - Returns `Err(KernelError::BotNotFound)` if `id` does not exist.
    /// - Refuses to transition an already-`Closed` Bot back to any non-`Closed` status
    ///   with `Err(KernelError::BotClosed)` (closing an already-`Closed` Bot is idempotent).
    async fn update_status(
        &self,
        id: &BotId,
        status: BotStatus,
        status_note: Option<&str>,
        updated_at: i64,
    ) -> Result<()>;

    /// Monotonically advances `BotRecord::anchor` when `anchor.event_id` is newer than or equal to
    /// the stored anchor, without touching `status` or static profile fields.
    ///
    /// Returns `Err(KernelError::BotNotFound)` if `id` does not exist.
    async fn update_anchor(&self, id: &BotId, anchor: &BotAnchor, updated_at: i64) -> Result<()>;

    /// Atomically advances `(compacted_through_id, compacted_summary)` iff `compacted_through_id`
    /// strictly exceeds the currently persisted cursor.
    ///
    /// Returns `Ok(true)` when applied, `Ok(false)` when ignored as stale, or `Err(KernelError::BotNotFound)`.
    async fn update_compaction(
        &self,
        id: &BotId,
        compacted_through_id: u64,
        compacted_summary: &str,
        updated_at: i64,
    ) -> Result<bool>;

    /// Atomically accumulates a single inference step's [`Usage`] into `BotRecord::total_usage`
    /// without touching `status`, `status_note`, `anchor`, or compaction fields.
    ///
    /// Returns `Err(KernelError::BotNotFound)` if `id` does not exist.
    async fn record_usage(&self, id: &BotId, usage: &Usage, updated_at: i64) -> Result<()>;

    /// Lists up to `limit` non-`Closed` Bots ordered strictly with `Running` first, then
    /// `(updated_at DESC, id DESC)` to populate Foreground's 64-slot live roster.
    async fn list_roster(&self, limit: usize) -> Result<Vec<BotSummary>>;

    /// Executes a filtered, keyword-searchable, keyset-paginated query ordered by `(updated_at DESC, id DESC)`.
    async fn query(&self, query: &BotQuery) -> Result<BotPage>;
}

/// Derived key-value state and hot-reloadable configuration store boundary.
#[async_trait]
pub trait StateStore: Send + Sync {
    /// Reads the JSON value associated with `key`, if present.
    async fn get(&self, key: &str) -> Result<Option<Value>>;

    /// Inserts or overwrites `key` with `value`.
    async fn set(&self, key: &str, value: Value) -> Result<()>;

    /// Atomically writes `next` iff the stored value at `key` structurally equals `expected`.
    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> Result<bool>;

    /// Deletes `key` (idempotent no-op if absent).
    async fn delete(&self, key: &str) -> Result<()>;

    /// Scans up to `limit` `(key, value)` pairs matching `prefix` in lexicographical key order.
    async fn scan(&self, prefix: &str, limit: usize) -> Result<Vec<(String, Value)>> {
        self.scan_after(prefix, None, limit).await
    }

    /// Scans up to `limit` `(key, value)` pairs matching `prefix` strictly after `after_key`
    /// in lexicographical key order (keyset cursor pagination).
    async fn scan_after(
        &self,
        prefix: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>>;
}

/// Default keyset page size used by [`StateStore::scan_all`].
const STATE_SCAN_PAGE_SIZE: usize = 512;

impl dyn StateStore + '_ {
    /// Paginates through every `(key, value)` pair matching `prefix` in lexicographical order
    /// without truncating at a single page limit.
    pub async fn scan_all(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .scan_after(prefix, cursor.as_deref(), STATE_SCAN_PAGE_SIZE)
                .await?;
            let page_len = page.len();
            if let Some((last_key, _)) = page.last() {
                cursor = Some(last_key.clone());
            }
            all.extend(page);
            if page_len < STATE_SCAN_PAGE_SIZE {
                break;
            }
        }
        Ok(all)
    }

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
    async fn put(&self, data: BlobData) -> Result<BlobId>;

    /// Retrieves full binary payload and metadata by [`BlobId`].
    async fn get(&self, id: &BlobId) -> Result<BlobData>;

    /// Inspects blob metadata and byte length without loading payload bytes into memory.
    async fn head(&self, id: &BlobId) -> Result<BlobMeta>;

    /// Reads up to `limit` bytes starting at `offset` without loading the full blob into RAM.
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

/// Maximum ASCII length of a [`SecretStore`] key within an extension namespace.
pub const MAX_SECRET_KEY_LEN: usize = 128;

/// Returns `true` when `key` is `1..=128` ASCII `[a-zA-Z0-9_.:-]` characters (safe across host vaults).
#[inline]
#[must_use]
pub fn is_valid_secret_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_SECRET_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Host-managed isolated credential vault boundary backing the `secrets` Syscall (`secret.*`).
///
/// Secrets are strictly partitioned by extension `namespace` (`1..=30` `[a-z0-9_-]`), stored
/// outside SQLite/WAL backups (e.g. `0700/0600` host vault files), and deterministically wiped
/// via [`SecretStore::clear_namespace`] when an extension is removed.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Reads a secret value under `(namespace, key)`, returning `None` when absent.
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<String>>;

    /// Persists or replaces a secret value under `(namespace, key)`.
    async fn set(&self, namespace: &str, key: &str, value: String) -> Result<()>;

    /// Deletes a secret under `(namespace, key)`, returning `true` when one existed.
    async fn delete(&self, namespace: &str, key: &str) -> Result<bool>;

    /// Lists sorted secret key names stored under `namespace` without exposing values.
    async fn list_keys(&self, namespace: &str) -> Result<Vec<String>>;

    /// Permanently erases every secret belonging to `namespace`, returning the number removed.
    async fn clear_namespace(&self, namespace: &str) -> Result<usize>;
}

const UNCOMPACTED_PAGE_SIZE: usize = 256;
const MAX_UNCOMPACTED_EVENTS: usize = 4_096;

/// Loads every event on `timeline` strictly after `compacted_through_id` by paginating
/// [`EventStore::list_since`] until `HEAD` is reached.
///
/// If active compaction is disabled and uncompacted history exceeds `MAX_UNCOMPACTED_EVENTS`,
/// falls back to [`EventStore::tail`] (filtered by `id > compacted_through_id`) so the newest
/// events are always preserved rather than truncated from the wrong end.
pub(crate) async fn load_uncompacted_events(
    events: &dyn EventStore,
    timeline: Timeline<'_>,
    compacted_through_id: u64,
) -> Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut cursor = compacted_through_id;

    loop {
        let page = events
            .list_since(timeline, cursor, UNCOMPACTED_PAGE_SIZE)
            .await?;
        let page_len = page.len();
        if let Some(last) = page.last() {
            cursor = last.id;
        }
        out.extend(page);

        if page_len < UNCOMPACTED_PAGE_SIZE {
            return Ok(out);
        }
        if out.len() >= MAX_UNCOMPACTED_EVENTS {
            let tail = events.tail(timeline, MAX_UNCOMPACTED_EVENTS).await?;
            return Ok(tail
                .into_iter()
                .filter(|ev| ev.id > compacted_through_id)
                .collect());
        }
    }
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

/// Enforces the pin-before-append invariant for permanent `Foreground` and `Channel` events.
pub(crate) async fn pin_event_blobs(blobs: &dyn BlobStore, kind: &EventKind) -> Result<()> {
    let ids = extract_blob_ids(kind);
    if ids.is_empty() {
        return Ok(());
    }
    blobs.pin(&ids).await
}
