// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durable `StateStore` abstraction ([`RealtimeStateBackend`]), monotonic clock seam
//! ([`RealtimeClock`]), custom signal sink ([`RealtimeSignalSink`]), and atomic CAS
//! [`SessionStore`] managing session records, `resource_key` bindings, and `SourceId` join indexes.
//!
//! Server-side namespace isolation: `oms` transparently scopes every extension `state.*` call to
//! `ext:<extension_id>:` and strips that prefix on `state.scan`, so logical keys here are stored
//! unprefixed (`session:<id>` for hot active/draining sessions, `history:<id>` for bounded closed
//! session history, `resource:<owner_encoded>:<key>`, and `source:<source_id>`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use proto::control::StateEntry;
use proto::{SourceId, Value};
use sdk::{OMachineClient, SignalEmitRequest};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::warn;

use crate::contract::{
    ROOM_METADATA_SCHEMA_VERSION, RealtimeError, RealtimeRoomMetadata,
    RealtimeRoomMetadataEnvelope, RealtimeSessionRecord, RealtimeSessionStatus, Result,
};

const SESSION_KEY_PREFIX: &str = "session:";
const HISTORY_KEY_PREFIX: &str = "history:";
const RESOURCE_KEY_PREFIX: &str = "resource:";
const SOURCE_INDEX_PREFIX: &str = "source:";
const MAX_CAS_RETRIES: usize = 32;
/// Fixed-size striped in-process mutex array serializing concurrent intra-process CAS mutations
/// per logical storage key (zero unbounded map growth, eliminates hot-room CAS thundering herds
/// while preserving durable `StateStore` CAS semantics).
const LOCK_STRIPES: usize = 64;
/// Maximum closed session records retained under `history:` before oldest entries are pruned.
pub(crate) const MAX_CLOSED_SESSION_HISTORY: usize = 200;
/// Grace window during which a freshly claimed `resource_key` whose `session:<id>` record has not
/// yet been written (while `CreateRoom` is in flight over the network) cannot be reclaimed by a
/// concurrent `session.open` caller.
const IN_FLIGHT_RESOURCE_CLAIM_TTL_MS: i64 = 15_000;

/// Monotonic/wall-clock timestamp provider (injectable in tests for deterministic TTL & expiry).
pub trait RealtimeClock: Send + Sync {
    /// Returns current Unix epoch milliseconds.
    fn now_ms(&self) -> i64;
}

/// Default production wall-clock backed by [`SystemTime::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRealtimeClock;

impl RealtimeClock for SystemRealtimeClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
    }
}

/// Pluggable emitter for `realtime.*` `SignalBus` custom events (backed by `OMachineClient` in
/// production and deterministic recorders in unit tests).
#[async_trait]
pub trait RealtimeSignalSink: Send + Sync {
    /// Emits a `Signal::Custom` event on `SignalBus` (best-effort; callers log on error).
    async fn emit(&self, name: &str, payload: Value) -> Result<()>;
}

/// Production [`RealtimeSignalSink`] backed by [`OMachineClient::signals`].
#[derive(Clone)]
pub struct GatewaySignalSink {
    omachine: OMachineClient,
}

impl GatewaySignalSink {
    /// Wraps an authenticated [`OMachineClient`] for root custom signal emission.
    #[must_use]
    pub const fn new(omachine: OMachineClient) -> Self {
        Self { omachine }
    }
}

#[async_trait]
impl RealtimeSignalSink for GatewaySignalSink {
    async fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.omachine
            .signals()
            .emit(&SignalEmitRequest::new(name, payload))
            .await
            .map(|_| ())
            .map_err(|err| RealtimeError::Transport(format!("signal.emit '{name}' failed: {err}")))
    }
}

/// Durable KV + CAS storage seam backed by `oms` `StateStore` (`state.*` Syscalls).
#[async_trait]
pub trait RealtimeStateBackend: Send + Sync {
    /// Reads a JSON value by logical key.
    async fn get(&self, key: &str) -> Result<Option<Value>>;

    /// Unconditionally writes or replaces a JSON value at `key`.
    async fn set(&self, key: &str, value: Value) -> Result<()>;

    /// Atomically compares `key` against `expected` (`None` = must not exist) and swaps to `next`.
    async fn cas(&self, key: &str, expected: Option<Value>, next: Value) -> Result<bool>;

    /// Deletes `key` (idempotent when absent).
    async fn delete(&self, key: &str) -> Result<()>;

    /// Scans all entries matching `prefix` across arbitrary pages.
    async fn scan_all(&self, prefix: &str) -> Result<Vec<StateEntry>>;
}

/// Production [`RealtimeStateBackend`] delegating to `OMachineClient::state()`.
#[derive(Clone)]
pub struct GatewayStateBackend {
    omachine: OMachineClient,
}

impl GatewayStateBackend {
    /// Constructs a `StateStore` adapter around an authenticated [`OMachineClient`].
    #[must_use]
    pub const fn new(omachine: OMachineClient) -> Self {
        Self { omachine }
    }
}

#[async_trait]
impl RealtimeStateBackend for GatewayStateBackend {
    async fn get(&self, key: &str) -> Result<Option<Value>> {
        self.omachine
            .state()
            .get(key)
            .await
            .map_err(|err| RealtimeError::Transport(format!("state.get '{key}' failed: {err}")))
    }

    async fn set(&self, key: &str, value: Value) -> Result<()> {
        self.omachine
            .state()
            .set(key, value)
            .await
            .map_err(|err| RealtimeError::Transport(format!("state.set '{key}' failed: {err}")))
    }

    async fn cas(&self, key: &str, expected: Option<Value>, next: Value) -> Result<bool> {
        self.omachine
            .state()
            .cas(key, expected, next)
            .await
            .map_err(|err| RealtimeError::Transport(format!("state.cas '{key}' failed: {err}")))
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.omachine
            .state()
            .delete(key)
            .await
            .map_err(|err| RealtimeError::Transport(format!("state.delete '{key}' failed: {err}")))
    }

    async fn scan_all(&self, prefix: &str) -> Result<Vec<StateEntry>> {
        self.omachine
            .state()
            .scan_all(prefix)
            .await
            .map_err(|err| RealtimeError::Transport(format!("state.scan '{prefix}' failed: {err}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ResourceBinding {
    session_id: String,
    created_at_ms: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SourceJoinIndex {
    /// Maps `session_id -> sorted list of composite participant identities`.
    sessions: BTreeMap<String, Vec<String>>,
}

/// Outcome of atomically claiming `(owner_source_id, resource_key)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResourceClaim {
    /// Caller won the atomic CAS lock for `resource_key`.
    Claimed,
    /// Another active session already owns `resource_key`.
    ExistingActive(String),
    /// Another concurrent `session.open` recently claimed `resource_key` and is still creating
    /// its SFU room; caller should wait briefly and retry instead of creating a duplicate room.
    InFlight(String),
}

/// High-level CAS-backed session repository built atop [`RealtimeStateBackend`].
pub(crate) struct SessionStore {
    backend: Arc<dyn RealtimeStateBackend>,
    stripes: [Mutex<()>; LOCK_STRIPES],
    history_dirty: AtomicBool,
}

impl SessionStore {
    #[must_use]
    pub(crate) fn new(backend: Arc<dyn RealtimeStateBackend>) -> Self {
        Self {
            backend,
            stripes: std::array::from_fn(|_| Mutex::new(())),
            history_dirty: AtomicBool::new(false),
        }
    }

    fn stripe_for(&self, key: &str) -> &Mutex<()> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in key.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let idx = usize::try_from(hash % (LOCK_STRIPES as u64)).unwrap_or(0);
        &self.stripes[idx]
    }

    pub(crate) async fn get_session(
        &self,
        session_id: &str,
    ) -> Result<Option<RealtimeSessionRecord>> {
        let key = session_storage_key(session_id);
        let raw = if let Some(v) = self.backend.get(&key).await? {
            v
        } else {
            let hist_key = history_storage_key(session_id);
            let Some(v) = self.backend.get(&hist_key).await? else {
                return Ok(None);
            };
            v
        };
        let record = serde_json::from_value(raw).map_err(|err| {
            RealtimeError::Transport(format!("decode session record '{session_id}': {err}"))
        })?;
        Ok(Some(record))
    }

    /// Scans only hot active/draining sessions under `session:` (`O(N_active)`).
    pub(crate) async fn list_active_sessions(&self) -> Result<Vec<RealtimeSessionRecord>> {
        self.scan_sessions_with_prefix(SESSION_KEY_PREFIX).await
    }

    /// Scans only archived closed sessions under `history:`.
    pub(crate) async fn list_closed_sessions(&self) -> Result<Vec<RealtimeSessionRecord>> {
        self.scan_sessions_with_prefix(HISTORY_KEY_PREFIX).await
    }

    /// Lists active/draining sessions and, when `include_closed` is `true`, merges `history:`
    /// while deduplicating by `session_id` (preferring closed/newer copies if a session is
    /// archived concurrently mid-scan).
    pub(crate) async fn list_sessions(
        &self,
        include_closed: bool,
    ) -> Result<Vec<RealtimeSessionRecord>> {
        let active = self.list_active_sessions().await?;
        if !include_closed {
            return Ok(active);
        }
        let closed = self.list_closed_sessions().await?;
        let mut merged: BTreeMap<String, RealtimeSessionRecord> = BTreeMap::new();
        for rec in active {
            merged.insert(rec.session_id.clone(), rec);
        }
        for rec in closed {
            merged
                .entry(rec.session_id.clone())
                .and_modify(|existing| {
                    if rec.status == RealtimeSessionStatus::Closed
                        || rec.updated_at_ms >= existing.updated_at_ms
                    {
                        *existing = rec.clone();
                    }
                })
                .or_insert(rec);
        }
        let mut sessions: Vec<RealtimeSessionRecord> = merged.into_values().collect();
        sort_sessions_newest_first(&mut sessions);
        Ok(sessions)
    }

    async fn scan_sessions_with_prefix(&self, prefix: &str) -> Result<Vec<RealtimeSessionRecord>> {
        let entries = self.backend.scan_all(prefix).await?;
        let mut sessions = Vec::with_capacity(entries.len());
        for entry in entries {
            match serde_json::from_value::<RealtimeSessionRecord>(entry.value) {
                Ok(record) => sessions.push(record),
                Err(err) => {
                    warn!(key = %entry.key, error = %err, "skipping unreadable realtime session entry");
                }
            }
        }
        sort_sessions_newest_first(&mut sessions);
        Ok(sessions)
    }

    /// Prunes closed records under `history:` beyond `max_keep` newest entries whenever new closed
    /// records have been archived since the last prune sweep.
    pub(crate) async fn prune_closed_history_if_dirty(&self, max_keep: usize) -> Result<usize> {
        if !self.history_dirty.swap(false, Ordering::AcqRel) {
            return Ok(0);
        }
        let mut closed = self.list_closed_sessions().await?;
        if closed.len() <= max_keep {
            return Ok(0);
        }
        closed.sort_by(|a, b| {
            b.closed_at_ms
                .unwrap_or(b.updated_at_ms)
                .cmp(&a.closed_at_ms.unwrap_or(a.updated_at_ms))
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        let mut pruned = 0usize;
        for stale in closed.into_iter().skip(max_keep) {
            let key = history_storage_key(&stale.session_id);
            if let Err(err) = self.backend.delete(&key).await {
                warn!(
                    session_id = %stale.session_id,
                    error = %err,
                    "failed to prune stale closed realtime session history"
                );
                self.history_dirty.store(true, Ordering::Release);
            } else {
                pruned += 1;
            }
        }
        Ok(pruned)
    }

    pub(crate) async fn put_session_if_absent(
        &self,
        record: &RealtimeSessionRecord,
    ) -> Result<bool> {
        let key = session_storage_key(&record.session_id);
        let _guard = self.stripe_for(&key).lock().await;
        let value = serde_json::to_value(record)
            .map_err(|err| RealtimeError::Transport(format!("encode session record: {err}")))?;
        self.backend.cas(&key, None, value).await
    }

    /// Executes an atomic read-modify-CAS loop on `session:<session_id>`, serialized per key
    /// inside this process to eliminate CAS thundering herds under high concurrency.
    ///
    /// When `mutator` transitions an active/draining session to [`RealtimeSessionStatus::Closed`],
    /// the closed record is atomically archived under `history:<session_id>` and removed from
    /// `session:<session_id>` so hot scans stay `O(N_active)`.
    pub(crate) async fn update_session_cas<T, F>(
        &self,
        session_id: &str,
        mut mutator: F,
    ) -> Result<(RealtimeSessionRecord, T)>
    where
        F: FnMut(&mut RealtimeSessionRecord) -> Result<T>,
    {
        let key = session_storage_key(session_id);
        let _guard = self.stripe_for(&key).lock().await;
        for _ in 0..MAX_CAS_RETRIES {
            let (current_val, from_history) = if let Some(v) = self.backend.get(&key).await? {
                (v, false)
            } else {
                let hist_key = history_storage_key(session_id);
                let Some(v) = self.backend.get(&hist_key).await? else {
                    return Err(RealtimeError::NotFound(format!(
                        "realtime session '{session_id}' not found"
                    )));
                };
                (v, true)
            };
            let current: RealtimeSessionRecord = serde_json::from_value(current_val.clone())
                .map_err(|err| {
                    RealtimeError::Transport(format!("decode session record '{session_id}': {err}"))
                })?;
            let mut next = current.clone();
            let output = mutator(&mut next)?;
            if next == current {
                return Ok((next, output));
            }
            let next_val = serde_json::to_value(&next).map_err(|err| {
                RealtimeError::Transport(format!("encode session record '{session_id}': {err}"))
            })?;
            if from_history {
                let hist_key = history_storage_key(session_id);
                if self
                    .backend
                    .cas(&hist_key, Some(current_val), next_val)
                    .await?
                {
                    return Ok((next, output));
                }
            } else if self
                .backend
                .cas(&key, Some(current_val), next_val.clone())
                .await?
            {
                if next.status == RealtimeSessionStatus::Closed {
                    let hist_key = history_storage_key(session_id);
                    if let Err(err) = self.backend.set(&hist_key, next_val).await {
                        warn!(
                            session_id = %session_id,
                            error = %err,
                            "failed to write closed session archive; retaining hot record"
                        );
                    } else {
                        let _ = self.backend.delete(&key).await;
                        self.history_dirty.store(true, Ordering::Release);
                    }
                }
                return Ok((next, output));
            }
        }
        Err(RealtimeError::Conflict(format!(
            "concurrent modification limit exceeded updating session '{session_id}'"
        )))
    }

    /// Atomically claims `(owner_source_id, resource_key)` for `session_id`, reclaiming bindings
    /// whose referenced session is already `Closed`, `Draining`, or stale crash residue.
    pub(crate) async fn claim_resource_key(
        &self,
        owner: &SourceId,
        resource_key: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<ResourceClaim> {
        let key = resource_storage_key(owner, resource_key);
        let _guard = self.stripe_for(&key).lock().await;
        let desired = serde_json::to_value(&ResourceBinding {
            session_id: session_id.to_owned(),
            created_at_ms: now_ms,
        })
        .map_err(|err| RealtimeError::Transport(format!("encode resource binding: {err}")))?;

        for _ in 0..MAX_CAS_RETRIES {
            let current = self.backend.get(&key).await?;
            match current {
                None => {
                    if self.backend.cas(&key, None, desired.clone()).await? {
                        return Ok(ResourceClaim::Claimed);
                    }
                }
                Some(existing_val) => {
                    if let Ok(binding) =
                        serde_json::from_value::<ResourceBinding>(existing_val.clone())
                    {
                        match self.get_session(&binding.session_id).await? {
                            Some(existing_session)
                                if existing_session.status == RealtimeSessionStatus::Active =>
                            {
                                return Ok(ResourceClaim::ExistingActive(binding.session_id));
                            }
                            None if now_ms.saturating_sub(binding.created_at_ms)
                                < IN_FLIGHT_RESOURCE_CLAIM_TTL_MS =>
                            {
                                return Ok(ResourceClaim::InFlight(binding.session_id));
                            }
                            _ => {}
                        }
                    }
                    // Referenced session is closed, draining, or stale crash residue -> reclaim.
                    if self
                        .backend
                        .cas(&key, Some(existing_val), desired.clone())
                        .await?
                    {
                        return Ok(ResourceClaim::Claimed);
                    }
                }
            }
        }
        Err(RealtimeError::Conflict(format!(
            "concurrent contention claiming resource_key '{resource_key}'"
        )))
    }

    /// Releases `resource_key` only if it still points to `expected_session_id`.
    pub(crate) async fn release_resource_key(
        &self,
        owner: &SourceId,
        resource_key: &str,
        expected_session_id: &str,
    ) -> Result<()> {
        let key = resource_storage_key(owner, resource_key);
        let _guard = self.stripe_for(&key).lock().await;
        let Some(val) = self.backend.get(&key).await? else {
            return Ok(());
        };
        if let Ok(binding) = serde_json::from_value::<ResourceBinding>(val)
            && binding.session_id == expected_session_id
        {
            self.backend.delete(&key).await?;
        }
        Ok(())
    }

    /// Records `(session_id, participant_identity)` in `source:<source_id>` for O(1) revocation.
    pub(crate) async fn index_add_join(
        &self,
        source_id: &SourceId,
        session_id: &str,
        participant_identity: &str,
    ) -> Result<()> {
        let key = source_index_key(source_id);
        let _guard = self.stripe_for(&key).lock().await;
        for _ in 0..MAX_CAS_RETRIES {
            let current_val = self.backend.get(&key).await?;
            let mut index: SourceJoinIndex = match &current_val {
                Some(v) => serde_json::from_value(v.clone()).unwrap_or_default(),
                None => SourceJoinIndex::default(),
            };
            let entry = index.sessions.entry(session_id.to_owned()).or_default();
            if entry.iter().any(|id| id == participant_identity) {
                return Ok(());
            }
            entry.push(participant_identity.to_owned());
            entry.sort();
            let next_val = serde_json::to_value(&index).map_err(|err| {
                RealtimeError::Transport(format!("encode source join index: {err}"))
            })?;
            if self.backend.cas(&key, current_val, next_val).await? {
                return Ok(());
            }
        }
        Err(RealtimeError::Conflict(format!(
            "concurrent contention updating source index for '{source_id}'"
        )))
    }

    /// Removes one or more `participant_identity` entries from `source:<source_id>` for `session_id`.
    pub(crate) async fn index_remove_identities(
        &self,
        source_id: &SourceId,
        session_id: &str,
        identities: &[String],
    ) -> Result<()> {
        if identities.is_empty() {
            return Ok(());
        }
        let key = source_index_key(source_id);
        let _guard = self.stripe_for(&key).lock().await;
        for _ in 0..MAX_CAS_RETRIES {
            let Some(current_val) = self.backend.get(&key).await? else {
                return Ok(());
            };
            let mut index: SourceJoinIndex = match serde_json::from_value(current_val.clone()) {
                Ok(parsed) => parsed,
                Err(_) => return Ok(()),
            };
            let Some(list) = index.sessions.get_mut(session_id) else {
                return Ok(());
            };
            let before = list.len();
            list.retain(|id| !identities.iter().any(|rm| rm == id));
            if list.len() == before {
                return Ok(());
            }
            if list.is_empty() {
                index.sessions.remove(session_id);
            }
            if index.sessions.is_empty() {
                // Best-effort cleanup when empty.
                let empty_val = serde_json::to_value(&index).map_err(|err| {
                    RealtimeError::Transport(format!("encode source join index: {err}"))
                })?;
                if self.backend.cas(&key, Some(current_val), empty_val).await? {
                    let _ = self.backend.delete(&key).await;
                    return Ok(());
                }
            } else {
                let next_val = serde_json::to_value(&index).map_err(|err| {
                    RealtimeError::Transport(format!("encode source join index: {err}"))
                })?;
                if self.backend.cas(&key, Some(current_val), next_val).await? {
                    return Ok(());
                }
            }
        }
        Err(RealtimeError::Conflict(format!(
            "concurrent contention pruning source index for '{source_id}'"
        )))
    }

    /// Removes an entire closed session from all distinct participating `SourceId` indexes.
    pub(crate) async fn index_remove_session(&self, session: &RealtimeSessionRecord) -> Result<()> {
        let mut by_source: BTreeMap<SourceId, Vec<String>> = BTreeMap::new();
        for join in session.joins.values() {
            by_source
                .entry(join.owner_source_id.clone())
                .or_default()
                .push(join.participant_identity.clone());
        }
        for (source_id, ids) in by_source {
            if let Err(err) = self
                .index_remove_identities(&source_id, &session.session_id, &ids)
                .await
            {
                warn!(
                    source_id = %source_id,
                    session_id = %session.session_id,
                    error = %err,
                    "failed to prune closed session from source join index"
                );
            }
        }
        Ok(())
    }

    /// Reads all tracked `(session_id -> [participant_identity])` joins for `source_id`.
    pub(crate) async fn get_source_joins(
        &self,
        source_id: &SourceId,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        let key = source_index_key(source_id);
        let Some(val) = self.backend.get(&key).await? else {
            return Ok(BTreeMap::new());
        };
        let index: SourceJoinIndex = serde_json::from_value(val).unwrap_or_default();
        Ok(index.sessions)
    }
}

/// Serializes the canonical `{"om": ...}` Room Metadata JSON string for `session`.
pub(crate) fn build_room_metadata_json(session: &RealtimeSessionRecord) -> Result<String> {
    let envelope = RealtimeRoomMetadataEnvelope {
        om: RealtimeRoomMetadata {
            schema: ROOM_METADATA_SCHEMA_VERSION,
            machine_id: session.machine_id.clone(),
            session_id: session.session_id.clone(),
            kind: session.kind,
            resource_key: session.resource_key.clone(),
            floor: session.floor.clone(),
            app_meta: session.metadata.clone(),
        },
    };
    serde_json::to_string(&envelope)
        .map_err(|err| RealtimeError::Transport(format!("serialize room metadata failed: {err}")))
}

fn sort_sessions_newest_first(sessions: &mut [RealtimeSessionRecord]) {
    sessions.sort_by(|a, b| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
}

#[must_use]
pub(crate) fn session_storage_key(session_id: &str) -> String {
    format!("{SESSION_KEY_PREFIX}{session_id}")
}

#[must_use]
pub(crate) fn history_storage_key(session_id: &str) -> String {
    format!("{HISTORY_KEY_PREFIX}{session_id}")
}

#[must_use]
pub(crate) fn resource_storage_key(owner: &SourceId, resource_key: &str) -> String {
    // Percent-encode `:` and `%` inside `owner` so `ext:browser` + `tab:42` can never collide
    // with another `(owner, resource_key)` split.
    let encoded_owner = owner.as_str().replace('%', "%25").replace(':', "%3A");
    format!("{RESOURCE_KEY_PREFIX}{encoded_owner}:{resource_key}")
}

#[must_use]
pub(crate) fn source_index_key(source_id: &SourceId) -> String {
    format!("{SOURCE_INDEX_PREFIX}{source_id}")
}
