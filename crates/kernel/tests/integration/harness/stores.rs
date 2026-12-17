// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic in-memory reference stores (`EventStore`, `BotStore`, `StateStore`, `BlobStore`,
//! `Telemetry`) enforcing three-timeline isolation, pin-before-append, CAS, and roster indexing.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::store::{
    AppendOutcome, BlobMeta, BlobStore, BlobWriter, BotAnchor, BotCursor, BotPage, BotQuery,
    BotRecord, BotStatus, BotStore, BotSummary, EventSearchFilter, EventStore, NewEvent,
    PersistedChannelSummary, StateStore, Timeline, matches_event_search_filter,
};
use kernel::telemetry::{
    MetricsPoint, Telemetry, TelemetryEntry, TelemetryPruneReport, TraceRecord, Usage, UsageRecord,
    UsageSummary,
};
use kernel::{Clock, KernelError, StoreErrorKind};
use proto::event::{BlobData, Event, EventKind, EventStream, Part};
use proto::{BlobId, BotId, Bytes, SourceId, Value};

struct StoredBlob {
    data: BlobData,
    last_touched_at: i64,
}

#[derive(Default)]
struct BlobState {
    blobs: HashMap<BlobId, StoredBlob>,
    pin_owners: HashMap<BlobId, BTreeSet<String>>,
}

pub(crate) struct TestBlobStore {
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<BlobState>>,
}

impl TestBlobStore {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            state: Arc::new(Mutex::new(BlobState::default())),
        }
    }

    pub(crate) fn is_pinned(&self, id: &BlobId) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pin_owners
            .get(id)
            .is_some_and(|owners| !owners.is_empty())
    }
}

struct TestBlobWriter {
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<BlobState>>,
    mime: String,
    name: Option<String>,
    max_bytes: u64,
    buf: Vec<u8>,
}

#[async_trait]
impl BlobWriter for TestBlobWriter {
    async fn write_chunk(&mut self, chunk: Bytes) -> kernel::Result<()> {
        let next_len = u64::try_from(self.buf.len())
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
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
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in &bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let id = BlobId::new(format!("fnv64:{hash:016x}:{}", bytes.len()))?;
        let now_ms = self.clock.now_ms();
        let data = BlobData::new(self.mime, self.name, bytes);

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pinned = state
            .pin_owners
            .get(&id)
            .is_some_and(|owners| !owners.is_empty());
        let entry = state
            .blobs
            .entry(id.clone())
            .and_modify(|existing| existing.last_touched_at = now_ms)
            .or_insert(StoredBlob {
                data,
                last_touched_at: now_ms,
            });
        Ok(BlobMeta {
            id,
            mime: entry.data.mime.clone(),
            name: entry.data.name.clone(),
            size_bytes: u64::try_from(entry.data.bytes.len()).unwrap_or(u64::MAX),
            pinned,
        })
    }
}

#[async_trait]
impl BlobStore for TestBlobStore {
    async fn put(&self, data: BlobData) -> kernel::Result<BlobId> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in &data.bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let id = BlobId::new(format!("fnv64:{hash:016x}:{}", data.bytes.len()))?;
        let now_ms = self.clock.now_ms();

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .blobs
            .entry(id.clone())
            .and_modify(|existing| existing.last_touched_at = now_ms)
            .or_insert(StoredBlob {
                data,
                last_touched_at: now_ms,
            });
        Ok(id)
    }

    async fn begin_put(
        &self,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> kernel::Result<Box<dyn BlobWriter>> {
        Ok(Box::new(TestBlobWriter {
            clock: Arc::clone(&self.clock),
            state: Arc::clone(&self.state),
            mime,
            name,
            max_bytes,
            buf: Vec::new(),
        }))
    }

    async fn get(&self, id: &BlobId) -> kernel::Result<BlobData> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .blobs
            .get(id)
            .map(|entry| entry.data.clone())
            .ok_or_else(|| KernelError::BlobNotFound(id.clone()))
    }

    async fn head(&self, id: &BlobId) -> kernel::Result<BlobMeta> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = state
            .blobs
            .get(id)
            .ok_or_else(|| KernelError::BlobNotFound(id.clone()))?;
        Ok(BlobMeta {
            id: id.clone(),
            mime: entry.data.mime.clone(),
            name: entry.data.name.clone(),
            size_bytes: u64::try_from(entry.data.bytes.len()).unwrap_or(u64::MAX),
            pinned: state
                .pin_owners
                .get(id)
                .is_some_and(|owners| !owners.is_empty()),
        })
    }

    async fn pin(&self, owner: &str, ids: &[BlobId]) -> kernel::Result<()> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(KernelError::InvalidArgument(
                "blob pin owner must not be empty".to_owned(),
            ));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for id in ids {
            if !state.blobs.contains_key(id) {
                return Err(KernelError::BlobNotFound(id.clone()));
            }
        }
        for id in ids {
            state
                .pin_owners
                .entry(id.clone())
                .or_default()
                .insert(owner.to_owned());
        }
        Ok(())
    }

    async fn unpin(&self, owner: &str, ids: &[BlobId]) -> kernel::Result<u64> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(KernelError::InvalidArgument(
                "blob pin owner must not be empty".to_owned(),
            ));
        }
        let now_ms = self.clock.now_ms();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut removed = 0_u64;
        for id in ids {
            let became_unpinned = if let Some(owners) = state.pin_owners.get_mut(id)
                && owners.remove(owner)
            {
                removed = removed.saturating_add(1);
                if owners.is_empty() {
                    state.pin_owners.remove(id);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if became_unpinned && let Some(entry) = state.blobs.get_mut(id) {
                entry.last_touched_at = entry.last_touched_at.max(now_ms);
            }
        }
        Ok(removed)
    }

    async fn clear_pins(&self, owner: &str) -> kernel::Result<u64> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(KernelError::InvalidArgument(
                "blob pin owner must not be empty".to_owned(),
            ));
        }
        let now_ms = self.clock.now_ms();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut removed = 0_u64;
        let mut became_unpinned = Vec::new();
        for (id, owners) in &mut state.pin_owners {
            if owners.remove(owner) {
                removed = removed.saturating_add(1);
                if owners.is_empty() {
                    became_unpinned.push(id.clone());
                }
            }
        }
        for id in became_unpinned {
            state.pin_owners.remove(&id);
            if let Some(entry) = state.blobs.get_mut(&id) {
                entry.last_touched_at = entry.last_touched_at.max(now_ms);
            }
        }
        Ok(removed)
    }

    async fn clear_pins_by_prefix(&self, owner_prefix: &str) -> kernel::Result<u64> {
        let prefix = owner_prefix.trim();
        if prefix.is_empty() {
            return Err(KernelError::InvalidArgument(
                "blob pin owner prefix must not be empty".to_owned(),
            ));
        }
        let now_ms = self.clock.now_ms();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut removed = 0_u64;
        let mut became_unpinned = Vec::new();
        for (id, owners) in &mut state.pin_owners {
            let before = owners.len();
            owners.retain(|o| !o.starts_with(prefix));
            let delta = before.saturating_sub(owners.len());
            if delta > 0 {
                removed = removed.saturating_add(u64::try_from(delta).unwrap_or(u64::MAX));
                if owners.is_empty() {
                    became_unpinned.push(id.clone());
                }
            }
        }
        for id in became_unpinned {
            state.pin_owners.remove(&id);
            if let Some(entry) = state.blobs.get_mut(&id) {
                entry.last_touched_at = entry.last_touched_at.max(now_ms);
            }
        }
        Ok(removed)
    }

    async fn delete_unpinned(&self, id: &BlobId) -> kernel::Result<bool> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .pin_owners
            .get(id)
            .is_some_and(|owners| !owners.is_empty())
        {
            return Ok(false);
        }
        Ok(state.blobs.remove(id).is_some())
    }

    async fn sweep_expired(&self, cutoff_ms: i64) -> kernel::Result<u64> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pinned: HashSet<BlobId> = state
            .pin_owners
            .iter()
            .filter(|(_, owners)| !owners.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        let before = state.blobs.len();
        state
            .blobs
            .retain(|id, entry| pinned.contains(id) || entry.last_touched_at >= cutoff_ms);
        let removed = before.saturating_sub(state.blobs.len());
        Ok(u64::try_from(removed).unwrap_or(u64::MAX))
    }
}

fn referenced_blob_ids(kind: &EventKind) -> BTreeSet<BlobId> {
    let parts = match kind {
        EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => parts.as_slice(),
        EventKind::Assistant(turn) => turn.parts.as_slice(),
    };
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Blob { id, .. } => Some(id.clone()),
            Part::Text { .. } | Part::Data { .. } => None,
        })
        .collect()
}

fn timeline_dedup_scope(timeline: Timeline<'_>) -> String {
    match timeline {
        Timeline::Foreground => "fg".to_owned(),
        Timeline::Bot(id) => format!("bot:{id}"),
        Timeline::Channel(id) => format!("ch:{id}"),
    }
}

fn stream_dedup_scope(stream: &EventStream) -> String {
    let timeline = match stream {
        EventStream::Foreground => Timeline::Foreground,
        EventStream::Bot(id) => Timeline::Bot(id.as_str()),
        EventStream::Channel(id) => Timeline::Channel(id.as_str()),
    };
    timeline_dedup_scope(timeline)
}

#[derive(Default)]
struct EventTapeState {
    events: Vec<Event>,
    foreground_commits: Vec<kernel::store::ForegroundCommit>,
    idempotency: HashMap<(String, String), Event>,
}

pub(crate) struct TestEventStore {
    blobs: Arc<TestBlobStore>,
    clock: Arc<dyn Clock>,
    state: Mutex<EventTapeState>,
    next_id: AtomicU64,
}

impl TestEventStore {
    pub(crate) fn new(blobs: Arc<TestBlobStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            blobs,
            clock,
            state: Mutex::new(EventTapeState::default()),
            next_id: AtomicU64::new(1),
        }
    }
}

#[async_trait]
impl EventStore for TestEventStore {
    async fn append(&self, draft: NewEvent) -> kernel::Result<AppendOutcome> {
        // Permanent Foreground and Channel streams enforce strict pin-before-append;
        // Bot streams keep blobs ephemeral so TTL sweep + fallback can be exercised.
        if matches!(
            draft.stream,
            EventStream::Foreground | EventStream::Channel(_)
        ) {
            for blob_id in referenced_blob_ids(&draft.kind) {
                if !self.blobs.is_pinned(&blob_id) {
                    return Err(KernelError::store(
                        StoreErrorKind::Internal,
                        format!("pin-before-append violated for '{blob_id}'"),
                    ));
                }
            }
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(idem_key) = &draft.idempotency_key {
            let dedup_key = (stream_dedup_scope(&draft.stream), idem_key.clone());
            if let Some(existing) = state.idempotency.get(&dedup_key) {
                return Ok(AppendOutcome::Duplicate(existing.clone()));
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let idempotency_key = proto::event::expose_event_idempotency_key(
                &draft.stream,
                draft.source.as_ref(),
                Some(idem_key.as_str()),
            );
            let created = Event {
                id,
                stream: draft.stream,
                source: draft.source,
                kind: draft.kind,
                interrupted: draft.interrupted,
                idempotency_key,
                reply_to: draft.reply_to,
                created_at: self.clock.now_ms(),
            };
            state.idempotency.insert(dedup_key, created.clone());
            if matches!(created.stream, EventStream::Foreground) {
                let next_ver = state.foreground_commits.last().map_or(0, |c| c.version) + 1;
                state
                    .foreground_commits
                    .push(kernel::store::ForegroundCommit {
                        version: next_ver,
                        turn_id: None,
                        first_event_id: created.id,
                        last_event_id: created.id,
                        footprint: kernel::store::summarize_passive_foreground_event(&created),
                        committed_at: created.created_at,
                    });
            }
            state.events.push(created.clone());
            return Ok(AppendOutcome::Created(created));
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let created = Event {
            id,
            stream: draft.stream,
            source: draft.source,
            kind: draft.kind,
            interrupted: draft.interrupted,
            idempotency_key: None,
            reply_to: draft.reply_to,
            created_at: self.clock.now_ms(),
        };
        if matches!(created.stream, EventStream::Foreground) {
            let next_ver = state.foreground_commits.last().map_or(0, |c| c.version) + 1;
            state
                .foreground_commits
                .push(kernel::store::ForegroundCommit {
                    version: next_ver,
                    turn_id: None,
                    first_event_id: created.id,
                    last_event_id: created.id,
                    footprint: kernel::store::summarize_passive_foreground_event(&created),
                    committed_at: created.created_at,
                });
        }
        state.events.push(created.clone());
        Ok(AppendOutcome::Created(created))
    }

    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> kernel::Result<bool> {
        let scope = timeline_dedup_scope(timeline);
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(state
            .idempotency
            .contains_key(&(scope, idempotency_key.to_owned())))
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(state
            .events
            .iter()
            .filter(|ev| ev.id > since_id && timeline.matches(&ev.stream))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn list_before(
        &self,
        timeline: Timeline<'_>,
        before_id: Option<u64>,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        if limit == 0 || before_id == Some(0) {
            return Ok(Vec::new());
        }
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matched: Vec<Event> = state
            .events
            .iter()
            .filter(|ev| {
                timeline.matches(&ev.stream) && before_id.is_none_or(|bound| ev.id < bound)
            })
            .cloned()
            .collect();
        let start = matched.len().saturating_sub(limit);
        Ok(matched[start..].to_vec())
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(state
            .events
            .iter()
            .filter(|ev| ev.id >= start_id && ev.id <= end_id && timeline.matches(&ev.stream))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn search(
        &self,
        timeline: Timeline<'_>,
        filter: &EventSearchFilter,
    ) -> kernel::Result<Vec<Event>> {
        if filter.limit == 0 || filter.before_id == Some(0) {
            return Ok(Vec::new());
        }
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut matched: Vec<Event> = state
            .events
            .iter()
            .rev()
            .filter(|ev| timeline.matches(&ev.stream) && matches_event_search_filter(ev, filter))
            .take(filter.limit)
            .cloned()
            .collect();
        matched.reverse();
        Ok(matched)
    }

    async fn list_channels(&self, limit: usize) -> kernel::Result<Vec<PersistedChannelSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut by_channel: BTreeMap<SourceId, PersistedChannelSummary> = BTreeMap::new();
        for ev in &state.events {
            if let EventStream::Channel(ref sid) = ev.stream {
                by_channel
                    .entry(sid.clone())
                    .and_modify(|row| {
                        row.event_count = row.event_count.saturating_add(1);
                        if ev.id >= row.last_event_id {
                            row.last_event_id = ev.id;
                            row.last_event_at_ms = ev.created_at;
                        }
                    })
                    .or_insert_with(|| PersistedChannelSummary {
                        source_id: sid.clone(),
                        last_event_id: ev.id,
                        last_event_at_ms: ev.created_at,
                        event_count: 1,
                    });
            }
        }
        let mut rows: Vec<PersistedChannelSummary> = by_channel.into_values().collect();
        rows.sort_by(|a, b| {
            b.last_event_id
                .cmp(&a.last_event_id)
                .then_with(|| a.source_id.cmp(&b.source_id))
        });
        rows.truncate(limit);
        Ok(rows)
    }

    async fn foreground_head(&self) -> kernel::Result<kernel::store::ForegroundHead> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(state
            .foreground_commits
            .last()
            .map_or(kernel::store::ForegroundHead::default(), |c| {
                kernel::store::ForegroundHead {
                    version: c.version,
                    last_event_id: c.last_event_id,
                }
            }))
    }

    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> kernel::Result<Vec<kernel::store::ForegroundCommit>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let start = state
            .foreground_commits
            .partition_point(|c| c.version <= since_version);
        Ok(state.foreground_commits[start..].to_vec())
    }

    async fn commit_foreground(
        &self,
        expected_version: u64,
        turn_id: Option<u64>,
        events: Vec<NewEvent>,
        footprint: kernel::store::ForegroundCommitFootprint,
    ) -> kernel::Result<kernel::store::ForegroundCommitOutcome> {
        if events.is_empty() {
            return Err(KernelError::InvalidArgument(
                "commit_foreground requires at least one Foreground event".to_owned(),
            ));
        }
        for ev in &events {
            if !matches!(ev.stream, EventStream::Foreground) {
                return Err(KernelError::InvalidArgument(
                    "commit_foreground only accepts EventStream::Foreground events".to_owned(),
                ));
            }
            for blob_id in referenced_blob_ids(&ev.kind) {
                if !self.blobs.is_pinned(&blob_id) {
                    return Err(KernelError::store(
                        StoreErrorKind::Internal,
                        format!("pin-before-append violated for '{blob_id}'"),
                    ));
                }
            }
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_version = state.foreground_commits.last().map_or(0, |c| c.version);
        if current_version != expected_version {
            return Ok(kernel::store::ForegroundCommitOutcome::VersionConflict { current_version });
        }
        let fg_scope = stream_dedup_scope(&EventStream::Foreground);
        let mut batch_keys = std::collections::HashSet::new();
        for ev in &events {
            if let Some(idem) = &ev.idempotency_key
                && (!batch_keys.insert(idem.as_str())
                    || state
                        .idempotency
                        .contains_key(&(fg_scope.clone(), idem.clone())))
            {
                return Err(KernelError::store(
                    StoreErrorKind::Conflict,
                    format!("duplicate foreground idempotency key '{idem}'"),
                ));
            }
        }

        let committed_at = self.clock.now_ms();
        let mut persisted = Vec::with_capacity(events.len());
        for ev in events {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let exposed = proto::event::expose_event_idempotency_key(
                &ev.stream,
                ev.source.as_ref(),
                ev.idempotency_key.as_deref(),
            );
            let raw_key = ev.idempotency_key;
            let created = Event {
                id,
                stream: ev.stream,
                source: ev.source,
                kind: ev.kind,
                interrupted: ev.interrupted,
                idempotency_key: exposed,
                reply_to: ev.reply_to,
                created_at: committed_at,
            };
            if let Some(key) = raw_key {
                state
                    .idempotency
                    .insert((fg_scope.clone(), key), created.clone());
            }
            state.events.push(created.clone());
            persisted.push(created);
        }
        let commit = kernel::store::ForegroundCommit {
            version: expected_version + 1,
            turn_id,
            first_event_id: persisted.first().map_or(0, |e| e.id),
            last_event_id: persisted.last().map_or(0, |e| e.id),
            footprint,
            committed_at,
        };
        state.foreground_commits.push(commit.clone());
        Ok(kernel::store::ForegroundCommitOutcome::Committed {
            commit,
            events: persisted,
        })
    }
}

#[derive(Default)]
pub(crate) struct TestBotStore {
    records: Mutex<HashMap<BotId, BotRecord>>,
}

impl TestBotStore {
    fn matches_keyword(rec: &BotRecord, needle_lower: &str) -> bool {
        rec.name.to_ascii_lowercase().contains(needle_lower)
            || rec.role.to_ascii_lowercase().contains(needle_lower)
            || rec
                .status_note
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(needle_lower))
    }
}

#[async_trait]
impl BotStore for TestBotStore {
    async fn get(&self, id: &BotId) -> kernel::Result<Option<BotRecord>> {
        Ok(self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned())
    }

    async fn create(&self, record: &BotRecord) -> kernel::Result<()> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.contains_key(&record.id) {
            return Err(KernelError::store(
                StoreErrorKind::Conflict,
                format!("bot '{}' already exists", record.id),
            ));
        }
        map.insert(record.id.clone(), record.clone());
        Ok(())
    }

    async fn update_status(
        &self,
        id: &BotId,
        status: BotStatus,
        status_note: Option<&str>,
        updated_at: i64,
    ) -> kernel::Result<()> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec.status.is_closed() {
            if status.is_closed() {
                rec.updated_at = rec.updated_at.max(updated_at);
                return Ok(());
            }
            return Err(KernelError::BotClosed(id.clone()));
        }
        rec.status = status;
        if let Some(note) = status_note {
            rec.status_note = Some(note.to_owned());
        }
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(())
    }

    async fn update_status_note(
        &self,
        id: &BotId,
        expected_status: BotStatus,
        expected_note: &str,
        new_note: &str,
    ) -> kernel::Result<bool> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = map.get_mut(id) else {
            return Ok(false);
        };
        if rec.status != expected_status || rec.status_note.as_deref() != Some(expected_note) {
            return Ok(false);
        }
        rec.status_note = Some(new_note.to_owned());
        Ok(true)
    }

    async fn patch(
        &self,
        id: &BotId,
        patch: &kernel::store::BotPatch,
        updated_at: i64,
    ) -> kernel::Result<BotRecord> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec.status.is_closed() {
            return Err(KernelError::BotClosed(id.clone()));
        }
        rec.apply_patch(patch, updated_at)
            .map_err(KernelError::InvalidArgument)?;
        Ok(rec.clone())
    }

    async fn update_anchor(
        &self,
        id: &BotId,
        anchor: &BotAnchor,
        updated_at: i64,
    ) -> kernel::Result<()> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec
            .anchor
            .as_ref()
            .is_none_or(|cur| anchor.event_id >= cur.event_id)
        {
            rec.anchor = Some(anchor.clone());
        }
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(())
    }

    async fn update_compaction(
        &self,
        id: &BotId,
        compacted_through_id: u64,
        compacted_summary: &str,
        updated_at: i64,
    ) -> kernel::Result<bool> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec.status.is_closed() {
            return Err(KernelError::BotClosed(id.clone()));
        }
        if compacted_through_id <= rec.compacted_through_id {
            return Ok(false);
        }
        rec.compacted_through_id = compacted_through_id;
        rec.compacted_summary = Some(compacted_summary.to_owned());
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(true)
    }

    async fn record_usage(&self, id: &BotId, usage: &Usage, updated_at: i64) -> kernel::Result<()> {
        let mut map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        rec.total_usage.accumulate(usage);
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(())
    }

    async fn list_roster(&self, limit: usize) -> kernel::Result<Vec<BotSummary>> {
        let map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut items: Vec<BotSummary> = map
            .values()
            .filter(|r| !r.status.is_closed() && r.policy.in_roster)
            .map(BotSummary::from)
            .collect();
        items.sort_by_key(|s| {
            (
                !s.status.is_running(),
                Reverse(s.updated_at),
                Reverse(s.id.clone()),
            )
        });
        items.truncate(limit);
        Ok(items)
    }

    async fn query(&self, query: &BotQuery) -> kernel::Result<BotPage> {
        let map = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let needle = query.keyword.as_deref().map(str::to_ascii_lowercase);
        let mut matched: Vec<BotSummary> = map
            .values()
            .filter(|r| query.status.is_none_or(|st| r.status == st))
            .filter(|r| {
                query
                    .owner
                    .as_ref()
                    .is_none_or(|want| r.owner.as_ref() == Some(want))
            })
            .filter(|r| {
                query
                    .in_roster
                    .is_none_or(|want| r.policy.in_roster == want)
            })
            .filter(|r| {
                needle
                    .as_deref()
                    .is_none_or(|kw| Self::matches_keyword(r, kw))
            })
            .filter(|r| {
                query.cursor.as_ref().is_none_or(|cur| {
                    (r.updated_at, r.id.as_str()) < (cur.updated_at, cur.id.as_str())
                })
            })
            .map(BotSummary::from)
            .collect();

        matched.sort_by_key(|s| (Reverse(s.updated_at), Reverse(s.id.clone())));
        let page_limit = query.limit.max(1);
        let has_more = matched.len() > page_limit;
        if has_more {
            matched.truncate(page_limit);
        }
        let next_cursor = if has_more {
            matched.last().map(|last| BotCursor {
                updated_at: last.updated_at,
                id: last.id.clone(),
            })
        } else {
            None
        };
        Ok(BotPage {
            items: matched,
            next_cursor,
        })
    }
}

#[derive(Default)]
pub(crate) struct TestStateStore {
    kv: Mutex<BTreeMap<String, Value>>,
}

#[async_trait]
impl StateStore for TestStateStore {
    async fn get(&self, key: &str) -> kernel::Result<Option<Value>> {
        Ok(self
            .kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    async fn set(&self, key: &str, value: Value) -> kernel::Result<()> {
        self.kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), value);
        Ok(())
    }

    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> kernel::Result<bool> {
        let mut map = self
            .kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.get(key) != expected {
            return Ok(false);
        }
        map.insert(key.to_owned(), next);
        Ok(true)
    }

    async fn delete(&self, key: &str) -> kernel::Result<()> {
        self.kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        Ok(())
    }

    async fn scan_after(
        &self,
        prefix: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<(String, Value)>> {
        let map = self
            .kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(map
            .iter()
            .filter(|(k, _)| {
                k.starts_with(prefix) && after_key.is_none_or(|cursor| k.as_str() > cursor)
            })
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }
}

#[derive(Default)]
pub(crate) struct TestTelemetry {
    entries: Mutex<Vec<TelemetryEntry>>,
    flushes: AtomicU64,
}

impl TestTelemetry {
    pub(crate) fn flush_count(&self) -> u64 {
        self.flushes.load(Ordering::Acquire)
    }
}

#[async_trait]
impl Telemetry for TestTelemetry {
    fn record(&self, entry: TelemetryEntry) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(entry);
    }

    async fn query_metrics(
        &self,
        start_ms: i64,
        end_ms: i64,
        limit: usize,
    ) -> kernel::Result<Vec<MetricsPoint>> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(entries
            .iter()
            .filter_map(|e| match e {
                TelemetryEntry::Metrics {
                    snapshot,
                    created_at,
                } if *created_at >= start_ms && *created_at <= end_ms => Some(MetricsPoint {
                    created_at: *created_at,
                    snapshot: snapshot.clone(),
                }),
                _ => None,
            })
            .take(limit)
            .collect())
    }

    async fn query_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<UsageRecord>> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(entries
            .iter()
            .filter_map(|e| match e {
                TelemetryEntry::Usage {
                    caller,
                    usage,
                    created_at,
                } if *created_at >= start_ms
                    && *created_at <= end_ms
                    && caller_prefix.is_none_or(|pfx| caller.starts_with(pfx)) =>
                {
                    Some(UsageRecord {
                        created_at: *created_at,
                        caller: caller.clone(),
                        usage: usage.clone(),
                    })
                }
                _ => None,
            })
            .take(limit)
            .collect())
    }

    async fn summarize_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
    ) -> kernel::Result<UsageSummary> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut summary = UsageSummary::default();
        for entry in entries.iter() {
            if let TelemetryEntry::Usage {
                caller,
                usage,
                created_at,
            } = entry
                && *created_at >= start_ms
                && *created_at <= end_ms
                && caller_prefix.is_none_or(|pfx| caller.starts_with(pfx))
            {
                summary.accumulate(usage);
            }
        }
        Ok(summary)
    }

    async fn query_traces(
        &self,
        start_ms: i64,
        end_ms: i64,
        kind_prefix: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<TraceRecord>> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(entries
            .iter()
            .filter_map(|e| match e {
                TelemetryEntry::Trace {
                    kind,
                    payload,
                    created_at,
                } if *created_at >= start_ms
                    && *created_at <= end_ms
                    && kind_prefix.is_none_or(|pfx| kind.starts_with(pfx)) =>
                {
                    Some(TraceRecord {
                        created_at: *created_at,
                        kind: kind.clone(),
                        payload: payload.clone(),
                    })
                }
                _ => None,
            })
            .take(limit)
            .collect())
    }

    async fn prune_before(&self, cutoff_ms: i64) -> kernel::Result<TelemetryPruneReport> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut report = TelemetryPruneReport::default();
        entries.retain(|entry| {
            let (ts, counter) = match entry {
                TelemetryEntry::Metrics { created_at, .. } => {
                    (*created_at, &mut report.metrics_removed)
                }
                TelemetryEntry::Usage { created_at, .. } => {
                    (*created_at, &mut report.usage_removed)
                }
                TelemetryEntry::Trace { created_at, .. } => {
                    (*created_at, &mut report.traces_removed)
                }
            };
            if ts < cutoff_ms {
                *counter = counter.saturating_add(1);
                false
            } else {
                true
            }
        });
        Ok(report)
    }

    async fn flush(&self) -> kernel::Result<()> {
        self.flushes.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct TestSecretStore {
    namespaces: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
}

#[async_trait]
impl kernel::store::SecretStore for TestSecretStore {
    async fn get(&self, namespace: &str, key: &str) -> kernel::Result<Option<String>> {
        let map = self
            .namespaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(map.get(namespace).and_then(|ns| ns.get(key)).cloned())
    }

    async fn set(&self, namespace: &str, key: &str, value: String) -> kernel::Result<()> {
        let mut map = self
            .namespaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(namespace.to_owned())
            .or_default()
            .insert(key.to_owned(), value);
        Ok(())
    }

    async fn compare_and_set(
        &self,
        namespace: &str,
        key: &str,
        expected: Option<&str>,
        next: Option<String>,
    ) -> kernel::Result<bool> {
        let mut map = self
            .namespaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = map
            .get(namespace)
            .and_then(|ns| ns.get(key))
            .map(String::as_str);
        if current != expected {
            return Ok(false);
        }
        match next {
            Some(val) => {
                map.entry(namespace.to_owned())
                    .or_default()
                    .insert(key.to_owned(), val);
            }
            None => {
                if let Some(ns) = map.get_mut(namespace) {
                    ns.remove(key);
                    if ns.is_empty() {
                        map.remove(namespace);
                    }
                }
            }
        }
        Ok(true)
    }

    async fn delete(&self, namespace: &str, key: &str) -> kernel::Result<bool> {
        let mut map = self
            .namespaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = map
            .get_mut(namespace)
            .is_some_and(|ns| ns.remove(key).is_some());
        if map.get(namespace).is_some_and(BTreeMap::is_empty) {
            map.remove(namespace);
        }
        Ok(removed)
    }

    async fn list_keys(&self, namespace: &str) -> kernel::Result<Vec<String>> {
        let map = self
            .namespaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(map
            .get(namespace)
            .map_or_default(|ns| ns.keys().cloned().collect()))
    }

    async fn clear_namespace(&self, namespace: &str) -> kernel::Result<usize> {
        let mut map = self
            .namespaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(map.remove(namespace).map_or(0, |ns| ns.len()))
    }
}
