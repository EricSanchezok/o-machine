// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`RealtimeManager`] implementing [`sdk::ExtensionHandler`] across:
//! - Upcall #4 (`Signal`): least-privilege `SignalTopic::Auth` (`Signal::TokenRevoked` eviction)
//! - Upcall #5 (`Control`): 19 live `realtime.*` Control Plane RPCs
//! - Declarative `[config]` hot reload via `on_config_changed` (atomic provider swap + cluster drain)
//! - Startup and periodic `machine_id`-scoped `ListRooms` reconciliation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::event::Source;
use proto::signal::{Signal, SignalFilter, SignalTopic, TokenRevocationReason};
use proto::wire::ExtensionRegistration;
use proto::{Actor, ExtensionConfigSnapshot, SourceId, Value};
use sdk::{
    CancelToken, ExtensionCallContext, ExtensionHandler, ExtensionHandlerError,
    ExtensionSignalContext, OMachineClient,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{debug, info, warn};

use crate::config::{
    MAX_DEPARTURE_TIMEOUT_SECS, MAX_EMPTY_TIMEOUT_SECS, MAX_SESSION_MAX_SECS, MAX_TOKEN_TTL_SECS,
    MIN_DEPARTURE_TIMEOUT_SECS, MIN_EMPTY_TIMEOUT_SECS, MIN_SESSION_MAX_SECS, MIN_TOKEN_TTL_SECS,
    RealtimeRuntimeConfig,
};
use crate::contract::{
    ATTR_ACTOR_KIND, ATTR_ROLE, ATTR_SESSION_ID, ATTR_SOURCE_ID, CLOCK_SKEW_WARN_THRESHOLD_MS,
    CONTROL_DISPATCH_CREATE, CONTROL_DISPATCH_DELETE, CONTROL_DISPATCH_LIST, CONTROL_FLOOR_ACQUIRE,
    CONTROL_FLOOR_RELEASE, CONTROL_FLOOR_RENEW, CONTROL_PARTICIPANT_KICK, CONTROL_SESSION_CLOSE,
    CONTROL_SESSION_GET, CONTROL_SESSION_JOIN, CONTROL_SESSION_LEAVE, CONTROL_SESSION_LIST,
    CONTROL_SESSION_OPEN, CONTROL_SESSION_REFRESH_TOKEN, CONTROL_SESSION_SEND_DATA,
    CONTROL_SESSION_UPDATE, CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_TRACK_MUTE,
    DEFAULT_SESSION_LIST_LIMIT, MAX_APP_METADATA_BYTES, MAX_LOSSY_DATA_BYTES,
    MAX_RELIABLE_DATA_BYTES, MAX_SESSION_LIST_LIMIT, MAX_TITLE_BYTES, REALTIME_CONTROL_NAMESPACE,
    ROOM_NAME_PREFIX, RealtimeCloseReason, RealtimeConfigTestReport, RealtimeDataChannelHints,
    RealtimeDataDelivery, RealtimeDispatchCreateRequest, RealtimeDispatchCreateResponse,
    RealtimeDispatchDeleteRequest, RealtimeDispatchDeleteResponse, RealtimeDispatchListRequest,
    RealtimeDispatchListResponse, RealtimeError, RealtimeEvictionReason,
    RealtimeFloorAcquireRequest, RealtimeFloorLease, RealtimeFloorReleaseRequest,
    RealtimeFloorRenewRequest, RealtimeFloorResponse, RealtimeFloorState, RealtimeIfExistsPolicy,
    RealtimeJoinOffer, RealtimeJoinRole, RealtimeParticipantEvictedSignal,
    RealtimeParticipantKickRequest, RealtimeParticipantKickResponse, RealtimeSessionCloseRequest,
    RealtimeSessionCloseResponse, RealtimeSessionClosedSignal, RealtimeSessionGetRequest,
    RealtimeSessionGetResponse, RealtimeSessionJoinRequest, RealtimeSessionLeaveRequest,
    RealtimeSessionLeaveResponse, RealtimeSessionListRequest, RealtimeSessionListResponse,
    RealtimeSessionOpenRequest, RealtimeSessionOpenResponse, RealtimeSessionOpenedSignal,
    RealtimeSessionRecord, RealtimeSessionRefreshTokenRequest, RealtimeSessionSendDataRequest,
    RealtimeSessionSendDataResponse, RealtimeSessionStatus, RealtimeSessionUpdateRequest,
    RealtimeSessionUpdateResponse, RealtimeSessionUpdatedSignal, RealtimeStatusReport,
    RealtimeTrackMuteRequest, RealtimeTrackMuteResponse, RealtimeTrackedJoin, Result,
    SIGNAL_FLOOR_CHANGED, SIGNAL_PARTICIPANT_EVICTED, SIGNAL_SESSION_CLOSED, SIGNAL_SESSION_OPENED,
    SIGNAL_SESSION_UPDATED, control_service_spec, default_permissions_for_role, signal_specs,
    validate_custom_attributes, validate_resource_key,
};
use crate::floor::{
    CallerIdentity, FloorAcquireInput, FloorController, FloorTransition, is_lease_expired,
    reset_floor_to_default, sync_floor_to_sfu,
};
use crate::provider::{
    CreateRoomSpec, MintTokenSpec, ProviderFactory, RealtimeProvider, default_provider_factory,
};
pub use crate::reconciler::ReconcileReport;
use crate::reconciler::{ClusterRegistry, SessionReconciler};
use crate::revocation::RevocationCoordinator;
pub use crate::revocation::{RevocationOutcome, RevocationRetryPolicy};
pub use crate::state::{
    GatewaySignalSink, GatewayStateBackend, RealtimeClock, RealtimeSignalSink,
    RealtimeStateBackend, SystemRealtimeClock,
};
use crate::state::{ResourceClaim, SessionStore, build_room_metadata_json};

const MAX_DATA_TOPIC_BYTES: usize = 128;
const MAX_IN_FLIGHT_RESOURCE_WAITS: usize = 60;
const IN_FLIGHT_RESOURCE_WAIT_STEP: Duration = Duration::from_millis(25);

struct NoopSignalSink;

#[async_trait]
impl RealtimeSignalSink for NoopSignalSink {
    async fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

/// Construction parameters for [`RealtimeManager`].
pub struct RealtimeManagerInit {
    /// Durable `StateStore` adapter (`GatewayStateBackend` in production, mock in unit tests).
    pub state: Arc<dyn RealtimeStateBackend>,
    /// Optional `OMachineClient` used to resolve local `MachineId` on registration.
    pub omachine: Option<OMachineClient>,
    /// Optional pre-resolved `MachineId` string (overrides lazy identity fetch in tests).
    pub machine_id: Option<String>,
    /// Factory constructing [`RealtimeProvider`] instances from validated runtime config.
    pub provider_factory: ProviderFactory,
    /// Injectable clock (`SystemRealtimeClock` in production, deterministic mock in tests).
    pub clock: Arc<dyn RealtimeClock>,
    /// Signal sink used by background reconciler/revocation workers and direct test invocations.
    pub signal_sink: Arc<dyn RealtimeSignalSink>,
    /// Standalone fallback configuration when host declarative `[config]` is unavailable.
    pub fallback_config: RealtimeRuntimeConfig,
    /// Bounded retry schedule for transient SFU errors during `TokenRevoked` eviction.
    pub revocation_retry_policy: RevocationRetryPolicy,
}

impl RealtimeManagerInit {
    /// Creates an initialization bundle backed by [`GatewayStateBackend`], [`GatewaySignalSink`],
    /// [`default_provider_factory`], and [`SystemRealtimeClock`].
    #[must_use]
    pub fn with_gateway(omachine: OMachineClient, fallback_config: RealtimeRuntimeConfig) -> Self {
        Self {
            state: Arc::new(GatewayStateBackend::new(omachine.clone())),
            signal_sink: Arc::new(GatewaySignalSink::new(omachine.clone())),
            omachine: Some(omachine),
            machine_id: None,
            provider_factory: default_provider_factory(),
            clock: Arc::new(SystemRealtimeClock),
            fallback_config,
            revocation_retry_policy: RevocationRetryPolicy::default(),
        }
    }

    /// Creates a minimal headless init bundle for deterministic unit tests (with no-op signal sink).
    #[must_use]
    pub fn for_testing(
        state: Arc<dyn RealtimeStateBackend>,
        provider_factory: ProviderFactory,
        fallback_config: RealtimeRuntimeConfig,
    ) -> Self {
        Self {
            state,
            omachine: None,
            machine_id: Some("mach_test".to_owned()),
            provider_factory,
            clock: Arc::new(SystemRealtimeClock),
            signal_sink: Arc::new(NoopSignalSink),
            fallback_config,
            revocation_retry_policy: RevocationRetryPolicy::default(),
        }
    }
}

/// Top-level real-time session & media control broker implementing [`sdk::ExtensionHandler`].
pub struct RealtimeManager {
    omachine: Option<OMachineClient>,
    store: Arc<SessionStore>,
    floor: Arc<FloorController>,
    registry: Arc<ClusterRegistry>,
    reconciler: Arc<SessionReconciler>,
    revocation: Arc<RevocationCoordinator>,
    provider_factory: ProviderFactory,
    clock: Arc<dyn RealtimeClock>,
    signal_sink: Arc<dyn RealtimeSignalSink>,
    fallback_config: RealtimeRuntimeConfig,
    live_config: RwLock<RealtimeRuntimeConfig>,
    config_revision: AtomicU64,
    registered_epoch: AtomicU64,
}

impl fmt::Debug for RealtimeManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealtimeManager")
            .field(
                "config_revision",
                &self.config_revision.load(Ordering::Relaxed),
            )
            .field(
                "registered_epoch",
                &self.registered_epoch.load(Ordering::Relaxed),
            )
            .field("machine_id", &self.registry.machine_id())
            .finish_non_exhaustive()
    }
}

impl RealtimeManager {
    /// Constructs a [`RealtimeManager`] from [`RealtimeManagerInit`].
    #[must_use]
    pub fn new(init: RealtimeManagerInit) -> Self {
        let initial_provider = if init.fallback_config.is_configured() {
            match (init.provider_factory)(&init.fallback_config) {
                Ok(p) => Some(p),
                Err(err) => {
                    warn!(
                        error = %err,
                        "initial fallback realtime config failed provider initialization"
                    );
                    None
                }
            }
        } else {
            None
        };

        let store = Arc::new(SessionStore::new(init.state));
        let floor = Arc::new(FloorController::new(
            Arc::clone(&store),
            Arc::clone(&init.clock),
        ));
        let registry = Arc::new(ClusterRegistry::new(
            initial_provider,
            init.machine_id,
            init.fallback_config.reconcile_interval_secs,
        ));
        let reconciler = SessionReconciler::new(
            Arc::clone(&store),
            Arc::clone(&floor),
            Arc::clone(&registry),
            Arc::clone(&init.clock),
            Arc::clone(&init.signal_sink),
        );
        let revocation = Arc::new(RevocationCoordinator::new(
            Arc::clone(&store),
            Arc::clone(&floor),
            Arc::clone(&registry),
            Arc::clone(&init.clock),
            Arc::clone(&init.signal_sink),
            init.revocation_retry_policy,
        ));

        Self {
            omachine: init.omachine,
            store,
            floor,
            registry,
            reconciler,
            revocation,
            provider_factory: init.provider_factory,
            clock: init.clock,
            signal_sink: init.signal_sink,
            live_config: RwLock::new(init.fallback_config.clone()),
            fallback_config: init.fallback_config,
            config_revision: AtomicU64::new(0),
            registered_epoch: AtomicU64::new(0),
        }
    }

    /// Production constructor wiring [`GatewayStateBackend`], [`GatewaySignalSink`], and
    /// [`default_provider_factory`].
    #[must_use]
    pub fn with_gateway(omachine: OMachineClient, fallback_config: RealtimeRuntimeConfig) -> Self {
        Self::new(RealtimeManagerInit::with_gateway(omachine, fallback_config))
    }

    /// Builds the least-privilege [`ExtensionRegistration`] handshake for `WS /v1/extension`.
    ///
    /// Declares zero LLM tools (`capability_groups = []`), zero hooks, zero skills, strictly
    /// `SignalTopic::Auth` subscription (zero `TimelineRead`), 5 custom `realtime.*` signals, and
    /// the 19-action `realtime` Control Plane namespace.
    #[must_use]
    pub fn registration(source: Source) -> ExtensionRegistration {
        ExtensionRegistration::new(source)
            .with_name("Realtime SFU")
            .with_description(env!("CARGO_PKG_DESCRIPTION"))
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_signal_filter(SignalFilter::topics([SignalTopic::Auth]))
            .with_signal_specs(signal_specs())
            .with_control_services(vec![control_service_spec()])
    }

    /// Returns the currently active validated [`RealtimeRuntimeConfig`].
    #[must_use]
    pub fn current_config(&self) -> RealtimeRuntimeConfig {
        self.live_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the latest applied host declarative configuration revision (`0` if unmanaged).
    #[inline]
    #[must_use]
    pub fn config_revision(&self) -> u64 {
        self.config_revision.load(Ordering::Relaxed)
    }

    /// Returns the latest completed Extension Plane registration epoch (`0` before first handshake).
    #[inline]
    #[must_use]
    pub fn registered_epoch(&self) -> u64 {
        self.registered_epoch.load(Ordering::Acquire)
    }

    /// Applies a declarative [`ExtensionConfigSnapshot`], atomically swapping the active
    /// [`RealtimeProvider`] and marking any active sessions on a replaced cluster as `Draining`.
    pub async fn apply_config_snapshot(&self, snapshot: &ExtensionConfigSnapshot) {
        let next_cfg = RealtimeRuntimeConfig::resolve(snapshot, &self.fallback_config);
        let next_provider = if next_cfg.is_configured() {
            match (self.provider_factory)(&next_cfg) {
                Ok(p) => Some(p),
                Err(err) => {
                    warn!(
                        revision = snapshot.revision,
                        error = %err,
                        "failed to build RealtimeProvider from updated config snapshot"
                    );
                    None
                }
            }
        } else {
            None
        };

        {
            let mut guard = self
                .live_config
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next_cfg.clone();
        }
        self.config_revision
            .store(snapshot.revision, Ordering::Release);

        let drained_cluster = self
            .registry
            .swap_active_provider(next_provider, next_cfg.reconcile_interval_secs);

        if let Some(old_fp) = drained_cluster {
            self.mark_cluster_sessions_draining(&old_fp).await;
        }
        self.reconciler.trigger_now();
    }

    /// Runs a single synchronous reconciliation sweep (also used by deterministic unit tests).
    pub async fn reconcile_once(&self, cancel: &CancelToken) -> Result<ReconcileReport> {
        self.reconciler.reconcile_once(cancel).await
    }

    /// Processes a single `Signal::TokenRevoked` event directly (also used by unit tests).
    pub async fn handle_token_revoked(
        &self,
        token_id: &str,
        source_id: &SourceId,
        reason: TokenRevocationReason,
        has_other_active_tokens: bool,
        cancel: &CancelToken,
    ) -> Result<RevocationOutcome> {
        self.revocation
            .handle_token_revoked(token_id, source_id, reason, has_other_active_tokens, cancel)
            .await
    }

    /// Dispatches one canonical `realtime` Control Plane action directly (also used by unit tests).
    pub async fn handle_control(
        &self,
        action: &str,
        payload: Value,
        actor: &Actor,
        cancel: &CancelToken,
    ) -> Result<Value> {
        self.dispatch_control(action, payload, actor, cancel, None)
            .await
    }

    /// Gracefully stops background reconciler and pending revocation retry tasks.
    pub async fn shutdown(&self) {
        self.reconciler.shutdown().await;
        self.revocation.shutdown().await;
    }

    async fn mark_cluster_sessions_draining(&self, old_cluster_fp: &str) {
        let Ok(sessions) = self.store.list_active_sessions().await else {
            return;
        };
        let now_ms = self.clock.now_ms();
        let mut drained = 0usize;
        for session in sessions {
            if session.status == RealtimeSessionStatus::Active
                && session.cluster_fingerprint == old_cluster_fp
            {
                let res = self
                    .store
                    .update_session_cas(&session.session_id, |rec| {
                        if rec.status == RealtimeSessionStatus::Active
                            && rec.cluster_fingerprint == old_cluster_fp
                        {
                            rec.status = RealtimeSessionStatus::Draining;
                            rec.updated_at_ms = now_ms;
                        }
                        Ok(())
                    })
                    .await;
                if res.is_ok() {
                    drained += 1;
                }
            }
        }
        if drained > 0 {
            info!(
                cluster = %old_cluster_fp,
                drained_sessions = drained,
                "marked active sessions on replaced SFU cluster as draining"
            );
        }
    }

    async fn ensure_machine_id_opt(&self) -> Option<String> {
        if let Some(existing) = self.registry.machine_id() {
            return Some(existing);
        }
        if let Some(ref omachine) = self.omachine {
            match omachine.identity().fetch(false).await {
                Ok(snapshot) => {
                    let id = snapshot.machine_id.to_string();
                    self.registry.set_machine_id(id.clone());
                    return Some(id);
                }
                Err(err) => {
                    warn!(error = %err, "failed to fetch local O-Machine machine_id");
                }
            }
        }
        None
    }

    async fn ensure_machine_id(&self) -> String {
        self.ensure_machine_id_opt()
            .await
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn require_active_provider(&self) -> Result<Arc<dyn RealtimeProvider>> {
        self.registry.active_provider().ok_or_else(|| {
            RealtimeError::NotConfigured(
                "realtime SFU provider is not configured (set server_url, api_key, and api_secret via ext.config.patch)"
                    .to_owned(),
            )
        })
    }

    fn require_session_provider(
        &self,
        session: &RealtimeSessionRecord,
    ) -> Result<Arc<dyn RealtimeProvider>> {
        self.registry
            .provider_for_cluster(&session.cluster_fingerprint)
            .ok_or_else(|| {
                RealtimeError::NotConfigured(format!(
                    "no SFU provider handle available for session '{}' cluster '{}'",
                    session.session_id, session.cluster_fingerprint
                ))
            })
    }

    async fn emit_signal(&self, name: &str, payload: Value, ctx: Option<&ExtensionCallContext>) {
        if let Some(call_ctx) = ctx {
            if let Err(err) = call_ctx.emit_signal(name, payload).await {
                warn!(signal = %name, error = %err, "failed to emit realtime custom signal");
            }
        } else if let Err(err) = self.signal_sink.emit(name, payload).await {
            warn!(signal = %name, error = %err, "failed to emit realtime custom signal");
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn dispatch_control(
        &self,
        action: &str,
        payload: Value,
        actor: &Actor,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<Value> {
        match action {
            CONTROL_STATUS => {
                let report = self.handle_status().await?;
                encode_json(&report)
            }
            CONTROL_TEST_CONFIG => {
                let report = self.handle_test_config(cancel).await;
                encode_json(&report)
            }
            CONTROL_SESSION_OPEN => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionOpenRequest = decode_args(CONTROL_SESSION_OPEN, payload)?;
                let resp = self.handle_session_open(req, &caller, cancel, ctx).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_JOIN => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionJoinRequest = decode_args(CONTROL_SESSION_JOIN, payload)?;
                let resp = self.handle_session_join(req, &caller).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_LEAVE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionLeaveRequest = decode_args(CONTROL_SESSION_LEAVE, payload)?;
                let resp = self.handle_session_leave(req, &caller, cancel, ctx).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_REFRESH_TOKEN => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionRefreshTokenRequest =
                    decode_args(CONTROL_SESSION_REFRESH_TOKEN, payload)?;
                let resp = self.handle_session_refresh_token(req, &caller).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_LIST => {
                let _caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionListRequest = decode_args(CONTROL_SESSION_LIST, payload)?;
                let resp = self.handle_session_list(req).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_GET => {
                let _caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionGetRequest = decode_args(CONTROL_SESSION_GET, payload)?;
                let resp = self.handle_session_get(req, cancel).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_UPDATE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionUpdateRequest =
                    decode_args(CONTROL_SESSION_UPDATE, payload)?;
                let resp = self
                    .handle_session_update(req, &caller, cancel, ctx)
                    .await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_CLOSE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionCloseRequest = decode_args(CONTROL_SESSION_CLOSE, payload)?;
                let resp = self.handle_session_close(req, &caller, cancel, ctx).await?;
                encode_json(&resp)
            }
            CONTROL_SESSION_SEND_DATA => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeSessionSendDataRequest =
                    decode_args(CONTROL_SESSION_SEND_DATA, payload)?;
                let resp = self.handle_session_send_data(req, &caller, cancel).await?;
                encode_json(&resp)
            }
            CONTROL_TRACK_MUTE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeTrackMuteRequest = decode_args(CONTROL_TRACK_MUTE, payload)?;
                let resp = self.handle_track_mute(req, &caller, cancel).await?;
                encode_json(&resp)
            }
            CONTROL_PARTICIPANT_KICK => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeParticipantKickRequest =
                    decode_args(CONTROL_PARTICIPANT_KICK, payload)?;
                let resp = self
                    .handle_participant_kick(req, &caller, cancel, ctx)
                    .await?;
                encode_json(&resp)
            }
            CONTROL_FLOOR_ACQUIRE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeFloorAcquireRequest = decode_args(CONTROL_FLOOR_ACQUIRE, payload)?;
                let resp = self.handle_floor_acquire(req, &caller, cancel, ctx).await?;
                encode_json(&resp)
            }
            CONTROL_FLOOR_RENEW => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeFloorRenewRequest = decode_args(CONTROL_FLOOR_RENEW, payload)?;
                let resp = self.handle_floor_renew(req, &caller, cancel).await?;
                encode_json(&resp)
            }
            CONTROL_FLOOR_RELEASE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeFloorReleaseRequest = decode_args(CONTROL_FLOOR_RELEASE, payload)?;
                let resp = self.handle_floor_release(req, &caller, cancel, ctx).await?;
                encode_json(&resp)
            }
            CONTROL_DISPATCH_CREATE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeDispatchCreateRequest =
                    decode_args(CONTROL_DISPATCH_CREATE, payload)?;
                let resp = self.handle_dispatch_create(req, &caller, cancel).await?;
                encode_json(&resp)
            }
            CONTROL_DISPATCH_LIST => {
                let _caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeDispatchListRequest = decode_args(CONTROL_DISPATCH_LIST, payload)?;
                let resp = self.handle_dispatch_list(req, cancel).await?;
                encode_json(&resp)
            }
            CONTROL_DISPATCH_DELETE => {
                let caller = CallerIdentity::from_actor(actor)?;
                let req: RealtimeDispatchDeleteRequest =
                    decode_args(CONTROL_DISPATCH_DELETE, payload)?;
                let resp = self.handle_dispatch_delete(req, &caller, cancel).await?;
                encode_json(&resp)
            }
            unknown => Err(RealtimeError::NotFound(format!(
                "unknown realtime control action '{REALTIME_CONTROL_NAMESPACE}.{unknown}'"
            ))),
        }
    }

    async fn handle_status(&self) -> Result<RealtimeStatusReport> {
        let cfg = self.current_config();
        let sessions = self.store.list_active_sessions().await?;
        let mut active_sessions = 0usize;
        let mut draining_sessions = 0usize;
        let mut tracked_joins = 0usize;
        for session in sessions {
            match session.status {
                RealtimeSessionStatus::Active => {
                    active_sessions += 1;
                    tracked_joins += session.joins.len();
                }
                RealtimeSessionStatus::Draining => {
                    draining_sessions += 1;
                    tracked_joins += session.joins.len();
                }
                RealtimeSessionStatus::Closed => {}
            }
        }
        let machine_id = self.ensure_machine_id_opt().await;
        let (last_reconcile_at_ms, last_reconcile_error) = self.registry.reconcile_health();
        Ok(RealtimeStatusReport {
            provider: cfg.provider,
            configured: self.registry.active_provider().is_some(),
            config_revision: self.config_revision(),
            server_url: cfg.server_url.clone(),
            api_url: cfg.api_url.clone(),
            machine_id,
            active_sessions,
            draining_sessions,
            tracked_joins,
            last_reconcile_at_ms,
            last_reconcile_error,
        })
    }

    async fn handle_test_config(&self, cancel: &CancelToken) -> RealtimeConfigTestReport {
        let cfg = self.current_config();
        let server_url = cfg.server_url.clone().unwrap_or_default();
        let api_url = cfg.effective_api_url().unwrap_or_default();
        let Some(provider) = self.registry.active_provider() else {
            return RealtimeConfigTestReport {
                ok: false,
                provider: cfg.provider,
                server_url,
                api_url,
                live_rooms: 0,
                latency_ms: 0,
                clock_skew_ms: None,
                clock_skew_warning: false,
                message: "realtime SFU is not configured (set server_url, api_key, and api_secret)"
                    .to_owned(),
            };
        };

        match provider.probe(cancel).await {
            Ok(probe) => {
                let clock_skew_warning = probe
                    .clock_skew_ms
                    .is_some_and(|ms| ms.abs() > CLOCK_SKEW_WARN_THRESHOLD_MS);
                let message = if clock_skew_warning {
                    format!(
                        "connected to {} ({} live rooms, {} ms) — WARNING: host-to-SFU clock skew {} ms exceeds {} ms threshold (JWT nbf rejection risk; sync NTP/chrony)",
                        provider.api_url(),
                        probe.live_rooms,
                        probe.latency_ms,
                        probe.clock_skew_ms.unwrap_or(0),
                        CLOCK_SKEW_WARN_THRESHOLD_MS,
                    )
                } else {
                    format!(
                        "connected to {} ({} live rooms, {} ms)",
                        provider.api_url(),
                        probe.live_rooms,
                        probe.latency_ms,
                    )
                };
                RealtimeConfigTestReport {
                    ok: true,
                    provider: provider.provider_kind(),
                    server_url: provider.server_url().to_owned(),
                    api_url: provider.api_url().to_owned(),
                    live_rooms: probe.live_rooms,
                    latency_ms: probe.latency_ms,
                    clock_skew_ms: probe.clock_skew_ms,
                    clock_skew_warning,
                    message,
                }
            }
            Err(err) => RealtimeConfigTestReport {
                ok: false,
                provider: provider.provider_kind(),
                server_url: provider.server_url().to_owned(),
                api_url: provider.api_url().to_owned(),
                live_rooms: 0,
                latency_ms: 0,
                clock_skew_ms: None,
                clock_skew_warning: false,
                message: format!("SFU connectivity probe failed: {err}"),
            },
        }
    }

    async fn handle_session_open(
        &self,
        req: RealtimeSessionOpenRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeSessionOpenResponse> {
        let provider = self.require_active_provider()?;
        let cfg = self.current_config();
        let validated = validate_session_open_request(&req, caller, &cfg)?;

        let now_ms = self.clock.now_ms();
        let machine_id = self.ensure_machine_id().await;
        let session_id = make_session_id(now_ms);
        let room = format!("{ROOM_NAME_PREFIX}{session_id}");

        // Atomically claim caller-scoped `resource_key` BEFORE creating any SFU room so concurrent
        // opens never race and leak duplicate rooms, waiting briefly if a peer open is in flight.
        if let Some(ref rk) = validated.resource_key
            && let Some(existing_id) = self
                .claim_or_await_resource_key(&caller.source_id, rk, &session_id, cancel)
                .await?
        {
            return self
                .handle_existing_resource_session(
                    &existing_id,
                    rk,
                    req,
                    validated.join_role,
                    caller,
                )
                .await;
        }

        let (record, initial_join) = build_new_session_record(
            provider.as_ref(),
            &session_id,
            &room,
            machine_id,
            caller,
            &validated,
            &req,
            now_ms,
        );

        let room_meta_json = build_room_metadata_json(&record)?;
        let create_spec = CreateRoomSpec {
            name: room.clone(),
            metadata: room_meta_json,
            empty_timeout_secs: validated.empty_timeout_secs,
            departure_timeout_secs: validated.departure_timeout_secs,
            max_participants: req.max_participants.unwrap_or(0),
            min_playout_delay_ms: req.min_playout_delay_ms,
            max_playout_delay_ms: req.max_playout_delay_ms,
        };

        self.create_and_persist_session(
            provider.as_ref(),
            &record,
            &create_spec,
            validated.resource_key.as_deref(),
            &caller.source_id,
            cancel,
        )
        .await?;

        let post_create = self
            .finalize_opened_session(
                provider.as_ref(),
                &record,
                initial_join.as_ref(),
                &req.agents,
                cfg.token_ttl_secs,
                now_ms,
                cancel,
            )
            .await;
        let (join_offer, dispatches) = match post_create {
            Ok(pair) => pair,
            Err(err) => {
                self.rollback_failed_open(
                    provider.as_ref(),
                    &record,
                    validated.resource_key.as_deref(),
                    now_ms,
                    cancel,
                )
                .await;
                return Err(err);
            }
        };

        self.emit_session_opened_signal(&record, ctx).await;

        Ok(RealtimeSessionOpenResponse {
            session: record,
            reused: false,
            join_offer,
            dispatches,
        })
    }

    async fn emit_session_opened_signal(
        &self,
        record: &RealtimeSessionRecord,
        ctx: Option<&ExtensionCallContext>,
    ) {
        let signal_payload = serde_json::to_value(&RealtimeSessionOpenedSignal {
            session_id: record.session_id.clone(),
            room: record.room.clone(),
            kind: record.kind,
            owner_source_id: record.owner_source_id.clone(),
            title: record.title.clone(),
            resource_key: record.resource_key.clone(),
            tracks: record.tracks.clone(),
            metadata: record.metadata.clone(),
            floor: record.floor.clone(),
            server_url: record.server_url.clone(),
            max_duration_secs: record.max_duration_secs,
            close_when_owner_leaves: record.close_when_owner_leaves,
            created_at_ms: record.created_at_ms,
        })
        .unwrap_or_default();
        self.emit_signal(SIGNAL_SESSION_OPENED, signal_payload, ctx)
            .await;
    }

    async fn claim_or_await_resource_key(
        &self,
        owner: &SourceId,
        resource_key: &str,
        session_id: &str,
        cancel: &CancelToken,
    ) -> Result<Option<String>> {
        for _ in 0..MAX_IN_FLIGHT_RESOURCE_WAITS {
            let now_ms = self.clock.now_ms();
            match self
                .store
                .claim_resource_key(owner, resource_key, session_id, now_ms)
                .await?
            {
                ResourceClaim::Claimed => return Ok(None),
                ResourceClaim::ExistingActive(existing_id) => return Ok(Some(existing_id)),
                ResourceClaim::InFlight(_) => {
                    if cancel
                        .run_until_cancelled(tokio::time::sleep(IN_FLIGHT_RESOURCE_WAIT_STEP))
                        .await
                        .is_none()
                    {
                        return Err(RealtimeError::Cancelled(
                            "cancelled while awaiting concurrent resource_key open".to_owned(),
                        ));
                    }
                }
            }
        }
        Err(RealtimeError::Conflict(format!(
            "timed out awaiting concurrent session.open for resource_key '{resource_key}'"
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_opened_session(
        &self,
        provider: &dyn RealtimeProvider,
        record: &RealtimeSessionRecord,
        initial_join: Option<&RealtimeTrackedJoin>,
        agents: &[crate::contract::RealtimeAgentDispatchSpec],
        token_ttl_secs: u64,
        now_ms: i64,
        cancel: &CancelToken,
    ) -> Result<(
        Option<RealtimeJoinOffer>,
        Vec<crate::contract::RealtimeDispatchSummary>,
    )> {
        let join_offer = if let Some(tracked) = initial_join {
            self.store
                .index_add_join(
                    &record.owner_source_id,
                    &record.session_id,
                    &tracked.participant_identity,
                )
                .await?;
            Some(mint_join_offer(
                provider,
                record,
                tracked,
                token_ttl_secs,
                now_ms,
            )?)
        } else {
            None
        };

        let dispatches = self
            .dispatch_initial_agents(provider, &record.room, agents, cancel)
            .await?;
        Ok((join_offer, dispatches))
    }

    async fn rollback_failed_open(
        &self,
        provider: &dyn RealtimeProvider,
        record: &RealtimeSessionRecord,
        resource_key: Option<&str>,
        now_ms: i64,
        cancel: &CancelToken,
    ) {
        let _ = provider.delete_room(&record.room, cancel).await;
        let _ = self
            .store
            .update_session_cas(&record.session_id, |rec| {
                rec.status = RealtimeSessionStatus::Closed;
                rec.closed_at_ms = Some(now_ms);
                rec.close_reason = Some(RealtimeCloseReason::ClosedByOwner);
                rec.updated_at_ms = now_ms;
                Ok(())
            })
            .await;
        if let Some(rk) = resource_key {
            let _ = self
                .store
                .release_resource_key(&record.owner_source_id, rk, &record.session_id)
                .await;
        }
        let _ = self.store.index_remove_session(record).await;
    }

    async fn dispatch_initial_agents(
        &self,
        provider: &dyn RealtimeProvider,
        room: &str,
        agents: &[crate::contract::RealtimeAgentDispatchSpec],
        cancel: &CancelToken,
    ) -> Result<Vec<crate::contract::RealtimeDispatchSummary>> {
        let mut dispatches = Vec::with_capacity(agents.len());
        for agent in agents {
            let summary = provider
                .create_dispatch(
                    room,
                    agent.agent_name.trim(),
                    agent.metadata.as_deref(),
                    cancel,
                )
                .await?;
            dispatches.push(summary);
        }
        Ok(dispatches)
    }

    async fn handle_existing_resource_session(
        &self,
        existing_id: &str,
        resource_key: &str,
        req: RealtimeSessionOpenRequest,
        join_role: RealtimeJoinRole,
        caller: &CallerIdentity,
    ) -> Result<RealtimeSessionOpenResponse> {
        if req.if_exists == RealtimeIfExistsPolicy::Error {
            return Err(RealtimeError::Conflict(format!(
                "active realtime session '{existing_id}' already owns resource_key '{resource_key}'"
            )));
        }
        let join_offer = if req.join {
            Some(
                self.handle_session_join(
                    RealtimeSessionJoinRequest {
                        session_id: existing_id.to_owned(),
                        role: join_role,
                        display_name: req.display_name,
                        allowed_sources: req.allowed_sources,
                        ttl_secs: None,
                        attributes: req.attributes,
                        hidden: false,
                    },
                    caller,
                )
                .await?,
            )
        } else {
            None
        };
        let existing_session = self.store.get_session(existing_id).await?.ok_or_else(|| {
            RealtimeError::Conflict(format!(
                "reused session '{existing_id}' closed concurrently"
            ))
        })?;
        Ok(RealtimeSessionOpenResponse {
            session: existing_session,
            reused: true,
            join_offer,
            dispatches: Vec::new(),
        })
    }

    async fn create_and_persist_session(
        &self,
        provider: &dyn RealtimeProvider,
        record: &RealtimeSessionRecord,
        create_spec: &CreateRoomSpec,
        resource_key: Option<&str>,
        owner: &SourceId,
        cancel: &CancelToken,
    ) -> Result<()> {
        if let Err(err) = provider.create_room(create_spec, cancel).await {
            if let Some(rk) = resource_key {
                let _ = self
                    .store
                    .release_resource_key(owner, rk, &record.session_id)
                    .await;
            }
            return Err(err);
        }

        let inserted = match self.store.put_session_if_absent(record).await {
            Ok(ok) => ok,
            Err(err) => {
                let _ = provider.delete_room(&record.room, cancel).await;
                if let Some(rk) = resource_key {
                    let _ = self
                        .store
                        .release_resource_key(owner, rk, &record.session_id)
                        .await;
                }
                return Err(err);
            }
        };
        if !inserted {
            let _ = provider.delete_room(&record.room, cancel).await;
            if let Some(rk) = resource_key {
                let _ = self
                    .store
                    .release_resource_key(owner, rk, &record.session_id)
                    .await;
            }
            return Err(RealtimeError::Conflict(format!(
                "session_id collision for '{}'",
                record.session_id
            )));
        }
        Ok(())
    }

    async fn handle_session_join(
        &self,
        req: RealtimeSessionJoinRequest,
        caller: &CallerIdentity,
    ) -> Result<RealtimeJoinOffer> {
        validate_custom_attributes(&req.attributes)?;
        validate_role_allowed_sources(req.role, &req.allowed_sources)?;
        let cfg = self.current_config();
        let ttl_secs = validate_optional_token_ttl(req.ttl_secs, cfg.token_ttl_secs)?;
        let now_ms = self.clock.now_ms();
        let identity = make_composite_identity(&caller.source_id);
        let permissions = default_permissions_for_role(req.role, req.allowed_sources, req.hidden);

        let tracked = RealtimeTrackedJoin {
            participant_identity: identity.clone(),
            owner_source_id: caller.source_id.clone(),
            actor_kind: caller.actor_kind.to_owned(),
            role: req.role,
            display_name: req.display_name,
            permissions,
            attributes: req.attributes,
            joined_at_ms: now_ms,
            is_owner_producer: false,
            owner_observed_online: false,
        };

        let (updated_session, ()) = self
            .store
            .update_session_cas(&req.session_id, |session| {
                if session.status != RealtimeSessionStatus::Active {
                    return Err(RealtimeError::Conflict(format!(
                        "cannot join {} session '{}'",
                        session.status, session.session_id
                    )));
                }
                if !caller.is_operator && session.owner_source_id != caller.source_id {
                    if req.hidden {
                        return Err(RealtimeError::Unauthorized(format!(
                            "non-owner extension '{}' cannot join session '{}' as hidden",
                            caller.source_id, session.session_id
                        )));
                    }
                    if req.role != RealtimeJoinRole::Viewer {
                        return Err(RealtimeError::Unauthorized(format!(
                            "non-owner extension '{}' cannot join session '{}' with role '{}' (only 'viewer' allowed)",
                            caller.source_id, session.session_id, req.role
                        )));
                    }
                }
                let mut join_entry = tracked.clone();
                // If the session creator opens with `join = false` and joins subsequently as a
                // publisher/participant, mark that join as an owner producer for
                // `close_when_owner_leaves`.
                if session.owner_source_id == caller.source_id
                    && matches!(
                        req.role,
                        RealtimeJoinRole::Publisher | RealtimeJoinRole::Participant
                    )
                {
                    join_entry.is_owner_producer = true;
                }
                session.joins.insert(identity.clone(), join_entry);
                session.updated_at_ms = now_ms;
                Ok(())
            })
            .await?;

        let provider = self.require_session_provider(&updated_session)?;
        self.store
            .index_add_join(&caller.source_id, &updated_session.session_id, &identity)
            .await?;

        let Some(stored_join) = updated_session.joins.get(&identity) else {
            return Err(RealtimeError::Transport(
                "newly persisted join missing from session record".to_owned(),
            ));
        };
        mint_join_offer(
            provider.as_ref(),
            &updated_session,
            stored_join,
            ttl_secs,
            now_ms,
        )
    }

    async fn handle_session_leave(
        &self,
        req: RealtimeSessionLeaveRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeSessionLeaveResponse> {
        let participant_identity = req.participant_identity.trim();
        if participant_identity.is_empty() {
            return Err(RealtimeError::InvalidArgument(
                "participant_identity must be non-empty".to_owned(),
            ));
        }
        let now_ms = self.clock.now_ms();

        let (updated_session, outcome) = self
            .store
            .update_session_cas(&req.session_id, |session| {
                apply_session_leave_cas(session, participant_identity, caller, now_ms)
            })
            .await?;

        match outcome {
            LeaveCasOutcome::AlreadyGone => Ok(RealtimeSessionLeaveResponse {
                session_id: updated_session.session_id,
                participant_identity: participant_identity.to_owned(),
                left_now: false,
                floor_released: false,
                session_closed: false,
                floor: updated_session.floor,
            }),
            LeaveCasOutcome::Left {
                removed_owner,
                floor_syncs,
                floor_released,
                session_closed,
            } => {
                let removed_ids = vec![participant_identity.to_owned()];
                let _ = self
                    .store
                    .index_remove_identities(
                        &removed_owner,
                        &updated_session.session_id,
                        &removed_ids,
                    )
                    .await;

                if session_closed {
                    self.finalize_leave_closed(
                        &updated_session,
                        floor_released,
                        now_ms,
                        cancel,
                        ctx,
                    )
                    .await;
                } else {
                    self.finalize_leave_active(
                        &updated_session,
                        participant_identity,
                        &floor_syncs,
                        floor_released,
                        now_ms,
                        cancel,
                        ctx,
                    )
                    .await;
                }

                Ok(RealtimeSessionLeaveResponse {
                    session_id: updated_session.session_id,
                    participant_identity: participant_identity.to_owned(),
                    left_now: true,
                    floor_released,
                    session_closed,
                    floor: updated_session.floor,
                })
            }
        }
    }

    async fn finalize_leave_closed(
        &self,
        session: &RealtimeSessionRecord,
        floor_released: bool,
        now_ms: i64,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) {
        if let Some(ref rk) = session.resource_key {
            let _ = self
                .store
                .release_resource_key(&session.owner_source_id, rk, &session.session_id)
                .await;
        }
        let _ = self.store.index_remove_session(session).await;
        if let Some(provider) = self
            .registry
            .provider_for_cluster(&session.cluster_fingerprint)
            && let Err(err) = provider.delete_room(&session.room, cancel).await
        {
            warn!(
                session_id = %session.session_id,
                room = %session.room,
                error = %err,
                "delete_room failed during owner session.leave"
            );
        }
        if floor_released {
            let payload =
                serde_json::to_value(FloorTransition::from_session(session, true).to_signal())
                    .unwrap_or_default();
            self.emit_signal(SIGNAL_FLOOR_CHANGED, payload, ctx).await;
        }
        let close_payload = serde_json::to_value(&RealtimeSessionClosedSignal {
            session_id: session.session_id.clone(),
            room: session.room.clone(),
            kind: session.kind,
            owner_source_id: session.owner_source_id.clone(),
            resource_key: session.resource_key.clone(),
            metadata: session.metadata.clone(),
            reason: RealtimeCloseReason::OwnerLeft,
            closed_at_ms: now_ms,
        })
        .unwrap_or_default();
        self.emit_signal(SIGNAL_SESSION_CLOSED, close_payload, ctx)
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_leave_active(
        &self,
        session: &RealtimeSessionRecord,
        participant_identity: &str,
        floor_syncs: &[crate::floor::PendingParticipantSync],
        floor_released: bool,
        now_ms: i64,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) {
        if let Some(provider) = self
            .registry
            .provider_for_cluster(&session.cluster_fingerprint)
        {
            if let Err(err) = provider
                .remove_participant(&session.room, participant_identity, Some(now_ms), cancel)
                .await
            {
                warn!(
                    session_id = %session.session_id,
                    participant = %participant_identity,
                    error = %err,
                    "SFU disconnect/revocation during session.leave failed; relying on revoked_joins fast-guard"
                );
            }
            if floor_released
                && let Err(err) =
                    sync_floor_to_sfu(provider.as_ref(), session, floor_syncs, cancel).await
            {
                warn!(
                    session_id = %session.session_id,
                    error = %err,
                    "failed to sync floor release during session.leave"
                );
            }
        }
        self.reconciler.activate_revocation_guard();
        if floor_released {
            let payload =
                serde_json::to_value(FloorTransition::from_session(session, true).to_signal())
                    .unwrap_or_default();
            self.emit_signal(SIGNAL_FLOOR_CHANGED, payload, ctx).await;
        }
    }

    async fn handle_session_refresh_token(
        &self,
        req: RealtimeSessionRefreshTokenRequest,
        caller: &CallerIdentity,
    ) -> Result<RealtimeJoinOffer> {
        let cfg = self.current_config();
        let ttl_secs = validate_optional_token_ttl(req.ttl_secs, cfg.token_ttl_secs)?;
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if session.status == RealtimeSessionStatus::Closed {
            return Err(RealtimeError::Conflict(format!(
                "cannot refresh token for closed session '{}'",
                session.session_id
            )));
        }
        let Some(join) = session.joins.get(&req.participant_identity) else {
            return Err(RealtimeError::NotFound(format!(
                "participant '{}' not found in session '{}'",
                req.participant_identity, session.session_id
            )));
        };
        if !caller.is_operator && join.owner_source_id != caller.source_id {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' does not own participant '{}'",
                caller.source_id, req.participant_identity
            )));
        }
        let provider = self.require_session_provider(&session)?;
        let now_ms = self.clock.now_ms();
        let mut effective_join = join.clone();
        // Prevent a Controller whose floor lease already expired (prior to the next reconciler
        // sweep) from smuggling stale `can_publish_data = true` into a refreshed JWT.
        if effective_join.role == RealtimeJoinRole::Controller
            && (is_lease_expired(&session.floor, now_ms)
                || session.floor.holder_participant_identity.as_deref()
                    != Some(effective_join.participant_identity.as_str()))
        {
            effective_join.permissions.can_publish_data = false;
        }
        mint_join_offer(
            provider.as_ref(),
            &session,
            &effective_join,
            ttl_secs,
            now_ms,
        )
    }

    async fn handle_session_list(
        &self,
        req: RealtimeSessionListRequest,
    ) -> Result<RealtimeSessionListResponse> {
        let limit = match req.limit {
            Some(0) => {
                return Err(RealtimeError::InvalidArgument(
                    "limit must be at least 1".to_owned(),
                ));
            }
            Some(n) => n.min(MAX_SESSION_LIST_LIMIT),
            None => DEFAULT_SESSION_LIST_LIMIT,
        };
        let cursor = req
            .cursor
            .as_deref()
            .map(parse_session_list_cursor)
            .transpose()?;

        let all = match req.status {
            Some(RealtimeSessionStatus::Closed) => self.store.list_closed_sessions().await?,
            Some(_) => self.store.list_active_sessions().await?,
            None => self.store.list_sessions(req.include_closed).await?,
        };
        let filtered: Vec<RealtimeSessionRecord> = all
            .into_iter()
            .filter(|s| {
                if let Some(kind) = req.kind
                    && s.kind != kind
                {
                    return false;
                }
                if let Some(ref owner) = req.owner
                    && &s.owner_source_id != owner
                {
                    return false;
                }
                if let Some(ref rk) = req.resource_key
                    && s.resource_key.as_deref() != Some(rk.as_str())
                {
                    return false;
                }
                if let Some(status) = req.status {
                    if s.status != status {
                        return false;
                    }
                } else if !req.include_closed && s.status == RealtimeSessionStatus::Closed {
                    return false;
                }
                true
            })
            .collect();
        let total = filtered.len();

        let mut after_cursor = filtered.into_iter().filter(|s| {
            let Some((cursor_ts, ref cursor_id)) = cursor else {
                return true;
            };
            s.created_at_ms < cursor_ts
                || (s.created_at_ms == cursor_ts && s.session_id.as_str() > cursor_id.as_str())
        });

        let mut page: Vec<RealtimeSessionRecord> = after_cursor.by_ref().take(limit + 1).collect();
        let has_more = page.len() > limit;
        if has_more {
            page.truncate(limit);
        }
        let next_cursor = if has_more {
            page.last()
                .map(|last| encode_session_list_cursor(last.created_at_ms, &last.session_id))
        } else {
            None
        };

        Ok(RealtimeSessionListResponse {
            sessions: page,
            total,
            has_more,
            next_cursor,
        })
    }

    async fn handle_session_get(
        &self,
        req: RealtimeSessionGetRequest,
        cancel: &CancelToken,
    ) -> Result<RealtimeSessionGetResponse> {
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        let live_participants = if req.include_live {
            if session.status == RealtimeSessionStatus::Closed {
                Some(Vec::new())
            } else {
                let provider = self.require_session_provider(&session)?;
                Some(provider.list_participants(&session.room, cancel).await?)
            }
        } else {
            None
        };
        Ok(RealtimeSessionGetResponse {
            session,
            live_participants,
        })
    }

    async fn handle_session_update(
        &self,
        req: RealtimeSessionUpdateRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeSessionUpdateResponse> {
        let title = validate_optional_title(req.title)?;
        validate_optional_app_metadata(req.metadata.as_ref())?;
        let now_ms = self.clock.now_ms();

        let (updated, changed) = self
            .store
            .update_session_cas(&req.session_id, |session| {
                if !caller.is_operator && session.owner_source_id != caller.source_id {
                    return Err(RealtimeError::Unauthorized(format!(
                        "caller '{}' does not own session '{}'",
                        caller.source_id, session.session_id
                    )));
                }
                if session.status == RealtimeSessionStatus::Closed {
                    return Err(RealtimeError::Conflict(format!(
                        "cannot update closed session '{}'",
                        session.session_id
                    )));
                }
                let mut mutated = false;
                if let Some(ref t) = title
                    && session.title.as_deref() != Some(t.as_str())
                {
                    session.title = Some(t.clone());
                    mutated = true;
                }
                if let Some(ref tracks) = req.tracks
                    && &session.tracks != tracks
                {
                    session.tracks.clone_from(tracks);
                    mutated = true;
                }
                if let Some(ref meta) = req.metadata
                    && session.metadata.as_ref() != Some(meta)
                {
                    session.metadata = Some(meta.clone());
                    mutated = true;
                }
                if mutated {
                    session.updated_at_ms = now_ms;
                }
                Ok(mutated)
            })
            .await?;

        if changed {
            let signal_payload = serde_json::to_value(&RealtimeSessionUpdatedSignal {
                session_id: updated.session_id.clone(),
                room: updated.room.clone(),
                kind: updated.kind,
                owner_source_id: updated.owner_source_id.clone(),
                title: updated.title.clone(),
                resource_key: updated.resource_key.clone(),
                tracks: updated.tracks.clone(),
                metadata: updated.metadata.clone(),
                updated_at_ms: updated.updated_at_ms,
            })
            .unwrap_or_default();
            self.emit_signal(SIGNAL_SESSION_UPDATED, signal_payload, ctx)
                .await;
        }

        if (changed || req.metadata.is_some())
            && let Ok(provider) = self.require_session_provider(&updated)
        {
            let meta_json = build_room_metadata_json(&updated)?;
            match provider
                .update_room_metadata(&updated.room, &meta_json, cancel)
                .await
            {
                Ok(()) | Err(RealtimeError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        Ok(RealtimeSessionUpdateResponse { session: updated })
    }

    async fn handle_session_close(
        &self,
        req: RealtimeSessionCloseRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeSessionCloseResponse> {
        let existing = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if !caller.is_operator && existing.owner_source_id != caller.source_id {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' does not own session '{}'",
                caller.source_id, existing.session_id
            )));
        }

        let close_reason = if existing.owner_source_id == caller.source_id {
            RealtimeCloseReason::ClosedByOwner
        } else {
            RealtimeCloseReason::ClosedByOperator
        };

        if let Some(provider) = self
            .registry
            .provider_for_cluster(&existing.cluster_fingerprint)
            && let Err(err) = provider.delete_room(&existing.room, cancel).await
        {
            warn!(
                session_id = %existing.session_id,
                room = %existing.room,
                error = %err,
                "delete_room failed during session.close; proceeding to finalize closed state"
            );
        }

        let now_ms = self.clock.now_ms();
        let (closed_session, closed_now) = self
            .store
            .update_session_cas(&req.session_id, |session| {
                if session.status == RealtimeSessionStatus::Closed {
                    return Ok(false);
                }
                session.status = RealtimeSessionStatus::Closed;
                session.closed_at_ms = Some(now_ms);
                session.close_reason = Some(close_reason);
                session.updated_at_ms = now_ms;
                Ok(true)
            })
            .await?;

        if closed_now {
            info!(
                session_id = %closed_session.session_id,
                room = %closed_session.room,
                actor = %caller.source_id,
                close_reason = ?close_reason,
                note = req.reason.as_deref().unwrap_or(""),
                "realtime session closed"
            );
            if let Some(ref rk) = closed_session.resource_key {
                let _ = self
                    .store
                    .release_resource_key(&closed_session.owner_source_id, rk, &req.session_id)
                    .await;
            }
            let _ = self.store.index_remove_session(&closed_session).await;

            let signal_payload = serde_json::to_value(&RealtimeSessionClosedSignal {
                session_id: closed_session.session_id.clone(),
                room: closed_session.room.clone(),
                kind: closed_session.kind,
                owner_source_id: closed_session.owner_source_id.clone(),
                resource_key: closed_session.resource_key.clone(),
                metadata: closed_session.metadata.clone(),
                reason: close_reason,
                closed_at_ms: now_ms,
            })
            .unwrap_or_default();
            self.emit_signal(SIGNAL_SESSION_CLOSED, signal_payload, ctx)
                .await;
        }

        Ok(RealtimeSessionCloseResponse {
            session: closed_session,
            closed_now,
        })
    }

    async fn handle_session_send_data(
        &self,
        req: RealtimeSessionSendDataRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
    ) -> Result<RealtimeSessionSendDataResponse> {
        let topic = req.topic.trim();
        if topic.is_empty() || topic.len() > MAX_DATA_TOPIC_BYTES {
            return Err(RealtimeError::InvalidArgument(format!(
                "data topic must be 1..={MAX_DATA_TOPIC_BYTES} bytes"
            )));
        }

        let bytes = serde_json::to_vec(&req.payload).map_err(|err| {
            RealtimeError::InvalidArgument(format!("serialize send_data payload: {err}"))
        })?;
        let max_bytes = match req.delivery {
            RealtimeDataDelivery::Reliable => MAX_RELIABLE_DATA_BYTES,
            RealtimeDataDelivery::Lossy => MAX_LOSSY_DATA_BYTES,
        };
        if bytes.len() > max_bytes {
            return Err(RealtimeError::InvalidArgument(format!(
                "{} send_data payload {} bytes exceeds {} byte cap",
                req.delivery,
                bytes.len(),
                max_bytes
            )));
        }

        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if session.status == RealtimeSessionStatus::Closed {
            return Err(RealtimeError::Conflict(format!(
                "cannot send_data to closed session '{}'",
                session.session_id
            )));
        }

        let authorized = caller.is_operator
            || session.owner_source_id == caller.source_id
            || session
                .joins
                .values()
                .any(|j| j.owner_source_id == caller.source_id && j.permissions.can_publish_data);
        if !authorized {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' lacks data publish authorization for session '{}'",
                caller.source_id, session.session_id
            )));
        }

        let provider = self.require_session_provider(&session)?;
        let bytes_sent = bytes.len();
        provider
            .send_data(
                &session.room,
                bytes,
                req.delivery,
                Some(topic.to_owned()),
                req.destination_identities,
                cancel,
            )
            .await?;

        Ok(RealtimeSessionSendDataResponse {
            session_id: session.session_id,
            bytes_sent,
        })
    }

    async fn handle_track_mute(
        &self,
        req: RealtimeTrackMuteRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
    ) -> Result<RealtimeTrackMuteResponse> {
        let participant_identity = req.participant_identity.trim();
        let track_sid = req.track_sid.trim();
        if participant_identity.is_empty() || track_sid.is_empty() {
            return Err(RealtimeError::InvalidArgument(
                "participant_identity and track_sid must be non-empty".to_owned(),
            ));
        }

        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if session.status == RealtimeSessionStatus::Closed {
            return Err(RealtimeError::Conflict(format!(
                "cannot mute track on closed session '{}'",
                session.session_id
            )));
        }

        let owns_participant = session
            .joins
            .get(participant_identity)
            .is_some_and(|j| j.owner_source_id == caller.source_id);
        if !caller.is_operator && session.owner_source_id != caller.source_id && !owns_participant {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' cannot mute track '{}' for participant '{}'",
                caller.source_id, track_sid, participant_identity
            )));
        }

        let provider = self.require_session_provider(&session)?;
        let track = provider
            .mute_published_track(
                &session.room,
                participant_identity,
                track_sid,
                req.muted,
                cancel,
            )
            .await?;

        Ok(RealtimeTrackMuteResponse {
            session_id: session.session_id,
            track,
        })
    }

    async fn handle_participant_kick(
        &self,
        req: RealtimeParticipantKickRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeParticipantKickResponse> {
        if req.participant_identity.is_none() && req.source_id.is_none() {
            return Err(RealtimeError::InvalidArgument(
                "participant.kick requires at least one of 'participant_identity' or 'source_id'"
                    .to_owned(),
            ));
        }

        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if session.status == RealtimeSessionStatus::Closed {
            return Err(RealtimeError::Conflict(format!(
                "cannot kick participant from closed session '{}'",
                session.session_id
            )));
        }
        if !caller.is_operator && session.owner_source_id != caller.source_id {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' is not authorized to kick participants from session '{}'",
                caller.source_id, session.session_id
            )));
        }

        let provider = self.require_session_provider(&session)?;
        let (target_ids, target_owners) = resolve_kick_targets(&session, &req);
        let revoke_token_ts_ms = self.clock.now_ms();

        // 1. Release Floor Control if held by any kicked identity.
        if let Some(transition) = self
            .floor
            .release_if_held_by(provider.as_ref(), &session.session_id, &target_ids, cancel)
            .await?
        {
            let payload = serde_json::to_value(transition.to_signal()).unwrap_or_default();
            self.emit_signal(SIGNAL_FLOOR_CHANGED, payload, ctx).await;
        }

        // 2. Remove tracked joins atomically, record revocation tombstones, and prune source index.
        let updated_session = self
            .prune_kicked_joins(
                &session.session_id,
                &target_ids,
                &target_owners,
                revoke_token_ts_ms,
            )
            .await?;

        // 3. Evict on SFU with `revoke_token_ts` and emit `SIGNAL_PARTICIPANT_EVICTED`.
        for identity in &target_ids {
            provider
                .remove_participant(&session.room, identity, Some(revoke_token_ts_ms), cancel)
                .await?;
            let evicted_source = target_owners
                .get(identity)
                .cloned()
                .unwrap_or_else(|| session.owner_source_id.clone());
            let payload = serde_json::to_value(&RealtimeParticipantEvictedSignal {
                session_id: session.session_id.clone(),
                room: session.room.clone(),
                kind: session.kind,
                resource_key: session.resource_key.clone(),
                metadata: session.metadata.clone(),
                source_id: evicted_source,
                participant_identity: identity.clone(),
                reason: RealtimeEvictionReason::Kicked,
            })
            .unwrap_or_default();
            self.emit_signal(SIGNAL_PARTICIPANT_EVICTED, payload, ctx)
                .await;
        }

        if !target_ids.is_empty() {
            info!(
                session_id = %session.session_id,
                room = %session.room,
                actor = %caller.source_id,
                evicted = target_ids.len(),
                note = req.reason.as_deref().unwrap_or(""),
                "evicted realtime participants via participant.kick"
            );
            self.reconciler.activate_revocation_guard();
        }
        Ok(RealtimeParticipantKickResponse {
            session_id: session.session_id,
            evicted_identities: target_ids,
            revoke_token_ts_ms,
            floor: updated_session.floor,
        })
    }

    async fn prune_kicked_joins(
        &self,
        session_id: &str,
        target_ids: &[String],
        target_owners: &BTreeMap<String, SourceId>,
        revoke_token_ts_ms: i64,
    ) -> Result<RealtimeSessionRecord> {
        let guard_until_ms = revoke_token_ts_ms.saturating_add(
            i64::try_from(MAX_TOKEN_TTL_SECS.saturating_mul(1_000)).unwrap_or(i64::MAX),
        );
        let (updated_session, ()) = self
            .store
            .update_session_cas(session_id, |rec| {
                rec.revoked_joins.retain(|_, exp| *exp > revoke_token_ts_ms);
                for id in target_ids {
                    rec.joins.remove(id);
                    rec.revoked_joins.insert(id.clone(), guard_until_ms);
                }
                rec.updated_at_ms = revoke_token_ts_ms;
                Ok(())
            })
            .await?;

        let mut by_source: BTreeMap<SourceId, Vec<String>> = BTreeMap::new();
        for (pid, owner) in target_owners {
            by_source
                .entry(owner.clone())
                .or_default()
                .push(pid.clone());
        }
        for (owner, ids) in by_source {
            let _ = self
                .store
                .index_remove_identities(&owner, session_id, &ids)
                .await;
        }
        Ok(updated_session)
    }

    async fn handle_floor_acquire(
        &self,
        req: RealtimeFloorAcquireRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeFloorResponse> {
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        let provider = self.require_session_provider(&session)?;
        let cfg = self.current_config();
        let lease_secs = req.lease_secs.unwrap_or(cfg.default_floor_lease_secs);

        let transition = self
            .floor
            .acquire(
                provider.as_ref(),
                FloorAcquireInput {
                    session_id: &req.session_id,
                    caller,
                    participant_identity: req.participant_identity.trim(),
                    lease_secs,
                    force: req.force,
                },
                cancel,
            )
            .await?;

        if let Some(exp) = transition.floor.expires_at_ms {
            self.reconciler.schedule_floor_expiry(exp);
        }
        if transition.changed {
            let payload = serde_json::to_value(transition.to_signal()).unwrap_or_default();
            self.emit_signal(SIGNAL_FLOOR_CHANGED, payload, ctx).await;
        }

        Ok(RealtimeFloorResponse {
            session_id: transition.session_id,
            floor: transition.floor,
        })
    }

    async fn handle_floor_renew(
        &self,
        req: RealtimeFloorRenewRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
    ) -> Result<RealtimeFloorResponse> {
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        let provider = self.require_session_provider(&session)?;
        let cfg = self.current_config();
        let lease_secs = req.lease_secs.unwrap_or(cfg.default_floor_lease_secs);

        let transition = self
            .floor
            .renew(
                provider.as_ref(),
                &req.session_id,
                caller,
                req.lease_epoch,
                lease_secs,
                cancel,
            )
            .await?;

        if let Some(exp) = transition.floor.expires_at_ms {
            self.reconciler.schedule_floor_expiry(exp);
        }
        Ok(RealtimeFloorResponse {
            session_id: transition.session_id,
            floor: transition.floor,
        })
    }

    async fn handle_floor_release(
        &self,
        req: RealtimeFloorReleaseRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<RealtimeFloorResponse> {
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        let provider = self.require_session_provider(&session)?;

        let transition = self
            .floor
            .release(
                provider.as_ref(),
                &req.session_id,
                caller,
                req.lease_epoch,
                cancel,
            )
            .await?;

        if let Some(exp) = transition.floor.expires_at_ms {
            self.reconciler.schedule_floor_expiry(exp);
        }
        if transition.changed {
            let payload = serde_json::to_value(transition.to_signal()).unwrap_or_default();
            self.emit_signal(SIGNAL_FLOOR_CHANGED, payload, ctx).await;
        }

        Ok(RealtimeFloorResponse {
            session_id: transition.session_id,
            floor: transition.floor,
        })
    }

    async fn handle_dispatch_create(
        &self,
        req: RealtimeDispatchCreateRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchCreateResponse> {
        let agent_name = req.agent_name.trim();
        if agent_name.is_empty() {
            return Err(RealtimeError::InvalidArgument(
                "agent_name must be non-empty".to_owned(),
            ));
        }
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if session.status != RealtimeSessionStatus::Active {
            return Err(RealtimeError::Conflict(format!(
                "cannot create agent dispatch on {} session '{}'",
                session.status, session.session_id
            )));
        }
        if !caller.is_operator && session.owner_source_id != caller.source_id {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' does not own session '{}'",
                caller.source_id, session.session_id
            )));
        }

        let provider = self.require_session_provider(&session)?;
        let dispatch = provider
            .create_dispatch(&session.room, agent_name, req.metadata.as_deref(), cancel)
            .await?;

        Ok(RealtimeDispatchCreateResponse {
            session_id: session.session_id,
            dispatch,
        })
    }

    async fn handle_dispatch_list(
        &self,
        req: RealtimeDispatchListRequest,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchListResponse> {
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        let dispatches = if session.status == RealtimeSessionStatus::Closed {
            Vec::new()
        } else {
            let provider = self.require_session_provider(&session)?;
            provider.list_dispatches(&session.room, cancel).await?
        };
        Ok(RealtimeDispatchListResponse {
            session_id: session.session_id,
            dispatches,
        })
    }

    async fn handle_dispatch_delete(
        &self,
        req: RealtimeDispatchDeleteRequest,
        caller: &CallerIdentity,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchDeleteResponse> {
        let dispatch_id = req.dispatch_id.trim();
        if dispatch_id.is_empty() {
            return Err(RealtimeError::InvalidArgument(
                "dispatch_id must be non-empty".to_owned(),
            ));
        }
        let session = self
            .store
            .get_session(&req.session_id)
            .await?
            .ok_or_else(|| {
                RealtimeError::NotFound(format!("realtime session '{}' not found", req.session_id))
            })?;
        if session.status == RealtimeSessionStatus::Closed {
            return Err(RealtimeError::Conflict(format!(
                "cannot delete dispatch on closed session '{}'",
                session.session_id
            )));
        }
        if !caller.is_operator && session.owner_source_id != caller.source_id {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' does not own session '{}'",
                caller.source_id, session.session_id
            )));
        }
        let provider = self.require_session_provider(&session)?;
        let dispatch = provider
            .delete_dispatch(&session.room, dispatch_id, cancel)
            .await?;
        Ok(RealtimeDispatchDeleteResponse {
            session_id: session.session_id,
            dispatch,
        })
    }
}

#[async_trait]
impl ExtensionHandler for RealtimeManager {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        let machine_id = self.ensure_machine_id().await;
        self.reconciler.start().await;
        self.registered_epoch.store(epoch, Ordering::Release);
        info!(
            epoch,
            reconnected,
            machine_id = %machine_id,
            "oms-ext-realtime registered on ExtensionPlane"
        );
        self.reconciler.trigger_now();
    }

    async fn on_config_changed(&self, config: Arc<ExtensionConfigSnapshot>) {
        info!(
            revision = config.revision,
            extension_id = %config.extension_id,
            "applying hot-reloaded realtime extension config"
        );
        self.apply_config_snapshot(&config).await;
    }

    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        if let Signal::TokenRevoked {
            token_id,
            source_id,
            reason,
            has_other_active_tokens,
        } = signal
        {
            match self
                .revocation
                .handle_token_revoked(
                    &token_id,
                    &source_id,
                    reason,
                    has_other_active_tokens,
                    ctx.cancel(),
                )
                .await
            {
                Ok(outcome) => {
                    if !outcome.evicted_identities.is_empty() {
                        self.reconciler.activate_revocation_guard();
                    }
                }
                Err(err) => {
                    warn!(
                        token_id = %token_id,
                        source_id = %source_id,
                        error = %err,
                        "failed to process TokenRevoked eviction"
                    );
                }
            }
        } else {
            debug!(topic = ?signal.topic(), "ignoring non-Auth signal in realtime extension");
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != REALTIME_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown control namespace '{namespace}'"
            )));
        }
        let Some(actor) = ctx.actor() else {
            return Err(ExtensionHandlerError::unauthorized(
                "missing authenticated calling actor on realtime control RPC",
            ));
        };
        self.dispatch_control(action, payload, actor, ctx.cancel(), Some(&ctx))
            .await
            .map_err(|err| ExtensionHandlerError::new(err.code(), err.to_string()))
    }
}

enum LeaveCasOutcome {
    AlreadyGone,
    Left {
        removed_owner: SourceId,
        floor_syncs: Vec<crate::floor::PendingParticipantSync>,
        floor_released: bool,
        session_closed: bool,
    },
}

fn apply_session_leave_cas(
    session: &mut RealtimeSessionRecord,
    participant_identity: &str,
    caller: &CallerIdentity,
    now_ms: i64,
) -> Result<LeaveCasOutcome> {
    if let Some(existing) = session.joins.get(participant_identity) {
        let authorized = caller.is_operator
            || session.owner_source_id == caller.source_id
            || existing.owner_source_id == caller.source_id;
        if !authorized {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' is not authorized to remove participant '{}'",
                caller.source_id, participant_identity
            )));
        }
        if session.status == RealtimeSessionStatus::Closed {
            return Ok(LeaveCasOutcome::AlreadyGone);
        }
        let Some(removed) = session.joins.remove(participant_identity) else {
            return Ok(LeaveCasOutcome::AlreadyGone);
        };
        let guard_until_ms = now_ms.saturating_add(
            i64::try_from(MAX_TOKEN_TTL_SECS.saturating_mul(1_000)).unwrap_or(i64::MAX),
        );
        session.revoked_joins.retain(|_, exp| *exp > now_ms);
        session
            .revoked_joins
            .insert(participant_identity.to_owned(), guard_until_ms);
        let (floor_syncs, floor_released) =
            if session.floor.holder_participant_identity.as_deref() == Some(participant_identity) {
                reset_floor_to_default(session, now_ms)
            } else {
                (Vec::new(), false)
            };
        let session_closed = removed.is_owner_producer
            && session.close_when_owner_leaves
            && !session.joins.values().any(|j| j.is_owner_producer);
        if session_closed {
            session.status = RealtimeSessionStatus::Closed;
            session.closed_at_ms = Some(now_ms);
            session.close_reason = Some(RealtimeCloseReason::OwnerLeft);
        }
        session.updated_at_ms = now_ms;
        Ok(LeaveCasOutcome::Left {
            removed_owner: removed.owner_source_id,
            floor_syncs,
            floor_released,
            session_closed,
        })
    } else {
        let owns_prefix = parse_source_from_composite_identity(participant_identity)
            .is_some_and(|src| src == caller.source_id);
        let authorized =
            caller.is_operator || session.owner_source_id == caller.source_id || owns_prefix;
        if !authorized {
            return Err(RealtimeError::Unauthorized(format!(
                "caller '{}' is not authorized to leave participant '{}'",
                caller.source_id, participant_identity
            )));
        }
        Ok(LeaveCasOutcome::AlreadyGone)
    }
}

struct ValidatedSessionOpen {
    title: Option<String>,
    resource_key: Option<String>,
    initial_floor_state: RealtimeFloorState,
    empty_timeout_secs: u32,
    departure_timeout_secs: u32,
    max_duration_secs: u64,
    join_role: RealtimeJoinRole,
}

fn validate_session_open_request(
    req: &RealtimeSessionOpenRequest,
    caller: &CallerIdentity,
    cfg: &RealtimeRuntimeConfig,
) -> Result<ValidatedSessionOpen> {
    let title = validate_optional_title(req.title.clone())?;
    let resource_key = req
        .resource_key
        .as_deref()
        .map(validate_resource_key)
        .transpose()?;
    validate_optional_app_metadata(req.metadata.as_ref())?;
    validate_custom_attributes(&req.attributes)?;

    let initial_floor_state = match req.initial_floor {
        None | Some(RealtimeFloorState::Released) => RealtimeFloorState::Released,
        Some(RealtimeFloorState::AgentOwned) => RealtimeFloorState::AgentOwned,
        Some(RealtimeFloorState::HumanOwned) => {
            return Err(RealtimeError::InvalidArgument(
                "initial_floor cannot be 'human_owned' on open; join then call realtime.floor.acquire"
                    .to_owned(),
            ));
        }
    };

    let empty_timeout_secs = match req.empty_timeout_secs {
        Some(v) if (MIN_EMPTY_TIMEOUT_SECS..=MAX_EMPTY_TIMEOUT_SECS).contains(&v) => v,
        Some(v) => {
            return Err(RealtimeError::InvalidArgument(format!(
                "empty_timeout_secs {v} out of bounds ({MIN_EMPTY_TIMEOUT_SECS}..={MAX_EMPTY_TIMEOUT_SECS})"
            )));
        }
        None => cfg.default_empty_timeout_secs,
    };
    let departure_timeout_secs = match req.departure_timeout_secs {
        Some(v) if (MIN_DEPARTURE_TIMEOUT_SECS..=MAX_DEPARTURE_TIMEOUT_SECS).contains(&v) => v,
        Some(v) => {
            return Err(RealtimeError::InvalidArgument(format!(
                "departure_timeout_secs {v} out of bounds ({MIN_DEPARTURE_TIMEOUT_SECS}..={MAX_DEPARTURE_TIMEOUT_SECS})"
            )));
        }
        None => cfg.default_departure_timeout_secs,
    };
    let max_duration_secs = match req.max_duration_secs {
        Some(v) if (MIN_SESSION_MAX_SECS..=MAX_SESSION_MAX_SECS).contains(&v) => v,
        Some(v) => {
            return Err(RealtimeError::InvalidArgument(format!(
                "max_duration_secs {v} out of bounds ({MIN_SESSION_MAX_SECS}..={MAX_SESSION_MAX_SECS})"
            )));
        }
        None => cfg.default_session_max_secs,
    };

    if req.max_participants == Some(0) {
        return Err(RealtimeError::InvalidArgument(
            "max_participants must be at least 1 (omit for unlimited)".to_owned(),
        ));
    }
    if let (Some(min_ms), Some(max_ms)) = (req.min_playout_delay_ms, req.max_playout_delay_ms)
        && min_ms > max_ms
    {
        return Err(RealtimeError::InvalidArgument(format!(
            "min_playout_delay_ms ({min_ms}) cannot exceed max_playout_delay_ms ({max_ms})"
        )));
    }
    for agent in &req.agents {
        if agent.agent_name.trim().is_empty() {
            return Err(RealtimeError::InvalidArgument(
                "agents[].agent_name must be non-empty".to_owned(),
            ));
        }
    }

    let join_role = req.join_role.unwrap_or(if caller.is_operator {
        RealtimeJoinRole::Participant
    } else {
        RealtimeJoinRole::Publisher
    });
    if req.join {
        validate_role_allowed_sources(join_role, &req.allowed_sources)?;
    }

    Ok(ValidatedSessionOpen {
        title,
        resource_key,
        initial_floor_state,
        empty_timeout_secs,
        departure_timeout_secs,
        max_duration_secs,
        join_role,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_new_session_record(
    provider: &dyn RealtimeProvider,
    session_id: &str,
    room: &str,
    machine_id: String,
    caller: &CallerIdentity,
    validated: &ValidatedSessionOpen,
    req: &RealtimeSessionOpenRequest,
    now_ms: i64,
) -> (RealtimeSessionRecord, Option<RealtimeTrackedJoin>) {
    let floor = RealtimeFloorLease {
        state: validated.initial_floor_state,
        lease_epoch: 1,
        default_state: validated.initial_floor_state,
        holder_source_id: None,
        holder_participant_identity: None,
        expires_at_ms: None,
        updated_at_ms: now_ms,
    };

    let mut joins = BTreeMap::new();
    let initial_join = if req.join {
        let identity = make_composite_identity(&caller.source_id);
        let permissions =
            default_permissions_for_role(validated.join_role, req.allowed_sources.clone(), false);
        let tracked = RealtimeTrackedJoin {
            participant_identity: identity.clone(),
            owner_source_id: caller.source_id.clone(),
            actor_kind: caller.actor_kind.to_owned(),
            role: validated.join_role,
            display_name: req.display_name.clone(),
            permissions,
            attributes: req.attributes.clone(),
            joined_at_ms: now_ms,
            is_owner_producer: matches!(
                validated.join_role,
                RealtimeJoinRole::Publisher | RealtimeJoinRole::Participant
            ),
            owner_observed_online: false,
        };
        joins.insert(identity, tracked.clone());
        Some(tracked)
    } else {
        None
    };

    let record = RealtimeSessionRecord {
        session_id: session_id.to_owned(),
        room: room.to_owned(),
        machine_id,
        provider: provider.provider_kind(),
        cluster_fingerprint: provider.cluster_fingerprint().to_owned(),
        server_url: provider.server_url().to_owned(),
        kind: req.kind,
        status: RealtimeSessionStatus::Active,
        owner_source_id: caller.source_id.clone(),
        title: validated.title.clone(),
        resource_key: validated.resource_key.clone(),
        tracks: req.tracks.clone(),
        metadata: req.metadata.clone(),
        floor,
        max_duration_secs: validated.max_duration_secs,
        close_when_owner_leaves: req.close_when_owner_leaves,
        joins,
        revoked_joins: BTreeMap::new(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        closed_at_ms: None,
        close_reason: None,
    };
    (record, initial_join)
}

fn resolve_kick_targets(
    session: &RealtimeSessionRecord,
    req: &RealtimeParticipantKickRequest,
) -> (Vec<String>, BTreeMap<String, SourceId>) {
    let mut target_set: BTreeSet<String> = BTreeSet::new();
    let mut target_owners: BTreeMap<String, SourceId> = BTreeMap::new();

    if let Some(ref pid) = req.participant_identity {
        let trimmed = pid.trim();
        if !trimmed.is_empty() {
            target_set.insert(trimmed.to_owned());
            if let Some(join) = session.joins.get(trimmed) {
                target_owners.insert(trimmed.to_owned(), join.owner_source_id.clone());
            } else if let Some(ref explicit_src) = req.source_id {
                target_owners.insert(trimmed.to_owned(), explicit_src.clone());
            } else if let Some(prefix_src) = parse_source_from_composite_identity(trimmed) {
                target_owners.insert(trimmed.to_owned(), prefix_src);
            }
        }
    }
    if let Some(ref src) = req.source_id {
        for (pid, join) in &session.joins {
            if &join.owner_source_id == src {
                target_set.insert(pid.clone());
                target_owners.insert(pid.clone(), src.clone());
            }
        }
    }

    (target_set.into_iter().collect(), target_owners)
}

fn mint_join_offer(
    provider: &dyn RealtimeProvider,
    session: &RealtimeSessionRecord,
    join: &RealtimeTrackedJoin,
    ttl_secs: u64,
    now_ms: i64,
) -> Result<RealtimeJoinOffer> {
    let mut attributes = join.attributes.clone();
    attributes.insert(
        ATTR_SOURCE_ID.to_owned(),
        join.owner_source_id.as_str().to_owned(),
    );
    attributes.insert(ATTR_ROLE.to_owned(), join.role.as_str().to_owned());
    attributes.insert(ATTR_ACTOR_KIND.to_owned(), join.actor_kind.clone());
    attributes.insert(ATTR_SESSION_ID.to_owned(), session.session_id.clone());

    let minted = provider.mint_join_token(
        &MintTokenSpec {
            room: session.room.clone(),
            participant_identity: join.participant_identity.clone(),
            display_name: join.display_name.clone(),
            permissions: join.permissions.clone(),
            attributes,
            ttl_secs,
        },
        now_ms,
    )?;

    Ok(RealtimeJoinOffer {
        transport: provider.provider_kind(),
        url: provider.server_url().to_owned(),
        room: session.room.clone(),
        session_id: session.session_id.clone(),
        kind: session.kind,
        title: session.title.clone(),
        resource_key: session.resource_key.clone(),
        participant_identity: join.participant_identity.clone(),
        token: minted.token,
        expires_at_ms: minted.expires_at_ms,
        role: join.role,
        permissions: join.permissions.clone(),
        attributes: join.attributes.clone(),
        floor: session.floor.clone(),
        data_channels: RealtimeDataChannelHints::default(),
    })
}

fn encode_session_list_cursor(created_at_ms: i64, session_id: &str) -> String {
    format!("{created_at_ms}:{session_id}")
}

fn parse_session_list_cursor(raw: &str) -> Result<(i64, String)> {
    let trimmed = raw.trim();
    let Some((ts_str, id_str)) = trimmed.split_once(':') else {
        return Err(RealtimeError::InvalidArgument(format!(
            "invalid session list cursor '{raw}'"
        )));
    };
    let ts: i64 = ts_str.parse().map_err(|_| {
        RealtimeError::InvalidArgument(format!("invalid session list cursor '{raw}'"))
    })?;
    if id_str.is_empty() || id_str.chars().any(char::is_control) {
        return Err(RealtimeError::InvalidArgument(format!(
            "invalid session list cursor '{raw}'"
        )));
    }
    Ok((ts, id_str.to_owned()))
}

fn make_session_id(now_ms: i64) -> String {
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0) & 0x0000_ffff_ffff_ffff;
    let entropy = rand::random::<u64>() & 0x0000_ffff_ffff_ffff;
    format!("rt_{ts:012x}{entropy:012x}")
}

fn make_composite_identity(source_id: &SourceId) -> String {
    let suffix = rand::random::<u64>() & 0x0000_00ff_ffff_ffff;
    format!("{source_id}#{suffix:010x}")
}

fn parse_source_from_composite_identity(identity: &str) -> Option<SourceId> {
    let (prefix, _) = identity.rsplit_once('#')?;
    SourceId::new(prefix).ok()
}

fn validate_optional_title(title: Option<String>) -> Result<Option<String>> {
    let Some(raw) = title else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_TITLE_BYTES {
        return Err(RealtimeError::InvalidArgument(format!(
            "title exceeds {MAX_TITLE_BYTES} bytes"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_optional_app_metadata(meta: Option<&Value>) -> Result<()> {
    let Some(val) = meta else {
        return Ok(());
    };
    let encoded = serde_json::to_vec(val)
        .map_err(|err| RealtimeError::InvalidArgument(format!("encode metadata: {err}")))?;
    if encoded.len() > MAX_APP_METADATA_BYTES {
        return Err(RealtimeError::InvalidArgument(format!(
            "metadata payload {} bytes exceeds {} byte limit",
            encoded.len(),
            MAX_APP_METADATA_BYTES
        )));
    }
    Ok(())
}

fn validate_optional_token_ttl(ttl_secs: Option<u64>, default_ttl: u64) -> Result<u64> {
    let ttl = ttl_secs.unwrap_or(default_ttl);
    if !(MIN_TOKEN_TTL_SECS..=MAX_TOKEN_TTL_SECS).contains(&ttl) {
        return Err(RealtimeError::InvalidArgument(format!(
            "ttl_secs {ttl} out of bounds ({MIN_TOKEN_TTL_SECS}..={MAX_TOKEN_TTL_SECS})"
        )));
    }
    Ok(ttl)
}

fn validate_role_allowed_sources(
    role: RealtimeJoinRole,
    allowed_sources: &[crate::contract::RealtimePublishSource],
) -> Result<()> {
    if !allowed_sources.is_empty()
        && matches!(
            role,
            RealtimeJoinRole::Viewer | RealtimeJoinRole::Controller
        )
    {
        return Err(RealtimeError::InvalidArgument(format!(
            "allowed_sources cannot be specified for non-publishing role '{role}'"
        )));
    }
    Ok(())
}

fn decode_args<T: DeserializeOwned>(action: &str, payload: Value) -> Result<T> {
    let normalized = if payload.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        payload
    };
    serde_json::from_value(normalized).map_err(|err| {
        RealtimeError::InvalidArgument(format!(
            "invalid payload for '{REALTIME_CONTROL_NAMESPACE}.{action}': {err}"
        ))
    })
}

fn encode_json<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|err| RealtimeError::Transport(format!("encode response failed: {err}")))
}
