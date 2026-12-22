// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Five orthogonal persistence boundaries (`EventStore`, `BotStore`, `StateStore`, `BlobStore`,
//! `SecretStore`), three-timeline `Timeline` isolation, and pin-before-append helpers.

pub(crate) mod presentation;

use std::fmt::Write as _;

use async_trait::async_trait;
use proto::event::{BlobData, Event, EventKind, EventStream, Part, Source};
pub use proto::policy::{
    BotPolicy, BotPolicyLayer, BotPolicyPatch, CapabilitySelector, HookSelector,
    MOUNT_POLICY_LAYER, PolicyRule, SlotSelector,
};
pub use proto::store::{
    BlobMeta, BotAnchor, BotCursor, BotPage, BotPatch, BotQuery, BotRecord, BotStatus, BotSummary,
    ForegroundCommit, ForegroundCommitFootprint,
};
use proto::{BlobId, BotId, Bytes, SourceId, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{KernelError, Result, StoreErrorKind};
use crate::telemetry::Usage;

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
    /// Optional validated same-channel causal reply target (`Event::id` on the same `EventStream::Channel`).
    pub reply_to: Option<u64>,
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
            reply_to: None,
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
            reply_to: None,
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
            reply_to: None,
        }
    }

    /// Attaches an optional client idempotency key deduplicated under `(stream, idempotency_key)`.
    #[inline]
    #[must_use]
    pub fn with_idempotency_key(mut self, idempotency_key: Option<String>) -> Self {
        self.idempotency_key = idempotency_key;
        self
    }

    /// Attaches an optional validated same-channel causal reply target (`Event::id`).
    #[inline]
    #[must_use]
    pub const fn with_reply_to(mut self, reply_to: Option<u64>) -> Self {
        self.reply_to = reply_to;
        self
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

impl<'a> From<&'a EventStream> for Timeline<'a> {
    fn from(stream: &'a EventStream) -> Self {
        match stream {
            EventStream::Foreground => Self::Foreground,
            EventStream::Bot(id) => Self::Bot(id.as_str()),
            EventStream::Channel(source) => Self::Channel(source.as_str()),
        }
    }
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

/// Filter criteria for [`EventStore::search`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EventSearchFilter {
    /// Optional case-insensitive substring matched against event text, data, tool names, or sources.
    pub query: Option<String>,
    /// Optional event kind filter (`"user"`, `"assistant"`, `"capability_result"`). Empty = all kinds.
    pub kinds: Vec<String>,
    /// Optional inclusive lower Unix-ms timestamp bound.
    pub since_ms: Option<i64>,
    /// Optional inclusive upper Unix-ms timestamp bound.
    pub until_ms: Option<i64>,
    /// Optional backward pagination cursor (`id < before_id`).
    pub before_id: Option<u64>,
    /// Maximum number of matching events to return in ascending `Event::id` order.
    pub limit: usize,
}

/// Persisted summary row for one `Timeline::Channel` ledger returned by [`EventStore::list_channels`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedChannelSummary {
    /// Authoritative channel [`SourceId`].
    pub source_id: SourceId,
    /// Latest persisted `Event::id` on `Timeline::Channel(source_id)`.
    pub last_event_id: u64,
    /// Unix-ms timestamp of the latest persisted event.
    pub last_event_at_ms: i64,
    /// Total persisted events on `Timeline::Channel(source_id)`.
    pub event_count: u64,
}

/// Point-in-time committed head of `Timeline::Foreground`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForegroundHead {
    /// Latest committed Foreground version (`0` when no Foreground commits exist yet).
    pub version: u64,
    /// Highest committed `Event::id` on `Timeline::Foreground` at `version` (`0` when empty).
    pub last_event_id: u64,
}

/// Atomic CAS outcome of [`EventStore::commit_foreground`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForegroundCommitOutcome {
    /// Batch persisted atomically as `commit.version == expected_version + 1`.
    Committed {
        /// Persisted versioned commit ledger record.
        commit: ForegroundCommit,
        /// Newly assigned persisted events in ascending `Event::id` order.
        events: Vec<Event>,
    },
    /// Rejected without writing because committed history advanced beyond `expected_version`.
    VersionConflict {
        /// Current committed Foreground version observed by the store.
        current_version: u64,
    },
}

/// Builds a bounded [`ForegroundCommitFootprint`] for a single event appended directly onto
/// `Timeline::Foreground` (for example passive `event.append("foreground")`).
#[must_use]
pub fn summarize_passive_foreground_event(event: &Event) -> ForegroundCommitFootprint {
    const MAX_PASSIVE_SUMMARY_BYTES: usize = 256;

    let raw = match &event.kind {
        EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => {
            flatten_parts_preview(parts)
        }
        EventKind::Assistant(turn) => flatten_parts_preview(&turn.parts),
    };
    let compact = crate::text::collapse_whitespace(&raw);
    let summary = crate::text::truncate_utf8(&compact, MAX_PASSIVE_SUMMARY_BYTES, "...");
    ForegroundCommitFootprint {
        reads: Vec::new(),
        writes: Vec::new(),
        summary,
    }
}

pub(crate) fn flatten_parts_preview(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(text);
            }
            Part::Blob { mime, name, .. } => {
                if !out.is_empty() {
                    out.push(' ');
                }
                if let Some(n) = name {
                    let _ = write!(out, "[blob:{n} {mime}]");
                } else {
                    let _ = write!(out, "[blob:{mime}]");
                }
            }
            Part::Data { kind, .. } => {
                if !out.is_empty() {
                    out.push(' ');
                }
                let _ = write!(out, "[data:{kind}]");
            }
        }
    }
    out
}

/// Canonical shared event filter predicate used by all [`EventStore::search`] backends to ensure
/// exact cross-backend parity across timestamps, event kinds, and case-insensitive substring queries.
#[must_use]
pub fn matches_event_search_filter(event: &Event, filter: &EventSearchFilter) -> bool {
    if let Some(before) = filter.before_id
        && event.id >= before
    {
        return false;
    }
    if let Some(since) = filter.since_ms
        && event.created_at < since
    {
        return false;
    }
    if let Some(until) = filter.until_ms
        && event.created_at > until
    {
        return false;
    }
    if !filter.kinds.is_empty() {
        let kind_name = match &event.kind {
            EventKind::User { .. } => "user",
            EventKind::Assistant(_) => "assistant",
            EventKind::CapabilityResult { .. } => "capability_result",
        };
        if !filter
            .kinds
            .iter()
            .any(|k| k.eq_ignore_ascii_case(kind_name))
        {
            return false;
        }
    }
    if let Some(raw_query) = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = raw_query.to_lowercase();
        if !event_matches_query(event, &needle) {
            return false;
        }
    }
    true
}

fn event_matches_query(event: &Event, needle_lower: &str) -> bool {
    if let Some(src) = &event.source
        && (src.id.as_str().to_lowercase().contains(needle_lower)
            || src.kind.to_lowercase().contains(needle_lower))
    {
        return true;
    }
    match &event.kind {
        EventKind::User { parts } => parts_match_query(parts, needle_lower),
        EventKind::Assistant(turn) => {
            parts_match_query(&turn.parts, needle_lower)
                || turn.calls.iter().any(|call| {
                    call.name.to_lowercase().contains(needle_lower)
                        || serde_json::to_string(&call.args)
                            .is_ok_and(|s| s.to_lowercase().contains(needle_lower))
                })
                || turn.reasoning.iter().any(|r| {
                    r.text
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(needle_lower))
                })
        }
        EventKind::CapabilityResult { call_id, parts, .. } => {
            call_id.to_lowercase().contains(needle_lower) || parts_match_query(parts, needle_lower)
        }
    }
}

fn parts_match_query(parts: &[Part], needle_lower: &str) -> bool {
    parts.iter().any(|part| match part {
        Part::Text { text } => text.to_lowercase().contains(needle_lower),
        Part::Blob { id, mime, name } => {
            id.as_str().to_lowercase().contains(needle_lower)
                || mime.to_lowercase().contains(needle_lower)
                || name
                    .as_deref()
                    .is_some_and(|n| n.to_lowercase().contains(needle_lower))
        }
        Part::Data { kind, payload } => {
            kind.to_lowercase().contains(needle_lower)
                || serde_json::to_string(payload)
                    .is_ok_and(|s| s.to_lowercase().contains(needle_lower))
        }
    })
}

/// Authoritative append-only event tape boundary.
#[async_trait]
pub trait EventStore: Send + Sync {
    /// Appends an event atomically, deduplicating external inputs when `idempotency_key` is set.
    async fn append(&self, event: NewEvent) -> Result<AppendOutcome>;

    /// Returns `true` when an event with `(timeline, idempotency_key)` is already committed.
    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> Result<bool>;

    /// Lists up to `limit` events on `timeline` in ascending `id` order strictly after `since_id`.
    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> Result<Vec<Event>>;

    /// Lists up to `limit` latest events on `timeline` strictly before `before_id`
    /// (or the latest `limit` events when `before_id` is `None`), returned in ascending `id` order.
    async fn list_before(
        &self,
        timeline: Timeline<'_>,
        before_id: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Event>>;

    /// Returns up to `limit` events on `timeline` within `[start_id, end_id]` inclusive in ascending order.
    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> Result<Vec<Event>>;

    /// Scans `timeline` backward (optionally before `filter.before_id`) matching `filter`,
    /// returning up to `filter.limit` matching events in ascending `Event::id` order.
    async fn search(
        &self,
        timeline: Timeline<'_>,
        filter: &EventSearchFilter,
    ) -> Result<Vec<Event>>;

    /// Lists persisted `Timeline::Channel` ledgers ordered by `last_event_id DESC`, up to `limit`.
    async fn list_channels(&self, limit: usize) -> Result<Vec<PersistedChannelSummary>>;

    /// Returns the latest committed `(version, last_event_id)` head of `Timeline::Foreground`.
    async fn foreground_head(&self) -> Result<ForegroundHead>;

    /// Lists all [`ForegroundCommit`] records strictly after `since_version` in ascending version order.
    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> Result<Vec<ForegroundCommit>>;

    /// Atomically commits a non-empty batch of `EventStream::Foreground` events iff the current
    /// committed version equals `expected_version`, incrementing `version` by 1 in the same transaction.
    async fn commit_foreground(
        &self,
        expected_version: u64,
        turn_id: Option<u64>,
        events: Vec<NewEvent>,
        footprint: ForegroundCommitFootprint,
    ) -> Result<ForegroundCommitOutcome>;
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
    /// static profile fields, policy, compaction state, anchor, or `total_usage`.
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

    /// Atomically refines `BotRecord::status_note` iff the record currently has
    /// `status == expected_status` and `status_note == Some(expected_note)`, without mutating
    /// `status`, `updated_at`, or any other field.
    ///
    /// Returns `Ok(true)` when applied and `Ok(false)` if the Bot is missing or either guard
    /// no longer matches (e.g., a newer run started, the Bot closed, or the note already changed).
    async fn update_status_note(
        &self,
        id: &BotId,
        expected_status: BotStatus,
        expected_note: &str,
        new_note: &str,
    ) -> Result<bool>;

    /// Atomically updates mutable profile (`name`, `role`, `instructions`) and/or [`BotPolicy`]
    /// fields without touching `status`, `status_note`, `anchor`, compaction state, or `total_usage`.
    ///
    /// - Returns `Err(KernelError::BotNotFound)` if `id` does not exist.
    /// - Refuses to mutate an already-`Closed` Bot with `Err(KernelError::BotClosed)`.
    async fn patch(&self, id: &BotId, patch: &BotPatch, updated_at: i64) -> Result<BotRecord>;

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

    /// Lists up to `limit` non-`Closed` Bots with `policy.in_roster == true` ordered strictly with
    /// `Running` first, then `(updated_at DESC, id DESC)` to populate Foreground's 64-slot live roster.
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

/// Canonical owner for durable message presentations and permanent Foreground and Channel attachments.
pub const BLOB_PIN_OWNER_EVENTS: &str = "kernel:events";

/// Canonical pin owner prefix for durable cloud `Skill` files (`"kernel:skill:<name>"`).
pub const BLOB_PIN_OWNER_SKILL_PREFIX: &str = "kernel:skill:";

/// Canonical pin owner prefix for ephemeral extension-mounted remote `Skill` files
/// (`"kernel:remote_skill:<source_id>:<epoch>"`), cleared on disconnect and startup recovery.
pub const BLOB_PIN_OWNER_REMOTE_SKILL_PREFIX: &str = "kernel:remote_skill:";

/// Canonical pin owner prefix for short-lived inbox presentation reservations
/// (`"kernel:inbox_presentation:<rand>"`), cleared on delivery completion, drop, or recovery.
pub(crate) const BLOB_PIN_OWNER_INBOX_PRESENTATION_PREFIX: &str = "kernel:inbox_presentation:";

/// Incremental chunk-push streaming writer returned by [`BlobStore::begin_put`].
///
/// Dropping an unfinished [`BlobWriter`] aborts the staged upload and reclaims temporary staging
/// resources without leaving dangling entries in storage.
#[async_trait]
pub trait BlobWriter: Send {
    /// Appends `chunk` to the staged payload, failing fast if cumulative bytes exceed `max_bytes`.
    async fn write_chunk(&mut self, chunk: Bytes) -> Result<()>;

    /// Flushes staged bytes, computes the canonical content-addressed [`BlobId`], atomically
    /// commits the blob, and returns its authoritative [`BlobMeta`].
    async fn finish(self: Box<Self>) -> Result<BlobMeta>;
}

/// Content-addressed multimodal asset and offloaded tool-output store boundary.
// Source: containerd Content Store GC & Lease Grace Periods — https://github.com/containerd/containerd/blob/main/docs/garbage-collection.md
// Derived: owner-scoped pins (`blob_pins(blob_id, owner)`) + refreshing ephemeral touch timestamps
// on deduplicated `put` and final `unpin` prevents cross-owner unpin leaks and TOCTOU races between
// concurrent blob reads/uploads and `sweep_expired`.
#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Stores binary data deduplicated by content digest, defaulting to ephemeral TTL state.
    async fn put(&self, data: BlobData) -> Result<BlobId>;

    /// Opens an incremental streaming writer enforcing `max_bytes` so large uploads never buffer
    /// entire payloads in RAM.
    async fn begin_put(
        &self,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> Result<Box<dyn BlobWriter>>;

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

    /// Atomically pins `ids` under `owner` (all-or-nothing; fails with [`KernelError::BlobNotFound`]
    /// if any ID is missing, or [`KernelError::InvalidArgument`] when `owner` is blank).
    async fn pin(&self, owner: &str, ids: &[BlobId]) -> Result<()>;

    /// Releases `owner`'s pins on `ids`, returning the number of pin associations removed.
    ///
    /// Blobs whose remaining pin count drops to zero return to ephemeral TTL retention with a
    /// refreshed `last_touched_at` grace timestamp so concurrent downloads never fail mid-transfer.
    async fn unpin(&self, owner: &str, ids: &[BlobId]) -> Result<u64>;

    /// Releases every pin held by `owner`, returning the number of pin associations removed.
    ///
    /// Blobs whose remaining pin count drops to zero return to ephemeral TTL retention with a
    /// refreshed `last_touched_at` grace timestamp.
    async fn clear_pins(&self, owner: &str) -> Result<u64>;

    /// Releases every pin whose owner begins with `owner_prefix`, returning the number of pin
    /// associations removed.
    ///
    /// Blobs whose remaining pin count drops to zero return to ephemeral TTL retention with a
    /// refreshed `last_touched_at` grace timestamp.
    async fn clear_pins_by_prefix(&self, owner_prefix: &str) -> Result<u64>;

    /// Atomically removes a single blob if and only if it holds zero active pins (`pinned == 0`).
    ///
    /// Returns `Ok(true)` if the unpinned blob was deleted, or `Ok(false)` when absent or pinned.
    async fn delete_unpinned(&self, id: &BlobId) -> Result<bool>;

    /// Garbage-collects unpinned ephemeral blobs whose last-touched timestamp is strictly older
    /// than `cutoff_ms`, returning the count of removed blobs.
    async fn sweep_expired(&self, cutoff_ms: i64) -> Result<u64>;
}

/// Maximum ASCII length of a [`SecretStore`] key within an extension namespace.
pub const MAX_SECRET_KEY_LEN: usize = 128;

/// Default maximum number of secrets allowed in a single extension namespace (`256`).
pub const DEFAULT_MAX_SECRET_KEYS_PER_NAMESPACE: usize = 256;

/// Default maximum UTF-8 byte length of a single secret value (`64 KiB`).
pub const DEFAULT_MAX_SECRET_VALUE_BYTES: usize = 64 * 1024;

/// Default maximum aggregate plaintext key+value bytes per namespace (`1 MiB`).
pub const DEFAULT_MAX_SECRET_NAMESPACE_BYTES: usize = 1024 * 1024;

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
/// Secrets are strictly partitioned by extension `namespace` (`1..=30` `[a-z0-9-]`), encrypted
/// outside SQLite/WAL backups (e.g. `0700/0600` AEAD vault files), and deterministically wiped
/// via [`SecretStore::clear_namespace`] when an extension is removed.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Reads a secret value under `(namespace, key)`, returning `None` when absent.
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<String>>;

    /// Persists or replaces a secret value under `(namespace, key)`.
    async fn set(&self, namespace: &str, key: &str, value: String) -> Result<()>;

    /// Atomically updates or deletes `(namespace, key)` iff the current stored value equals
    /// `expected` (comparing with constant-time equality when both are `Some`).
    ///
    /// - `expected = None, next = Some(v)` creates only when absent.
    /// - `expected = Some(old), next = Some(new)` atomically rotates a credential.
    /// - `expected = Some(old), next = None` conditionally deletes the key.
    async fn compare_and_set(
        &self,
        namespace: &str,
        key: &str,
        expected: Option<&str>,
        next: Option<String>,
    ) -> Result<bool>;

    /// Deletes a secret under `(namespace, key)`, returning `true` when one existed.
    async fn delete(&self, namespace: &str, key: &str) -> Result<bool>;

    /// Lists sorted secret key names stored under `namespace` without exposing values.
    async fn list_keys(&self, namespace: &str) -> Result<Vec<String>>;

    /// Permanently erases every secret belonging to `namespace`, returning the number removed.
    async fn clear_namespace(&self, namespace: &str) -> Result<usize>;
}

const UNCOMPACTED_PAGE_SIZE: usize = 256;
const MAX_UNCOMPACTED_EVENTS: usize = 4_096;

/// Loads events on `timeline` strictly after `compacted_through_id`, optionally capped at
/// `through_event_id` (`None` reads through live `HEAD`; `Some(bound)` freezes reads at `bound`).
///
/// If active compaction is disabled and uncompacted history exceeds `MAX_UNCOMPACTED_EVENTS`,
/// preserves the newest events within the requested range rather than truncating from the tail.
pub(crate) async fn load_uncompacted_events(
    events: &dyn EventStore,
    timeline: Timeline<'_>,
    compacted_through_id: u64,
    through_event_id: Option<u64>,
) -> Result<Vec<Event>> {
    if let Some(bound) = through_event_id
        && bound <= compacted_through_id
    {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let mut cursor = compacted_through_id;

    loop {
        let page = match through_event_id {
            Some(bound) => {
                let start = cursor.saturating_add(1);
                if start > bound {
                    return Ok(out);
                }
                events
                    .range(timeline, start, bound, UNCOMPACTED_PAGE_SIZE)
                    .await?
            }
            None => {
                events
                    .list_since(timeline, cursor, UNCOMPACTED_PAGE_SIZE)
                    .await?
            }
        };
        let page_len = page.len();
        if let Some(last) = page.last() {
            cursor = last.id;
        }
        out.extend(page);

        if page_len < UNCOMPACTED_PAGE_SIZE {
            return Ok(out);
        }
        if out.len() >= MAX_UNCOMPACTED_EVENTS {
            let before = through_event_id.map(|bound| bound.saturating_add(1));
            let tail = events
                .list_before(timeline, before, MAX_UNCOMPACTED_EVENTS)
                .await?;
            return Ok(tail
                .into_iter()
                .filter(|ev| ev.id > compacted_through_id)
                .collect());
        }
    }
}

/// Keep the pin-before-append invariant on all three tapes. Foreground batches use
/// the same retention rule before their single transactional commit.
pub(crate) async fn append_pinned_event(
    events: &dyn EventStore,
    blobs: &dyn BlobStore,
    event: NewEvent,
) -> Result<AppendOutcome> {
    pin_event_blobs(blobs, &event).await?;
    events.append(event).await
}

pub(crate) async fn pin_event_blobs(blobs: &dyn BlobStore, event: &NewEvent) -> Result<()> {
    let plan = presentation::presentation_pin_plan(blobs, event.kind.message_parts()).await?;
    let mut ids = plan
        .as_ref()
        .map_or_else(Vec::new, presentation::PresentationPinPlan::all_ids);
    // Explicit presentations survive on every tape. Ordinary Bot work files keep their TTL.
    if !matches!(event.stream, EventStream::Bot(_)) {
        let parts = match &event.kind {
            EventKind::CapabilityResult { parts, .. } => parts.as_slice(),
            kind => kind.message_parts(),
        };
        for part in parts {
            if let Part::Blob { id, .. } = part {
                ids.push(id.clone());
            }
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    ids.sort_unstable();
    ids.dedup();
    blobs
        .pin(BLOB_PIN_OWNER_EVENTS, &ids)
        .await
        .map_err(|err| match &plan {
            Some(plan) => plan.map_pin_error(err),
            None => err,
        })
}

/// Verifies that `reply_to`, when present, refers to an existing persisted event strictly
/// within `Timeline::Channel(channel_id)`.
///
/// Fails closed on `0`, missing IDs, and events belonging to any other channel or internal
/// timeline without leaking the existence or name of other streams.
pub(crate) async fn validate_channel_reply_to(
    events: &dyn EventStore,
    channel_id: &SourceId,
    reply_to: Option<u64>,
) -> Result<Option<u64>> {
    let Some(ref_id) = reply_to else {
        return Ok(None);
    };
    if ref_id == 0 {
        return Err(KernelError::InvalidArgument(
            "'reply_to' must be a positive event ID (>= 1)".to_owned(),
        ));
    }
    let found = events
        .range(Timeline::Channel(channel_id.as_str()), ref_id, ref_id, 1)
        .await?;
    if found.is_empty() {
        return Err(KernelError::InvalidArgument(format!(
            "reply_to event #{ref_id} was not found on channel '{channel_id}'; omit 'reply_to' for a standalone message, or target the channel that owns #{ref_id}"
        )));
    }
    Ok(Some(ref_id))
}

/// `StateStore` key prefix persisting unconsumed `Timeline::Channel` receipts until Foreground drains them.
pub(crate) const PENDING_CHANNEL_PREFIX: &str = "kernel:channel:pending:";

/// Formats the canonical `StateStore` key for a pending `Timeline::Channel` receipt.
pub(crate) fn pending_channel_key(event_id: u64) -> String {
    format!("{PENDING_CHANNEL_PREFIX}{event_id:020}")
}

/// Formats the canonical `Timeline::Foreground` idempotency key anchoring a channel-triggered
/// input so crash recovery skips already-committed inputs without re-enqueuing duplicates.
pub(crate) fn channel_input_idempotency_key(channel_event_id: u64) -> String {
    format!("kernel:channel_input:{channel_event_id}")
}
