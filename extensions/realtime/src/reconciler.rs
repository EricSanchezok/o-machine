// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Startup & periodic `ListRooms` reconciliation loop (`machine_id`-scoped zombie reaping,
//! hard `max_duration_secs` enforcement, `close_when_owner_leaves` tracking, expired Floor
//! Control lease reaping, and prior-cluster draining after `ConfigChanged`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use sdk::CancelToken;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::contract::{
    ROOM_NAME_PREFIX, RealtimeCloseReason, RealtimeFloorChangedSignal,
    RealtimeRoomMetadataEnvelope, RealtimeSessionClosedSignal, RealtimeSessionRecord,
    RealtimeSessionStatus, Result, SIGNAL_FLOOR_CHANGED, SIGNAL_SESSION_CLOSED,
};
use crate::floor::FloorController;
use crate::provider::{ProviderRoomInfo, RealtimeProvider};
use crate::state::{MAX_CLOSED_SESSION_HISTORY, RealtimeClock, RealtimeSignalSink, SessionStore};

/// Shared runtime registry holding the active SFU provider, retained draining providers from prior
/// `ConfigChanged` clusters, owning `machine_id`, and latest reconciliation health metrics.
pub(crate) struct ClusterRegistry {
    inner: RwLock<ClusterRegistryInner>,
}

struct ClusterRegistryInner {
    active_provider: Option<Arc<dyn RealtimeProvider>>,
    draining_providers: HashMap<String, Arc<dyn RealtimeProvider>>,
    machine_id: Option<String>,
    reconcile_interval_secs: u64,
    last_reconcile_at_ms: Option<i64>,
    last_reconcile_error: Option<String>,
}

impl ClusterRegistry {
    #[must_use]
    pub(crate) fn new(
        initial_provider: Option<Arc<dyn RealtimeProvider>>,
        machine_id: Option<String>,
        reconcile_interval_secs: u64,
    ) -> Self {
        Self {
            inner: RwLock::new(ClusterRegistryInner {
                active_provider: initial_provider,
                draining_providers: HashMap::new(),
                machine_id,
                reconcile_interval_secs,
                last_reconcile_at_ms: None,
                last_reconcile_error: None,
            }),
        }
    }

    #[must_use]
    pub(crate) fn active_provider(&self) -> Option<Arc<dyn RealtimeProvider>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_provider
            .clone()
    }

    #[must_use]
    pub(crate) fn provider_for_cluster(
        &self,
        fingerprint: &str,
    ) -> Option<Arc<dyn RealtimeProvider>> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref active) = guard.active_provider
            && active.cluster_fingerprint() == fingerprint
        {
            return Some(Arc::clone(active));
        }
        guard.draining_providers.get(fingerprint).cloned()
    }

    /// Replaces the active provider. When the previous provider targeted a different cluster
    /// fingerprint, it is retained in `draining_providers` and its fingerprint is returned so
    /// active sessions on the old cluster can transition to `Draining`.
    pub(crate) fn swap_active_provider(
        &self,
        next: Option<Arc<dyn RealtimeProvider>>,
        reconcile_interval_secs: u64,
    ) -> Option<String> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.reconcile_interval_secs = reconcile_interval_secs;

        let next_fp = next.as_ref().map(|p| p.cluster_fingerprint().to_owned());
        if let Some(ref fp) = next_fp {
            guard.draining_providers.remove(fp);
        }

        let prev = std::mem::replace(&mut guard.active_provider, next);
        if let Some(old) = prev {
            let old_fp = old.cluster_fingerprint().to_owned();
            if next_fp.as_deref() != Some(old_fp.as_str()) {
                guard.draining_providers.insert(old_fp.clone(), old);
                return Some(old_fp);
            }
        }
        None
    }

    #[must_use]
    pub(crate) fn draining_providers(&self) -> Vec<(String, Arc<dyn RealtimeProvider>)> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .draining_providers
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect()
    }

    pub(crate) fn remove_draining_provider(&self, fingerprint: &str) {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .draining_providers
            .remove(fingerprint);
    }

    #[must_use]
    pub(crate) fn machine_id(&self) -> Option<String> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .machine_id
            .clone()
    }

    pub(crate) fn set_machine_id(&self, machine_id: String) {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .machine_id = Some(machine_id);
    }

    #[must_use]
    pub(crate) fn reconcile_interval(&self) -> Duration {
        let secs = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reconcile_interval_secs
            .max(1);
        Duration::from_secs(secs)
    }

    #[must_use]
    pub(crate) fn reconcile_health(&self) -> (Option<i64>, Option<String>) {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.last_reconcile_at_ms,
            guard.last_reconcile_error.clone(),
        )
    }

    pub(crate) fn record_reconcile_outcome(&self, at_ms: i64, error: Option<String>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_reconcile_at_ms = Some(at_ms);
        guard.last_reconcile_error = error;
    }
}

/// Summary metrics produced by one reconciliation sweep (useful for diagnostics & unit tests).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Expired Floor Control leases reaped back to default owner.
    pub expired_floors_reaped: usize,
    /// Tracked sessions closed because they exceeded `max_duration_secs`.
    pub expired_sessions_closed: usize,
    /// Tracked sessions closed because their SFU room vanished (`SfuGone`).
    pub sfu_gone_sessions_closed: usize,
    /// Tracked sessions closed because their owning producer left (`close_when_owner_leaves`).
    pub owner_left_sessions_closed: usize,
    /// Draining prior-cluster sessions finalized as `Closed`.
    pub draining_sessions_closed: usize,
    /// Untracked zombie SFU rooms belonging to this `machine_id` deleted.
    pub zombie_rooms_reaped: usize,
    /// Previously evicted identities caught reconnecting on OSS SFU and re-evicted.
    pub revoked_reconnects_re_evicted: usize,
}

/// Startup & periodic `ListRooms` reconciler.
pub(crate) struct SessionReconciler {
    store: Arc<SessionStore>,
    floor: Arc<FloorController>,
    registry: Arc<ClusterRegistry>,
    clock: Arc<dyn RealtimeClock>,
    signals: Arc<dyn RealtimeSignalSink>,
    wake: Arc<Notify>,
    fast_guard_active: AtomicBool,
    /// Earliest known active Floor Control lease expiration (`0` = none scheduled).
    next_floor_expiry_ms: AtomicI64,
    shutdown: CancelToken,
    worker: Mutex<Option<JoinHandle<()>>>,
}

const REVOCATION_FAST_GUARD_INTERVAL: Duration = Duration::from_secs(2);
const MIN_FLOOR_EXPIRY_WAKE_DELAY: Duration = Duration::from_millis(50);

impl SessionReconciler {
    #[must_use]
    pub(crate) fn new(
        store: Arc<SessionStore>,
        floor: Arc<FloorController>,
        registry: Arc<ClusterRegistry>,
        clock: Arc<dyn RealtimeClock>,
        signals: Arc<dyn RealtimeSignalSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            floor,
            registry,
            clock,
            signals,
            wake: Arc::new(Notify::new()),
            fast_guard_active: AtomicBool::new(false),
            next_floor_expiry_ms: AtomicI64::new(0),
            shutdown: CancelToken::new(),
            worker: Mutex::new(None),
        })
    }

    /// Starts the periodic reconciliation loop (idempotent if already spawned).
    pub(crate) async fn start(self: &Arc<Self>) {
        let mut slot = self.worker.lock().await;
        if slot.is_some() {
            return;
        }
        let this = Arc::clone(self);
        let handle = tokio::spawn(async move {
            this.run_loop().await;
        });
        *slot = Some(handle);
    }

    /// Wakes the background loop to execute an immediate reconciliation pass.
    pub(crate) fn trigger_now(&self) {
        self.wake.notify_one();
    }

    /// Activates the short (`2s`) post-eviction guard cadence to re-evict cached-JWT reconnects
    /// on self-hosted OSS `livekit-server` deployments until revoked join windows expire.
    pub(crate) fn activate_revocation_guard(&self) {
        self.fast_guard_active.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    /// Registers an upcoming Floor Control lease expiration so the background reconciler wakes
    /// promptly when the lease expires even when `reconcile_interval_secs` is large.
    pub(crate) fn schedule_floor_expiry(&self, expires_at_ms: i64) {
        if expires_at_ms <= 0 {
            return;
        }
        let mut current = self.next_floor_expiry_ms.load(Ordering::Acquire);
        loop {
            if current > 0 && current <= expires_at_ms {
                return;
            }
            match self.next_floor_expiry_ms.compare_exchange_weak(
                current,
                expires_at_ms,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.wake.notify_one();
                    return;
                }
                Err(observed) => current = observed,
            }
        }
    }

    /// Cancels and awaits the background reconciliation loop.
    pub(crate) async fn shutdown(&self) {
        self.shutdown.cancel();
        self.wake.notify_waiters();
        let handle = self.worker.lock().await.take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }

    async fn run_loop(&self) {
        loop {
            let base = self.registry.reconcile_interval();
            let mut interval = if self.fast_guard_active.load(Ordering::Acquire) {
                base.min(REVOCATION_FAST_GUARD_INTERVAL)
            } else {
                base
            };
            let next_floor = self.next_floor_expiry_ms.load(Ordering::Acquire);
            if next_floor > 0 {
                let remaining_ms = next_floor.saturating_sub(self.clock.now_ms());
                let floor_wait = u64::try_from(remaining_ms.max(0))
                    .map_or(Duration::ZERO, Duration::from_millis)
                    .max(MIN_FLOOR_EXPIRY_WAKE_DELAY);
                interval = interval.min(floor_wait);
            }
            let slept = self
                .shutdown
                .run_until_cancelled(async {
                    tokio::select! {
                        () = tokio::time::sleep(interval) => {}
                        () = self.wake.notified() => {}
                    }
                })
                .await;
            if slept.is_none() || self.shutdown.is_cancelled() {
                break;
            }
            if let Err(err) = self.reconcile_once(&self.shutdown).await {
                if self.shutdown.is_cancelled() {
                    break;
                }
                warn!(error = %err, "realtime session reconciliation sweep failed");
            }
        }
    }

    /// Executes a single reconciliation sweep across the active cluster and any draining clusters.
    pub(crate) async fn reconcile_once(&self, cancel: &CancelToken) -> Result<ReconcileReport> {
        let now_ms = self.clock.now_ms();
        let mut report = ReconcileReport::default();

        let (mut active_by_cluster, has_active_revocation_guards, earliest_floor_expiry) = self
            .reap_expired_floors_and_group(now_ms, cancel, &mut report)
            .await?;

        let mut last_error: Option<String> = None;

        // 2. Reconcile active provider (including machine_id-scoped zombie reaping).
        if let Some(active_provider) = self.registry.active_provider() {
            let active_fp = active_provider.cluster_fingerprint().to_owned();
            let tracked = active_by_cluster.remove(&active_fp).unwrap_or_default();
            if let Err(err) = self
                .reconcile_active_cluster(
                    active_provider.as_ref(),
                    tracked,
                    now_ms,
                    cancel,
                    &mut report,
                )
                .await
            {
                last_error = Some(err.to_string());
                warn!(error = %err, "active cluster reconciliation failed");
            }
        }

        // 3. Reconcile any draining providers retained across ConfigChanged cluster swaps.
        for (draining_fp, draining_provider) in self.registry.draining_providers() {
            let tracked = active_by_cluster.remove(&draining_fp).unwrap_or_default();
            if tracked.is_empty() {
                self.registry.remove_draining_provider(&draining_fp);
                continue;
            }
            match self
                .reconcile_draining_cluster(
                    draining_provider.as_ref(),
                    tracked,
                    now_ms,
                    cancel,
                    &mut report,
                )
                .await
            {
                Ok(remaining) => {
                    if remaining == 0 {
                        self.registry.remove_draining_provider(&draining_fp);
                        info!(
                            cluster = %draining_fp,
                            "drained all sessions from prior SFU cluster; released provider handle"
                        );
                    }
                }
                Err(err) => {
                    last_error = Some(err.to_string());
                    warn!(
                        cluster = %draining_fp,
                        error = %err,
                        "draining cluster reconciliation failed"
                    );
                }
            }
        }

        if let Err(err) = self
            .store
            .prune_closed_history_if_dirty(MAX_CLOSED_SESSION_HISTORY)
            .await
        {
            warn!(error = %err, "failed to prune closed realtime session history");
        }

        self.fast_guard_active
            .store(has_active_revocation_guards, Ordering::Release);
        self.next_floor_expiry_ms
            .store(earliest_floor_expiry.unwrap_or(0), Ordering::Release);
        self.registry
            .record_reconcile_outcome(now_ms, last_error.clone());
        Ok(report)
    }

    async fn reap_expired_floors_and_group(
        &self,
        now_ms: i64,
        cancel: &CancelToken,
        report: &mut ReconcileReport,
    ) -> Result<(
        BTreeMap<String, Vec<RealtimeSessionRecord>>,
        bool,
        Option<i64>,
    )> {
        let sessions = self.store.list_active_sessions().await?;
        let mut active_by_cluster: BTreeMap<String, Vec<RealtimeSessionRecord>> = BTreeMap::new();
        let mut has_active_revocation_guards = false;
        let mut earliest_floor_expiry: Option<i64> = None;

        for session in sessions {
            if session.status == RealtimeSessionStatus::Closed {
                continue;
            }
            if session.revoked_joins.values().any(|exp| *exp > now_ms) {
                has_active_revocation_guards = true;
            }
            let mut reaped_floor = false;
            if let Some(provider) = self
                .registry
                .provider_for_cluster(&session.cluster_fingerprint)
                && let Ok(Some(transition)) = self
                    .floor
                    .reap_expired_lease(provider.as_ref(), &session.session_id, cancel)
                    .await
            {
                reaped_floor = true;
                report.expired_floors_reaped += 1;
                self.emit_floor_changed(
                    &transition.session_id,
                    &transition.room,
                    &transition.floor,
                )
                .await;
            }
            if !reaped_floor
                && session.floor.holder_participant_identity.is_some()
                && let Some(exp) = session.floor.expires_at_ms
                && exp > now_ms
            {
                earliest_floor_expiry = Some(earliest_floor_expiry.map_or(exp, |cur| cur.min(exp)));
            }
            active_by_cluster
                .entry(session.cluster_fingerprint.clone())
                .or_default()
                .push(session);
        }

        Ok((
            active_by_cluster,
            has_active_revocation_guards,
            earliest_floor_expiry,
        ))
    }

    async fn reconcile_active_cluster(
        &self,
        provider: &dyn RealtimeProvider,
        tracked: Vec<RealtimeSessionRecord>,
        now_ms: i64,
        cancel: &CancelToken,
        report: &mut ReconcileReport,
    ) -> Result<()> {
        let live_rooms = provider.list_rooms(Vec::new(), cancel).await?;
        let live_by_name: HashMap<String, ProviderRoomInfo> = live_rooms
            .into_iter()
            .map(|r| (r.name.clone(), r))
            .collect();

        let mut tracked_room_names: HashSet<String> = HashSet::with_capacity(tracked.len());

        for session in tracked {
            tracked_room_names.insert(session.room.clone());

            let max_dur_ms =
                i64::try_from(session.max_duration_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
            if now_ms.saturating_sub(session.created_at_ms) >= max_dur_ms {
                let _ = provider.delete_room(&session.room, cancel).await;
                if self
                    .finalize_closed(&session.session_id, RealtimeCloseReason::Expired, now_ms)
                    .await?
                {
                    report.expired_sessions_closed += 1;
                }
                continue;
            }

            if !live_by_name.contains_key(&session.room) {
                if self
                    .finalize_closed(&session.session_id, RealtimeCloseReason::SfuGone, now_ms)
                    .await?
                {
                    report.sfu_gone_sessions_closed += 1;
                }
                continue;
            }

            if !session.revoked_joins.is_empty() {
                let re_evicted = self
                    .enforce_revoked_joins(provider, &session, now_ms, cancel)
                    .await?;
                report.revoked_reconnects_re_evicted += re_evicted;
            }

            if session.close_when_owner_leaves {
                let owner_left = self
                    .check_owner_presence(provider, &session, cancel)
                    .await?;
                if owner_left {
                    let _ = provider.delete_room(&session.room, cancel).await;
                    if self
                        .finalize_closed(
                            &session.session_id,
                            RealtimeCloseReason::OwnerLeft,
                            now_ms,
                        )
                        .await?
                    {
                        report.owner_left_sessions_closed += 1;
                    }
                }
            }
        }

        // Zombie reaping strictly scoped to rooms carrying THIS O-Machine's `om.machine_id`.
        if let Some(local_machine_id) = self.registry.machine_id() {
            for (room_name, room_info) in &live_by_name {
                if tracked_room_names.contains(room_name) {
                    continue;
                }
                if !room_name.starts_with(ROOM_NAME_PREFIX) {
                    continue;
                }
                let Ok(meta) =
                    serde_json::from_str::<RealtimeRoomMetadataEnvelope>(&room_info.metadata)
                else {
                    debug!(
                        room = %room_name,
                        "ignoring non-O-Machine or unparseable room metadata during reconciliation"
                    );
                    continue;
                };
                if meta.om.machine_id != local_machine_id {
                    debug!(
                        room = %room_name,
                        remote_machine = %meta.om.machine_id,
                        local_machine = %local_machine_id,
                        "preserving foreign O-Machine room on shared SFU cluster"
                    );
                    continue;
                }
                // Confirmed zombie belonging to this machine_id with no active/draining record.
                info!(
                    room = %room_name,
                    session_id = %meta.om.session_id,
                    "reaping zombie SFU room owned by local machine_id"
                );
                if let Err(err) = provider.delete_room(room_name, cancel).await {
                    warn!(room = %room_name, error = %err, "failed to delete zombie SFU room");
                } else {
                    report.zombie_rooms_reaped += 1;
                }
            }
        }

        Ok(())
    }

    async fn reconcile_draining_cluster(
        &self,
        provider: &dyn RealtimeProvider,
        tracked: Vec<RealtimeSessionRecord>,
        now_ms: i64,
        cancel: &CancelToken,
        report: &mut ReconcileReport,
    ) -> Result<usize> {
        let names: Vec<String> = tracked.iter().map(|s| s.room.clone()).collect();
        let live_rooms = provider.list_rooms(names, cancel).await?;
        let live_names: HashSet<String> = live_rooms.into_iter().map(|r| r.name).collect();

        let mut remaining = 0usize;
        for session in tracked {
            let max_dur_ms =
                i64::try_from(session.max_duration_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
            let expired = now_ms.saturating_sub(session.created_at_ms) >= max_dur_ms;
            let gone = !live_names.contains(&session.room);

            if expired {
                let _ = provider.delete_room(&session.room, cancel).await;
                if self
                    .finalize_closed(&session.session_id, RealtimeCloseReason::Expired, now_ms)
                    .await?
                {
                    report.draining_sessions_closed += 1;
                }
            } else if gone {
                if self
                    .finalize_closed(
                        &session.session_id,
                        RealtimeCloseReason::ConfigDrain,
                        now_ms,
                    )
                    .await?
                {
                    report.draining_sessions_closed += 1;
                }
            } else {
                if !session.revoked_joins.is_empty() {
                    let re_evicted = self
                        .enforce_revoked_joins(provider, &session, now_ms, cancel)
                        .await?;
                    report.revoked_reconnects_re_evicted += re_evicted;
                }
                remaining += 1;
            }
        }
        Ok(remaining)
    }

    async fn enforce_revoked_joins(
        &self,
        provider: &dyn RealtimeProvider,
        session: &RealtimeSessionRecord,
        now_ms: i64,
        cancel: &CancelToken,
    ) -> Result<usize> {
        let active_revoked: HashSet<&str> = session
            .revoked_joins
            .iter()
            .filter(|(_, exp)| **exp > now_ms)
            .map(|(id, _)| id.as_str())
            .collect();
        let has_expired_entries = session.revoked_joins.values().any(|exp| *exp <= now_ms);

        let mut re_evicted = 0usize;
        if !active_revoked.is_empty() {
            let live_participants = provider.list_participants(&session.room, cancel).await?;
            for participant in live_participants {
                if active_revoked.contains(participant.identity.as_str()) {
                    warn!(
                        session_id = %session.session_id,
                        room = %session.room,
                        participant = %participant.identity,
                        "re-evicting previously revoked participant that reconnected with cached JWT"
                    );
                    if let Err(err) = provider
                        .remove_participant(&session.room, &participant.identity, now_ms, cancel)
                        .await
                    {
                        warn!(
                            session_id = %session.session_id,
                            participant = %participant.identity,
                            error = %err,
                            "failed to re-evict revoked participant"
                        );
                    } else {
                        re_evicted += 1;
                    }
                }
            }
        }

        if has_expired_entries {
            let _ = self
                .store
                .update_session_cas(&session.session_id, |rec| {
                    rec.revoked_joins.retain(|_, exp| *exp > now_ms);
                    Ok(())
                })
                .await;
        }
        Ok(re_evicted)
    }

    async fn check_owner_presence(
        &self,
        provider: &dyn RealtimeProvider,
        session: &RealtimeSessionRecord,
        cancel: &CancelToken,
    ) -> Result<bool> {
        let owner_joins: Vec<(&String, bool)> = session
            .joins
            .iter()
            .filter(|(_, j)| j.is_owner_producer)
            .map(|(id, j)| (id, j.owner_observed_online))
            .collect();
        if owner_joins.is_empty() {
            return Ok(false);
        }

        let live_participants = provider.list_participants(&session.room, cancel).await?;
        let live_ids: HashSet<&str> = live_participants
            .iter()
            .map(|p| p.identity.as_str())
            .collect();

        let any_online_now = owner_joins
            .iter()
            .any(|(id, _)| live_ids.contains(id.as_str()));
        let any_previously_online = owner_joins.iter().any(|(_, observed)| *observed);

        if any_online_now {
            let needs_mark = owner_joins
                .iter()
                .any(|(id, observed)| !observed && live_ids.contains(id.as_str()));
            if needs_mark {
                let online_owned: HashSet<String> =
                    live_ids.iter().map(|s| (*s).to_owned()).collect();
                let _ = self
                    .store
                    .update_session_cas(&session.session_id, |rec| {
                        for join in rec.joins.values_mut() {
                            if join.is_owner_producer
                                && online_owned.contains(&join.participant_identity)
                            {
                                join.owner_observed_online = true;
                            }
                        }
                        Ok(())
                    })
                    .await;
            }
            return Ok(false);
        }

        Ok(any_previously_online)
    }

    async fn finalize_closed(
        &self,
        session_id: &str,
        reason: RealtimeCloseReason,
        now_ms: i64,
    ) -> Result<bool> {
        let (closed_session, transitioned) = self
            .store
            .update_session_cas(session_id, |rec| {
                if rec.status == RealtimeSessionStatus::Closed {
                    return Ok(false);
                }
                rec.status = RealtimeSessionStatus::Closed;
                rec.closed_at_ms = Some(now_ms);
                rec.close_reason = Some(reason);
                rec.updated_at_ms = now_ms;
                Ok(true)
            })
            .await?;

        if !transitioned {
            return Ok(false);
        }

        if let Some(ref res_key) = closed_session.resource_key
            && let Err(err) = self
                .store
                .release_resource_key(&closed_session.owner_source_id, res_key, session_id)
                .await
        {
            warn!(
                session_id = %session_id,
                resource_key = %res_key,
                error = %err,
                "failed to release resource_key while closing session"
            );
        }
        let _ = self.store.index_remove_session(&closed_session).await;

        let payload = serde_json::to_value(&RealtimeSessionClosedSignal {
            session_id: closed_session.session_id.clone(),
            room: closed_session.room.clone(),
            kind: closed_session.kind,
            owner_source_id: closed_session.owner_source_id.clone(),
            reason,
        })
        .unwrap_or_default();
        if let Err(err) = self.signals.emit(SIGNAL_SESSION_CLOSED, payload).await {
            warn!(
                session_id = %session_id,
                error = %err,
                "failed to emit realtime.session.closed signal"
            );
        }
        Ok(true)
    }

    async fn emit_floor_changed(
        &self,
        session_id: &str,
        room: &str,
        floor: &crate::contract::RealtimeFloorLease,
    ) {
        let payload = serde_json::to_value(&RealtimeFloorChangedSignal {
            session_id: session_id.to_owned(),
            room: room.to_owned(),
            floor: floor.clone(),
        })
        .unwrap_or_default();
        if let Err(err) = self.signals.emit(SIGNAL_FLOOR_CHANGED, payload).await {
            warn!(
                session_id = %session_id,
                error = %err,
                "failed to emit realtime.floor.changed signal after lease expiry"
            );
        }
    }
}
