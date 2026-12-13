// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM [`EventStore`] partitioning events into three disjoint timelines with `O(log N)`
//! binary-searched range reads and atomic `(stream, idempotency_key)` deduplication.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use kernel::store::{
    AppendOutcome, EventSearchFilter, EventStore, ForegroundCommit, ForegroundCommitFootprint,
    ForegroundCommitOutcome, ForegroundHead, NewEvent, PersistedChannelSummary, Timeline,
    matches_event_search_filter, summarize_passive_foreground_event,
};
use kernel::{Clock, KernelError, StoreErrorKind, SystemClock};
use proto::SourceId;
use proto::event::{Event, EventStream, expose_event_idempotency_key};

use super::{read_lock, write_lock};

struct EventTapeState {
    next_id: u64,
    foreground: Vec<Event>,
    foreground_commits: Vec<ForegroundCommit>,
    bots: HashMap<String, Vec<Event>>,
    channels: HashMap<String, Vec<Event>>,
    idempotency: HashMap<(EventStream, String), Event>,
}

impl Default for EventTapeState {
    fn default() -> Self {
        Self {
            next_id: 1,
            foreground: Vec::new(),
            foreground_commits: Vec::new(),
            bots: HashMap::new(),
            channels: HashMap::new(),
            idempotency: HashMap::new(),
        }
    }
}

impl EventTapeState {
    fn timeline_slice(&self, timeline: Timeline<'_>) -> &[Event] {
        match timeline {
            Timeline::Foreground => self.foreground.as_slice(),
            Timeline::Bot(id) => self.bots.get(id).map_or(&[], Vec::as_slice),
            Timeline::Channel(id) => self.channels.get(id).map_or(&[], Vec::as_slice),
        }
    }

    fn push_event(&mut self, event: Event) {
        match &event.stream {
            EventStream::Foreground => self.foreground.push(event),
            EventStream::Bot(id) => self
                .bots
                .entry(id.as_str().to_owned())
                .or_default()
                .push(event),
            EventStream::Channel(id) => self
                .channels
                .entry(id.as_str().to_owned())
                .or_default()
                .push(event),
        }
    }
}

/// Pure-RAM, concurrency-safe implementation of [`EventStore`].
pub struct InMemoryEventStore {
    clock: Arc<dyn Clock>,
    state: RwLock<EventTapeState>,
}

impl InMemoryEventStore {
    /// Creates an empty [`InMemoryEventStore`] stamped by [`SystemClock`].
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock::new()))
    }

    /// Creates an empty [`InMemoryEventStore`] stamped by `clock`.
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            state: RwLock::new(EventTapeState::default()),
        }
    }
}

impl Default for InMemoryEventStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for InMemoryEventStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = read_lock(&self.state);
        f.debug_struct("InMemoryEventStore")
            .field("next_id", &state.next_id)
            .field("foreground_events", &state.foreground.len())
            .field("bot_timelines", &state.bots.len())
            .field("channel_timelines", &state.channels.len())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl EventStore for InMemoryEventStore {
    async fn append(&self, draft: NewEvent) -> kernel::Result<AppendOutcome> {
        let mut state = write_lock(&self.state);
        let exposed_key = expose_event_idempotency_key(
            &draft.stream,
            draft.source.as_ref(),
            draft.idempotency_key.as_deref(),
        );
        let dedup_key = draft.idempotency_key.map(|key| (draft.stream.clone(), key));

        if let Some(ref key) = dedup_key
            && let Some(existing) = state.idempotency.get(key)
        {
            return Ok(AppendOutcome::Duplicate(existing.clone()));
        }

        let id = state.next_id;
        let next = id.checked_add(1).ok_or_else(|| {
            KernelError::store(StoreErrorKind::Internal, "event id sequence overflowed u64")
        })?;
        state.next_id = next;

        let created = Event {
            id,
            stream: draft.stream,
            source: draft.source,
            kind: draft.kind,
            interrupted: draft.interrupted,
            idempotency_key: exposed_key,
            reply_to: draft.reply_to,
            created_at: self.clock.now_ms(),
        };
        if let Some(key) = dedup_key {
            state.idempotency.insert(key, created.clone());
        }
        if matches!(created.stream, EventStream::Foreground) {
            let next_version = state
                .foreground_commits
                .last()
                .map_or(0, |c| c.version)
                .checked_add(1)
                .ok_or_else(|| {
                    KernelError::store(
                        StoreErrorKind::Internal,
                        "foreground commit version overflowed u64",
                    )
                })?;
            let footprint = summarize_passive_foreground_event(&created);
            state.foreground_commits.push(ForegroundCommit {
                version: next_version,
                turn_id: None,
                first_event_id: created.id,
                last_event_id: created.id,
                footprint,
                committed_at: created.created_at,
            });
        }
        state.push_event(created.clone());
        Ok(AppendOutcome::Created(created))
    }

    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> kernel::Result<bool> {
        let stream = match timeline {
            Timeline::Foreground => EventStream::Foreground,
            Timeline::Bot(id) => EventStream::Bot(proto::BotId::new(id)?),
            Timeline::Channel(id) => EventStream::Channel(proto::SourceId::new(id)?),
        };
        let state = read_lock(&self.state);
        Ok(state
            .idempotency
            .contains_key(&(stream, idempotency_key.to_owned())))
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let state = read_lock(&self.state);
        let slice = state.timeline_slice(timeline);
        let start = slice.partition_point(|ev| ev.id <= since_id);
        Ok(slice[start..].iter().take(limit).cloned().collect())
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
        let state = read_lock(&self.state);
        let slice = state.timeline_slice(timeline);
        let end = match before_id {
            Some(bound) => slice.partition_point(|ev| ev.id < bound),
            None => slice.len(),
        };
        let start = end.saturating_sub(limit);
        Ok(slice[start..end].to_vec())
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        if limit == 0 || start_id > end_id {
            return Ok(Vec::new());
        }
        let state = read_lock(&self.state);
        let slice = state.timeline_slice(timeline);
        let start = slice.partition_point(|ev| ev.id < start_id);
        Ok(slice[start..]
            .iter()
            .take_while(|ev| ev.id <= end_id)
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
        let state = read_lock(&self.state);
        let slice = state.timeline_slice(timeline);
        let end = match filter.before_id {
            Some(bound) => slice.partition_point(|ev| ev.id < bound),
            None => slice.len(),
        };
        let mut matched: Vec<Event> = slice[..end]
            .iter()
            .rev()
            .filter(|ev| matches_event_search_filter(ev, filter))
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
        let state = read_lock(&self.state);
        let mut rows = Vec::with_capacity(state.channels.len());
        for (raw_key, events) in &state.channels {
            let Some(last) = events.last() else {
                continue;
            };
            let source_id = SourceId::new(raw_key.as_str()).map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Serialization,
                    format!("corrupt channel stream_key '{raw_key}': {err}"),
                )
            })?;
            rows.push(PersistedChannelSummary {
                source_id,
                last_event_id: last.id,
                last_event_at_ms: last.created_at,
                event_count: u64::try_from(events.len()).unwrap_or(u64::MAX),
            });
        }
        rows.sort_by(|a, b| {
            b.last_event_id
                .cmp(&a.last_event_id)
                .then_with(|| a.source_id.cmp(&b.source_id))
        });
        rows.truncate(limit);
        Ok(rows)
    }

    async fn foreground_head(&self) -> kernel::Result<ForegroundHead> {
        let state = read_lock(&self.state);
        Ok(state
            .foreground_commits
            .last()
            .map_or(ForegroundHead::default(), |c| ForegroundHead {
                version: c.version,
                last_event_id: c.last_event_id,
            }))
    }

    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> kernel::Result<Vec<ForegroundCommit>> {
        let state = read_lock(&self.state);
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
        footprint: ForegroundCommitFootprint,
    ) -> kernel::Result<ForegroundCommitOutcome> {
        if events.is_empty() {
            return Err(KernelError::InvalidArgument(
                "commit_foreground requires at least one Foreground event".to_owned(),
            ));
        }
        if events
            .iter()
            .any(|ev| !matches!(ev.stream, EventStream::Foreground))
        {
            return Err(KernelError::InvalidArgument(
                "commit_foreground only accepts EventStream::Foreground events".to_owned(),
            ));
        }

        let mut state = write_lock(&self.state);
        let current_version = state.foreground_commits.last().map_or(0, |c| c.version);
        if current_version != expected_version {
            return Ok(ForegroundCommitOutcome::VersionConflict { current_version });
        }
        let next_version = expected_version.checked_add(1).ok_or_else(|| {
            KernelError::store(
                StoreErrorKind::Internal,
                "foreground commit version overflowed u64",
            )
        })?;

        // Check idempotency conflicts across the whole batch before mutating state.
        let mut batch_keys = std::collections::HashSet::new();
        for ev in &events {
            if let Some(idem) = &ev.idempotency_key
                && (!batch_keys.insert(idem.as_str())
                    || state
                        .idempotency
                        .contains_key(&(EventStream::Foreground, idem.clone())))
            {
                return Err(KernelError::store(
                    StoreErrorKind::Conflict,
                    format!("duplicate foreground idempotency key '{idem}'"),
                ));
            }
        }

        let committed_at = self.clock.now_ms();
        let count = u64::try_from(events.len()).map_err(|_| {
            KernelError::store(
                StoreErrorKind::Internal,
                "event batch length overflowed u64",
            )
        })?;
        let next_after = state.next_id.checked_add(count).ok_or_else(|| {
            KernelError::store(StoreErrorKind::Internal, "event id sequence overflowed u64")
        })?;

        let mut persisted = Vec::with_capacity(events.len());
        for (id, ev) in (state.next_id..).zip(events) {
            let exposed_key = expose_event_idempotency_key(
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
                idempotency_key: exposed_key,
                reply_to: ev.reply_to,
                created_at: committed_at,
            };
            if let Some(key) = raw_key {
                state
                    .idempotency
                    .insert((EventStream::Foreground, key), created.clone());
            }
            state.push_event(created.clone());
            persisted.push(created);
        }
        state.next_id = next_after;

        let first_event_id = persisted.first().map_or(0, |e| e.id);
        let last_event_id = persisted.last().map_or(0, |e| e.id);
        let commit = ForegroundCommit {
            version: next_version,
            turn_id,
            first_event_id,
            last_event_id,
            footprint,
            committed_at,
        };
        state.foreground_commits.push(commit.clone());
        Ok(ForegroundCommitOutcome::Committed {
            commit,
            events: persisted,
        })
    }
}
