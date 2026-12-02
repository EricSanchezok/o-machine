// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic in-memory reference stores with strict pin-before-append, CAS, and TTL GC auditing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::store::{
    AppendOutcome, BlobMeta, BlobStore, EventStore, NewEvent, StateStore, Timeline,
};
use kernel::telemetry::{MetricsPoint, Telemetry, TelemetryEntry, TraceRecord, UsageSummary};
use kernel::{Clock, KernelError, StoreErrorKind};
use proto::event::{BlobData, Event, EventKind, Part};
use proto::{BlobId, JobId, Value};

struct StoredBlob {
    data: BlobData,
    last_touched_at: i64,
}

#[derive(Default)]
struct BlobState {
    blobs: HashMap<BlobId, StoredBlob>,
    pinned: HashSet<BlobId>,
    pin_calls: Vec<Vec<BlobId>>,
}

pub(crate) struct TestBlobStore {
    clock: Arc<dyn Clock>,
    state: Mutex<BlobState>,
}

impl TestBlobStore {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            state: Mutex::new(BlobState::default()),
        }
    }

    pub(crate) fn is_pinned(&self, id: &BlobId) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pinned
            .contains(id)
    }

    pub(crate) fn pin_calls(&self) -> Vec<Vec<BlobId>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pin_calls
            .clone()
    }

    pub(crate) fn all_ids(&self) -> Vec<BlobId> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ids: Vec<BlobId> = state.blobs.keys().cloned().collect();
        ids.sort();
        ids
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
        // Refresh `last_touched_at` even on deduplication hit to prevent put-vs-sweep TOCTOU race.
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
            pinned: state.pinned.contains(id),
        })
    }

    async fn pin(&self, ids: &[BlobId]) -> kernel::Result<()> {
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
            state.pinned.insert(id.clone());
        }
        state.pin_calls.push(ids.to_vec());
        Ok(())
    }

    async fn sweep_expired(&self, cutoff_ms: i64) -> kernel::Result<u64> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pinned = state.pinned.clone();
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
            _ => None,
        })
        .collect()
}

#[derive(Default)]
struct EventTapeState {
    events: Vec<Event>,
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

    fn matches_timeline(ev: &Event, timeline: Timeline<'_>) -> bool {
        match timeline {
            Timeline::Main { source_id: None } => ev.job_id.is_none(),
            Timeline::Main {
                source_id: Some(sid),
            } => ev.job_id.is_none() && ev.source.as_ref().map(|s| s.id.as_str()) == Some(sid),
            Timeline::Job(jid) => ev.job_id.as_ref().map(JobId::as_str) == Some(jid),
        }
    }
}

#[async_trait]
impl EventStore for TestEventStore {
    async fn append(&self, draft: NewEvent) -> kernel::Result<AppendOutcome> {
        if draft.job_id.is_none() {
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

        if let (Some(src), Some(idem_key)) = (&draft.source, &draft.idempotency_key) {
            let dedup_key = (src.id.as_str().to_owned(), idem_key.clone());
            if let Some(existing) = state.idempotency.get(&dedup_key) {
                return Ok(AppendOutcome::Duplicate(existing.clone()));
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let created = Event {
                id,
                job_id: draft.job_id,
                source: draft.source,
                kind: draft.kind,
                interrupted: draft.interrupted,
                created_at: self.clock.now_ms(),
            };
            state.idempotency.insert(dedup_key, created.clone());
            state.events.push(created.clone());
            return Ok(AppendOutcome::Created(created));
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let created = Event {
            id,
            job_id: draft.job_id,
            source: draft.source,
            kind: draft.kind,
            interrupted: draft.interrupted,
            created_at: self.clock.now_ms(),
        };
        state.events.push(created.clone());
        Ok(AppendOutcome::Created(created))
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
            .filter(|ev| ev.id > since_id && Self::matches_timeline(ev, timeline))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn tail(&self, timeline: Timeline<'_>, limit: usize) -> kernel::Result<Vec<Event>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matched: Vec<Event> = state
            .events
            .iter()
            .filter(|ev| Self::matches_timeline(ev, timeline))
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
            .filter(|ev| {
                ev.id >= start_id && ev.id <= end_id && Self::matches_timeline(ev, timeline)
            })
            .take(limit)
            .cloned()
            .collect())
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

    async fn scan(&self, prefix: &str, limit: usize) -> kernel::Result<Vec<(String, Value)>> {
        let map = self
            .kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(map
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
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
    pub(crate) fn snapshot(&self) -> Vec<TelemetryEntry> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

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

    async fn flush(&self) -> kernel::Result<()> {
        self.flushes.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}
