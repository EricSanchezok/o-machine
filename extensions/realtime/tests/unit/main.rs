// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular unit test harness for `om-ext-realtime` covering config/manifest parsing, CAS session
//! opening & `LiveKit` JWT grants, Floor Control mutual exclusion & TTL reaping, `TokenRevoked`
//! 4-reason matrix & transient retries, `machine_id`-scoped reconciliation, cluster draining, and
//! CLI presentation formatters.

#![allow(clippy::too_many_lines)]

pub(crate) type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[cfg(feature = "client")]
mod cli_ui;
mod config_and_manifest;
mod floor_control;
mod revocation_and_reconcile;
mod session_and_grants;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use om_ext_realtime::provider::{
    CreateRoomSpec, MintTokenSpec, MintedToken, ParticipantUpdateSpec, ProviderFactory,
    ProviderProbeResult, ProviderRoomInfo, RealtimeProvider,
};
use om_ext_realtime::{
    RealtimeClock, RealtimeDataDelivery, RealtimeDispatchSummary, RealtimeError,
    RealtimeLiveParticipant, RealtimeLiveTrack, RealtimeManager, RealtimeManagerInit,
    RealtimeProviderKind, RealtimeRuntimeConfig, RealtimeSignalSink, RealtimeStateBackend, Result,
    RevocationRetryPolicy,
};
use proto::Value;
use proto::control::StateEntry;
use sdk::CancelToken;
use tokio::sync::Notify;
use zeroize::Zeroizing;

/// Controllable deterministic clock for TTL and expiry unit tests.
pub(crate) struct MockClock {
    now_ms: AtomicI64,
}

impl MockClock {
    pub(crate) fn new(start_ms: i64) -> Self {
        Self {
            now_ms: AtomicI64::new(start_ms),
        }
    }

    pub(crate) fn advance_secs(&self, secs: i64) {
        self.now_ms
            .fetch_add(secs.saturating_mul(1_000), Ordering::SeqCst);
    }
}

impl RealtimeClock for MockClock {
    fn now_ms(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

/// Thread-safe in-memory KV + CAS `StateStore` test double.
#[derive(Default)]
pub(crate) struct MockStateBackend {
    data: Mutex<BTreeMap<String, Value>>,
    /// Fired whenever `get("session:...")` misses (indicating a concurrent `InFlight` check).
    pub(crate) in_flight_session_miss: Notify,
}

impl MockStateBackend {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl RealtimeStateBackend for MockStateBackend {
    async fn get(&self, key: &str) -> Result<Option<Value>> {
        let value = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned();
        if value.is_none() && key.starts_with("session:") {
            self.in_flight_session_miss.notify_one();
        }
        Ok(value)
    }

    async fn set(&self, key: &str, value: Value) -> Result<()> {
        let mut guard = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key.to_owned(), value);
        Ok(())
    }

    async fn cas(&self, key: &str, expected: Option<Value>, next: Value) -> Result<bool> {
        let mut guard = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = guard.get(key);
        let matches = match (current, expected.as_ref()) {
            (None, None) => true,
            (Some(c), Some(e)) => c == e,
            _ => false,
        };
        if !matches {
            return Ok(false);
        }
        guard.insert(key.to_owned(), next);
        Ok(true)
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let mut guard = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(key);
        Ok(())
    }

    async fn scan_all(&self, prefix: &str) -> Result<Vec<StateEntry>> {
        let guard = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| StateEntry {
                key: k.clone(),
                value: v.clone(),
            })
            .collect())
    }
}

/// Signal sink recording every emitted custom signal for assertions.
#[derive(Default)]
pub(crate) struct RecordingSignalSink {
    events: Mutex<Vec<(String, Value)>>,
}

impl RecordingSignalSink {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn snapshot(&self) -> Vec<(String, Value)> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

#[async_trait]
impl RealtimeSignalSink for RecordingSignalSink {
    async fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((name.to_owned(), payload));
        Ok(())
    }
}

/// Recorded `update_participant` invocation on [`MockRealtimeProvider`].
#[derive(Debug, Clone)]
pub(crate) struct RecordedParticipantUpdate {
    pub(crate) identity: String,
    pub(crate) spec: ParticipantUpdateSpec,
}

/// Recorded `remove_participant` invocation on [`MockRealtimeProvider`].
#[derive(Debug, Clone)]
pub(crate) struct RecordedRemoval {
    pub(crate) identity: String,
    pub(crate) revoke_token_ts_ms: Option<i64>,
}

/// Recorded `send_data` invocation on [`MockRealtimeProvider`].
#[derive(Debug, Clone)]
pub(crate) struct RecordedSendData {
    pub(crate) bytes: Vec<u8>,
    pub(crate) delivery: RealtimeDataDelivery,
    pub(crate) topic: Option<String>,
}

/// Deterministic in-memory SFU provider double capturing every SFU RPC.
pub(crate) struct MockRealtimeProvider {
    cluster_fp: String,
    server_url: String,
    api_url: String,
    rooms: RwLock<HashMap<String, ProviderRoomInfo>>,
    participants: RwLock<HashMap<String, Vec<RealtimeLiveParticipant>>>,
    dispatches: RwLock<HashMap<String, Vec<RealtimeDispatchSummary>>>,
    pub(crate) create_room_calls: AtomicUsize,
    pub(crate) delete_room_calls: Mutex<Vec<String>>,
    pub(crate) participant_updates: Mutex<Vec<RecordedParticipantUpdate>>,
    pub(crate) removals: Mutex<Vec<RecordedRemoval>>,
    pub(crate) sent_data: Mutex<Vec<RecordedSendData>>,
    pub(crate) minted_specs: Mutex<Vec<MintTokenSpec>>,
    pub(crate) clock_skew_ms: RwLock<Option<i64>>,
    pub(crate) fail_remove_attempts: AtomicUsize,
    pub(crate) removal_notify: Notify,
    pub(crate) create_room_gate: RwLock<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl MockRealtimeProvider {
    pub(crate) fn new(cfg: &RealtimeRuntimeConfig) -> Self {
        Self {
            cluster_fp: cfg.cluster_fingerprint(),
            server_url: cfg
                .server_url
                .clone()
                .unwrap_or_else(|| "wss://mock.livekit.local".to_owned()),
            api_url: cfg
                .effective_api_url()
                .unwrap_or_else(|| "https://mock.livekit.local".to_owned()),
            rooms: RwLock::new(HashMap::new()),
            participants: RwLock::new(HashMap::new()),
            dispatches: RwLock::new(HashMap::new()),
            create_room_calls: AtomicUsize::new(0),
            delete_room_calls: Mutex::new(Vec::new()),
            participant_updates: Mutex::new(Vec::new()),
            removals: Mutex::new(Vec::new()),
            sent_data: Mutex::new(Vec::new()),
            minted_specs: Mutex::new(Vec::new()),
            clock_skew_ms: RwLock::new(Some(12)),
            fail_remove_attempts: AtomicUsize::new(0),
            removal_notify: Notify::new(),
            create_room_gate: RwLock::new(None),
        }
    }

    pub(crate) fn insert_external_room(&self, room: ProviderRoomInfo) {
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(room.name.clone(), room);
    }

    pub(crate) fn drop_room_silently(&self, room_name: &str) {
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(room_name);
    }

    pub(crate) fn room_metadata(&self, room_name: &str) -> Option<String> {
        self.rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(room_name)
            .map(|r| r.metadata.clone())
    }

    pub(crate) fn room_exists(&self, room_name: &str) -> bool {
        self.rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(room_name)
    }

    pub(crate) fn set_live_participants(
        &self,
        room_name: &str,
        participants: Vec<RealtimeLiveParticipant>,
    ) {
        self.participants
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(room_name.to_owned(), participants);
    }
}

#[async_trait]
impl RealtimeProvider for MockRealtimeProvider {
    fn provider_kind(&self) -> RealtimeProviderKind {
        RealtimeProviderKind::Livekit
    }

    fn cluster_fingerprint(&self) -> &str {
        &self.cluster_fp
    }

    fn server_url(&self) -> &str {
        &self.server_url
    }

    fn api_url(&self) -> &str {
        &self.api_url
    }

    async fn probe(&self, _cancel: &CancelToken) -> Result<ProviderProbeResult> {
        let live_rooms = self
            .rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        let clock_skew_ms = *self
            .clock_skew_ms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(ProviderProbeResult {
            live_rooms,
            latency_ms: 4,
            clock_skew_ms,
        })
    }

    async fn create_room(
        &self,
        spec: &CreateRoomSpec,
        _cancel: &CancelToken,
    ) -> Result<ProviderRoomInfo> {
        self.create_room_calls.fetch_add(1, Ordering::SeqCst);
        let gate = self
            .create_room_gate
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        let info = ProviderRoomInfo {
            sid: format!("RM_{}", spec.name),
            name: spec.name.clone(),
            metadata: spec.metadata.clone(),
            num_participants: 0,
            creation_time: 1_760_000_000,
        };
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.name.clone(), info.clone());
        Ok(info)
    }

    async fn list_rooms(
        &self,
        names: Vec<String>,
        _cancel: &CancelToken,
    ) -> Result<Vec<ProviderRoomInfo>> {
        let guard = self
            .rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if names.is_empty() {
            return Ok(guard.values().cloned().collect());
        }
        Ok(names.iter().filter_map(|n| guard.get(n).cloned()).collect())
    }

    async fn delete_room(&self, room: &str, _cancel: &CancelToken) -> Result<()> {
        self.delete_room_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(room.to_owned());
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(room);
        Ok(())
    }

    async fn update_room_metadata(
        &self,
        room: &str,
        metadata: &str,
        _cancel: &CancelToken,
    ) -> Result<()> {
        let mut guard = self
            .rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(room) {
            metadata.clone_into(&mut entry.metadata);
            Ok(())
        } else {
            Err(RealtimeError::NotFound(format!("room '{room}' not found")))
        }
    }

    async fn list_participants(
        &self,
        room: &str,
        _cancel: &CancelToken,
    ) -> Result<Vec<RealtimeLiveParticipant>> {
        let guard = self
            .participants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.get(room).cloned().unwrap_or_default())
    }

    async fn update_participant(
        &self,
        _room: &str,
        identity: &str,
        update: &ParticipantUpdateSpec,
        _cancel: &CancelToken,
    ) -> Result<()> {
        self.participant_updates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedParticipantUpdate {
                identity: identity.to_owned(),
                spec: update.clone(),
            });
        Ok(())
    }

    async fn remove_participant(
        &self,
        _room: &str,
        identity: &str,
        revoke_token_ts_ms: Option<i64>,
        _cancel: &CancelToken,
    ) -> Result<()> {
        let remaining_failures = self.fail_remove_attempts.load(Ordering::SeqCst);
        if remaining_failures > 0
            && self
                .fail_remove_attempts
                .compare_exchange(
                    remaining_failures,
                    remaining_failures - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
        {
            return Err(RealtimeError::Provider(
                "simulated transient SFU timeout".to_owned(),
            ));
        }
        self.removals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedRemoval {
                identity: identity.to_owned(),
                revoke_token_ts_ms,
            });
        self.removal_notify.notify_one();
        Ok(())
    }

    async fn mute_published_track(
        &self,
        _room: &str,
        _identity: &str,
        track_sid: &str,
        muted: bool,
        _cancel: &CancelToken,
    ) -> Result<RealtimeLiveTrack> {
        Ok(RealtimeLiveTrack {
            sid: track_sid.to_owned(),
            name: "primary".to_owned(),
            kind: "video".to_owned(),
            source: "camera".to_owned(),
            mime_type: Some("video/h264".to_owned()),
            muted,
            width: Some(1280),
            height: Some(720),
            simulcast: true,
        })
    }

    async fn send_data(
        &self,
        _room: &str,
        data: Vec<u8>,
        delivery: RealtimeDataDelivery,
        topic: Option<String>,
        _destinations: Vec<String>,
        _cancel: &CancelToken,
    ) -> Result<()> {
        self.sent_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedSendData {
                bytes: data,
                delivery,
                topic,
            });
        Ok(())
    }

    async fn create_dispatch(
        &self,
        room: &str,
        agent_name: &str,
        metadata: Option<&str>,
        _cancel: &CancelToken,
    ) -> Result<RealtimeDispatchSummary> {
        let mut guard = self
            .dispatches
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = guard.entry(room.to_owned()).or_default();
        let summary = RealtimeDispatchSummary {
            dispatch_id: format!("AD_{}", list.len() + 1),
            agent_name: agent_name.to_owned(),
            room: room.to_owned(),
            metadata: metadata.unwrap_or_default().to_owned(),
        };
        list.push(summary.clone());
        Ok(summary)
    }

    async fn list_dispatches(
        &self,
        room: &str,
        _cancel: &CancelToken,
    ) -> Result<Vec<RealtimeDispatchSummary>> {
        let guard = self
            .dispatches
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.get(room).cloned().unwrap_or_default())
    }

    async fn delete_dispatch(
        &self,
        room: &str,
        dispatch_id: &str,
        _cancel: &CancelToken,
    ) -> Result<RealtimeDispatchSummary> {
        let mut guard = self
            .dispatches
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = guard.entry(room.to_owned()).or_default();
        let Some(pos) = list.iter().position(|d| d.dispatch_id == dispatch_id) else {
            return Err(RealtimeError::NotFound(format!(
                "dispatch '{dispatch_id}' not found"
            )));
        };
        Ok(list.remove(pos))
    }

    fn mint_join_token(&self, spec: &MintTokenSpec, now_ms: i64) -> Result<MintedToken> {
        self.minted_specs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(spec.clone());
        let ttl_ms = i64::try_from(spec.ttl_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        Ok(MintedToken {
            token: format!("mock_jwt_{}_{}", spec.room, spec.participant_identity),
            expires_at_ms: now_ms.saturating_add(ttl_ms),
        })
    }
}

pub(crate) fn configured_runtime_config(server_url: &str, api_key: &str) -> RealtimeRuntimeConfig {
    RealtimeRuntimeConfig {
        provider: RealtimeProviderKind::Livekit,
        server_url: Some(server_url.to_owned()),
        api_url: None,
        api_key: Some(api_key.to_owned()),
        api_secret: Some(Zeroizing::new(
            "super_secret_test_key_32_bytes_min".to_owned(),
        )),
        ..RealtimeRuntimeConfig::default()
    }
}

pub(crate) struct UnitHarness {
    pub(crate) manager: Arc<RealtimeManager>,
    pub(crate) provider: Arc<MockRealtimeProvider>,
    pub(crate) state: Arc<MockStateBackend>,
    pub(crate) clock: Arc<MockClock>,
    pub(crate) signals: Arc<RecordingSignalSink>,
}

impl UnitHarness {
    pub(crate) fn new() -> Self {
        let cfg = configured_runtime_config("wss://lk-primary.example.com", "API_PRIMARY");
        let primary = Arc::new(MockRealtimeProvider::new(&cfg));
        let primary_fp = cfg.cluster_fingerprint();
        let primary_clone = Arc::clone(&primary);

        let factory: ProviderFactory = Arc::new(move |next_cfg| {
            if next_cfg.cluster_fingerprint() == primary_fp {
                return Ok(Arc::clone(&primary_clone) as Arc<dyn RealtimeProvider>);
            }
            let p = Arc::new(MockRealtimeProvider::new(next_cfg));
            Ok(p as Arc<dyn RealtimeProvider>)
        });

        let state = Arc::new(MockStateBackend::new());
        let clock = Arc::new(MockClock::new(1_760_000_000_000));
        let signals = Arc::new(RecordingSignalSink::new());
        let manager = Arc::new(RealtimeManager::new(RealtimeManagerInit {
            state: Arc::clone(&state) as Arc<dyn RealtimeStateBackend>,
            omachine: None,
            machine_id: Some("mach_local_alpha".to_owned()),
            provider_factory: factory,
            clock: Arc::clone(&clock) as Arc<dyn RealtimeClock>,
            signal_sink: Arc::clone(&signals) as Arc<dyn RealtimeSignalSink>,
            fallback_config: cfg,
            revocation_retry_policy: RevocationRetryPolicy {
                backoffs: vec![Duration::ZERO, Duration::ZERO],
            },
        }));

        Self {
            manager,
            provider: primary,
            state,
            clock,
            signals,
        }
    }
}
