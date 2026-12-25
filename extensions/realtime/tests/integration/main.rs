// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real loopback `GatewayServer` (`WS /v1/extension`, `StateStore`, `SignalBus`, `TokenStore`)
//! integration tests for `om-ext-realtime`:
//! 1. Manifest least-privilege enforcement (`extension.toml` -> zero LLM tools, zero
//!    `TimelineRead`, 19 `realtime.*` RPCs in `control.list`, 5 `realtime.*` signals in `signal.list`).
//! 2. Full typed [`RealtimeControlClient`] roundtrip over real HTTP/WS Gateway including
//!    cross-extension `ext:browser` session open, operator `Controller` join, Floor Control CAS +
//!    Room Metadata mirroring, `send_data`, `track.mute`, `dispatch.{create,list,delete}`,
//!    `participant.kick`, `session.close`, and live `WS /v1/signal` custom broadcast receipt.
//! 3. Real `token.rotate(grace_secs = 0)` (graceful -> zero eviction) vs real `token.revoke`
//!    (emergency -> automatic `Signal::TokenRevoked` floor release + SFU `remove_participant`).
//! 4. Live Docker `livekit/livekit-server` E2E (`live_livekit` module, enabled via
//!    `OMACHINE_REALTIME_LIVE_TEST=1`).

#![allow(clippy::too_many_lines)]

mod live_livekit;

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_realtime::provider::{
    CreateRoomSpec, MintTokenSpec, MintedToken, ParticipantUpdateSpec, ProviderFactory,
    ProviderProbeResult, ProviderRoomInfo, RealtimeProvider,
};
use om_ext_realtime::{
    GatewaySignalSink, GatewayStateBackend, REALTIME_CONTROL_NAMESPACE, RealtimeControlClient as _,
    RealtimeControlHandle, RealtimeDataDelivery, RealtimeDispatchCreateRequest,
    RealtimeDispatchDeleteRequest, RealtimeDispatchListRequest, RealtimeDispatchSummary,
    RealtimeError, RealtimeFloorAcquireRequest, RealtimeFloorReleaseRequest,
    RealtimeFloorRenewRequest, RealtimeFloorState, RealtimeJoinRole, RealtimeLiveParticipant,
    RealtimeLiveTrack, RealtimeManager, RealtimeManagerInit, RealtimeParticipantKickRequest,
    RealtimeProviderKind, RealtimeRuntimeConfig, RealtimeSessionCloseRequest,
    RealtimeSessionGetRequest, RealtimeSessionJoinRequest, RealtimeSessionKind,
    RealtimeSessionLeaveRequest, RealtimeSessionListRequest, RealtimeSessionOpenRequest,
    RealtimeSessionRefreshTokenRequest, RealtimeSessionSendDataRequest, RealtimeSessionStatus,
    RealtimeSessionUpdateRequest, RealtimeSignalSink, RealtimeStateBackend,
    RealtimeTrackMuteRequest, Result as RealtimeResult, RevocationRetryPolicy,
    SIGNAL_FLOOR_CHANGED, SIGNAL_PARTICIPANT_EVICTED, SIGNAL_SESSION_CLOSED, SIGNAL_SESSION_OPENED,
    SIGNAL_SESSION_UPDATED, SystemRealtimeClock, TOPIC_CONTROL_RELIABLE,
};
use proto::event::{AssistantTurn, Part, Source};
use proto::permissions::{CreateTokenRequest, ExtensionPermissions, RotateTokenRequest};
use proto::signal::{Signal, SignalFilter, SignalTopic, TokenRevocationReason};
use proto::wire::SignalServerFrame;
use proto::{ExtensionId, ExtensionManifest, PlaneAccess, SourceId};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use serde_json::json;
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn Error>>;

struct StubOracle;

#[async_trait]
impl Oracle for StubOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("mock/stub")]
    }

    async fn infer(
        &self,
        _req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("ok")],
                calls: Vec::new(),
                reasoning: Vec::new(),
            },
            usage: Usage {
                model: "mock/stub".to_owned(),
                vendor: "mock".to_owned(),
                input_tokens: 1,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RecordedEviction {
    pub(crate) room: String,
    pub(crate) identity: String,
    pub(crate) revoke_token_ts_ms: Option<i64>,
}

pub(crate) struct RecordingMockProvider {
    cluster_fp: String,
    server_url: String,
    api_url: String,
    rooms: RwLock<HashMap<String, ProviderRoomInfo>>,
    dispatches: RwLock<HashMap<String, Vec<RealtimeDispatchSummary>>>,
    pub(crate) evictions: Mutex<Vec<RecordedEviction>>,
    pub(crate) eviction_notify: Notify,
    pub(crate) sent_packets: Mutex<Vec<(String, Vec<u8>)>>,
}

impl RecordingMockProvider {
    fn new(cfg: &RealtimeRuntimeConfig) -> Self {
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
            dispatches: RwLock::new(HashMap::new()),
            evictions: Mutex::new(Vec::new()),
            eviction_notify: Notify::new(),
            sent_packets: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl RealtimeProvider for RecordingMockProvider {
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

    async fn probe(&self, _cancel: &CancelToken) -> RealtimeResult<ProviderProbeResult> {
        let live_rooms = self
            .rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        Ok(ProviderProbeResult {
            live_rooms,
            latency_ms: 3,
            clock_skew_ms: Some(15),
        })
    }

    async fn create_room(
        &self,
        spec: &CreateRoomSpec,
        _cancel: &CancelToken,
    ) -> RealtimeResult<ProviderRoomInfo> {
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
    ) -> RealtimeResult<Vec<ProviderRoomInfo>> {
        let guard = self
            .rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if names.is_empty() {
            return Ok(guard.values().cloned().collect());
        }
        Ok(names.iter().filter_map(|n| guard.get(n).cloned()).collect())
    }

    async fn delete_room(&self, room: &str, _cancel: &CancelToken) -> RealtimeResult<()> {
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
    ) -> RealtimeResult<()> {
        let mut guard = self
            .rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(r) = guard.get_mut(room) {
            metadata.clone_into(&mut r.metadata);
            Ok(())
        } else {
            Err(RealtimeError::NotFound(format!("room '{room}' not found")))
        }
    }

    async fn list_participants(
        &self,
        _room: &str,
        _cancel: &CancelToken,
    ) -> RealtimeResult<Vec<RealtimeLiveParticipant>> {
        Ok(Vec::new())
    }

    async fn update_participant(
        &self,
        _room: &str,
        _identity: &str,
        _update: &ParticipantUpdateSpec,
        _cancel: &CancelToken,
    ) -> RealtimeResult<()> {
        Ok(())
    }

    async fn remove_participant(
        &self,
        room: &str,
        identity: &str,
        revoke_token_ts_ms: Option<i64>,
        _cancel: &CancelToken,
    ) -> RealtimeResult<()> {
        self.evictions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedEviction {
                room: room.to_owned(),
                identity: identity.to_owned(),
                revoke_token_ts_ms,
            });
        self.eviction_notify.notify_one();
        Ok(())
    }

    async fn mute_published_track(
        &self,
        _room: &str,
        _identity: &str,
        track_sid: &str,
        muted: bool,
        _cancel: &CancelToken,
    ) -> RealtimeResult<RealtimeLiveTrack> {
        Ok(RealtimeLiveTrack {
            sid: track_sid.to_owned(),
            name: "screen".to_owned(),
            kind: "video".to_owned(),
            source: "screen_share".to_owned(),
            mime_type: Some("video/h264".to_owned()),
            muted,
            width: Some(1280),
            height: Some(720),
            simulcast: true,
        })
    }

    async fn send_data(
        &self,
        room: &str,
        data: Vec<u8>,
        _delivery: RealtimeDataDelivery,
        _topic: Option<String>,
        _destinations: Vec<String>,
        _cancel: &CancelToken,
    ) -> RealtimeResult<()> {
        self.sent_packets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((room.to_owned(), data));
        Ok(())
    }

    async fn create_dispatch(
        &self,
        room: &str,
        agent_name: &str,
        metadata: Option<&str>,
        _cancel: &CancelToken,
    ) -> RealtimeResult<RealtimeDispatchSummary> {
        let mut guard = self
            .dispatches
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = guard.entry(room.to_owned()).or_default();
        let item = RealtimeDispatchSummary {
            dispatch_id: format!("AD_{}", list.len() + 1),
            agent_name: agent_name.to_owned(),
            room: room.to_owned(),
            metadata: metadata.unwrap_or_default().to_owned(),
        };
        list.push(item.clone());
        Ok(item)
    }

    async fn list_dispatches(
        &self,
        room: &str,
        _cancel: &CancelToken,
    ) -> RealtimeResult<Vec<RealtimeDispatchSummary>> {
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
    ) -> RealtimeResult<RealtimeDispatchSummary> {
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

    fn mint_join_token(&self, spec: &MintTokenSpec, now_ms: i64) -> RealtimeResult<MintedToken> {
        let ttl_ms = i64::try_from(spec.ttl_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        Ok(MintedToken {
            token: format!("mock_jwt_{}_{}", spec.room, spec.participant_identity),
            expires_at_ms: now_ms.saturating_add(ttl_ms),
        })
    }
}

struct TrackedRealtimeHandler {
    inner: Arc<RealtimeManager>,
    handled_revocations: Arc<Mutex<Vec<(String, TokenRevocationReason)>>>,
    revocation_notify: Arc<Notify>,
}

#[async_trait]
impl sdk::ExtensionHandler for TrackedRealtimeHandler {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.inner.on_registered(epoch, reconnected).await;
    }

    async fn on_disconnected(&self, will_retry: bool) {
        self.inner.on_disconnected(will_retry).await;
    }

    async fn on_config_changed(&self, config: Arc<proto::ExtensionConfigSnapshot>) {
        self.inner.on_config_changed(config).await;
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: serde_json::Value,
        ctx: sdk::ExtensionCallContext,
    ) -> Result<proto::CapabilityOutput, sdk::ExtensionHandlerError> {
        self.inner.invoke_capability(group, name, args, ctx).await
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: proto::hook::HookInput,
        ctx: sdk::ExtensionCallContext,
    ) -> Result<proto::hook::HookOutput, sdk::ExtensionHandlerError> {
        self.inner.invoke_hook(hook_id, input, ctx).await
    }

    async fn on_signal(&self, signal: Signal, ctx: sdk::ExtensionSignalContext) {
        let tracked = match &signal {
            Signal::TokenRevoked {
                token_id, reason, ..
            } => Some((token_id.clone(), *reason)),
            _ => None,
        };
        self.inner.on_signal(signal, ctx).await;
        if let Some(entry) = tracked {
            self.handled_revocations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(entry);
            self.revocation_notify.notify_waiters();
        }
    }

    async fn on_signal_lagged(&self, channel: proto::signal::SignalChannel, skipped: u64) {
        self.inner.on_signal_lagged(channel, skipped).await;
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: serde_json::Value,
        ctx: sdk::ExtensionCallContext,
    ) -> Result<serde_json::Value, sdk::ExtensionHandlerError> {
        self.inner
            .invoke_control(namespace, action, payload, ctx)
            .await
    }
}

pub(crate) struct RealtimeGatewayHarness {
    pub(crate) kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    pub(crate) endpoint: String,
    pub(crate) admin: OMachineClient,
    pub(crate) ext_omachine: OMachineClient,
    pub(crate) browser_ext: OMachineClient,
    pub(crate) manager: Arc<RealtimeManager>,
    pub(crate) mock_provider: Option<Arc<RecordingMockProvider>>,
    handled_revocations: Arc<Mutex<Vec<(String, TokenRevocationReason)>>>,
    revocation_notify: Arc<Notify>,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl RealtimeGatewayHarness {
    async fn start_with_mock() -> Result<Self, Box<dyn Error>> {
        let cfg = RealtimeRuntimeConfig {
            provider: RealtimeProviderKind::Livekit,
            server_url: Some("wss://mock-lk.example.com".to_owned()),
            api_url: None,
            api_key: Some("API_MOCK".to_owned()),
            api_secret: Some(Zeroizing::new(
                "mock_secret_32_bytes_minimum_val".to_owned(),
            )),
            ..RealtimeRuntimeConfig::default()
        };
        let mock = Arc::new(RecordingMockProvider::new(&cfg));
        let mock_clone = Arc::clone(&mock);
        let factory: ProviderFactory =
            Arc::new(move |_| Ok(Arc::clone(&mock_clone) as Arc<dyn RealtimeProvider>));
        Self::start_inner(cfg, factory, Some(mock)).await
    }

    pub(crate) async fn start_with_real_provider(
        cfg: RealtimeRuntimeConfig,
    ) -> Result<Self, Box<dyn Error>> {
        Self::start_inner(
            cfg,
            om_ext_realtime::provider::default_provider_factory(),
            None,
        )
        .await
    }

    async fn start_inner(
        fallback_config: RealtimeRuntimeConfig,
        provider_factory: ProviderFactory,
        mock_provider: Option<Arc<RecordingMockProvider>>,
    ) -> Result<Self, Box<dyn Error>> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_id = manifest.default_extension_id()?;
        let ext_perms = manifest.bind_permissions(&ext_id)?;
        let ext_source = ext_id.source_id();

        let bundle = StorageBundle::in_memory();
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            bundle.into_kernel_deps(Arc::new(StubOracle)),
        ));
        let _ = kernel
            .gateway()
            .init_ephemeral_identity(Some("Realtime E2E".to_owned()), None, Vec::new())
            .await?;

        let admin_token = "tok_admin_rt_e2e";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let ext_token = "tok_ext_rt_e2e";
        kernel.gateway().set_memory_token(
            ext_token,
            TokenPolicy {
                source_id: ext_source.clone(),
                label: Some("realtime-extension".to_owned()),
                planes: PlaneAccess {
                    data: false,
                    control: true,
                    extension: true,
                },
                extension: Some(ext_perms),
            },
        )?;

        // Peer extension `ext:browser` authorized to invoke `realtime.*` Control Plane RPCs.
        let browser_id = ExtensionId::new("browser")?;
        let browser_perms = ExtensionPermissions {
            extension_id: browser_id.clone(),
            upcalls: std::collections::BTreeSet::new(),
            syscalls: std::collections::BTreeSet::new(),
            hook_points: std::collections::BTreeSet::new(),
            control_provide: std::collections::BTreeSet::new(),
            control_call: std::collections::BTreeSet::from(["realtime.*".to_owned()]),
            control_call_interfaces: std::collections::BTreeSet::new(),
            signal_emit: std::collections::BTreeSet::new(),
            inference_models: std::collections::BTreeSet::new(),
        };
        let browser_token = "tok_ext_browser_e2e";
        kernel.gateway().set_memory_token(
            browser_token,
            TokenPolicy {
                source_id: browser_id.source_id(),
                label: Some("browser-extension".to_owned()),
                planes: PlaneAccess {
                    data: false,
                    control: true,
                    extension: true,
                },
                extension: Some(browser_perms),
            },
        )?;

        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move {
            let _ = kernel_runner.run().await;
        });

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let server_handle = server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

        let admin = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;
        let ext_omachine = OMachineClient::new(ClientConfig::new(&endpoint, ext_token))?;
        let browser_ext = OMachineClient::new(ClientConfig::new(&endpoint, browser_token))?;

        let manager = Arc::new(RealtimeManager::new(RealtimeManagerInit {
            state: Arc::new(GatewayStateBackend::new(ext_omachine.clone()))
                as Arc<dyn RealtimeStateBackend>,
            omachine: Some(ext_omachine.clone()),
            machine_id: None,
            provider_factory,
            clock: Arc::new(SystemRealtimeClock),
            signal_sink: Arc::new(GatewaySignalSink::new(ext_omachine.clone()))
                as Arc<dyn RealtimeSignalSink>,
            fallback_config,
            revocation_retry_policy: RevocationRetryPolicy {
                backoffs: vec![Duration::from_millis(10), Duration::from_millis(20)],
            },
        }));

        let registration =
            RealtimeManager::registration(Source::new(ext_source.clone(), "extension"));
        let ext_client = ExtensionClient::connect(ext_omachine.clone(), registration);
        let ext_shutdown = CancelToken::new();
        let shutdown_bg = ext_shutdown.clone();
        let handled_revocations = Arc::new(Mutex::new(Vec::new()));
        let revocation_notify = Arc::new(Notify::new());
        let tracked = Arc::new(TrackedRealtimeHandler {
            inner: Arc::clone(&manager),
            handled_revocations: Arc::clone(&handled_revocations),
            revocation_notify: Arc::clone(&revocation_notify),
        });
        let ext_task = tokio::spawn(async move {
            ext_client.run(tracked, shutdown_bg).await;
        });

        let reg_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < reg_deadline {
            if kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some(),
            "oms-ext-realtime failed to register with loopback GatewayServer"
        );

        Ok(Self {
            kernel,
            kernel_task,
            endpoint,
            admin,
            ext_omachine,
            browser_ext,
            manager,
            mock_provider,
            handled_revocations,
            revocation_notify,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    async fn wait_revocation_handled(
        &self,
        token_id: &str,
        reason: TokenRevocationReason,
    ) -> TestResult {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let notified = self.revocation_notify.notified();
                if self
                    .handled_revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .any(|(id, r)| id == token_id && *r == reason)
                {
                    return;
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| {
            format!(
                "timed out waiting for oms-ext-realtime to process TokenRevoked({reason:?}) for '{token_id}'"
            )
        })?;
        Ok(())
    }

    pub(crate) async fn shutdown(self) {
        self.ext_shutdown.cancel();
        let _ = self.ext_task.await;
        self.manager.shutdown().await;
        self.server.shutdown();
        let _ = self.server_task.await;
        self.kernel.shutdown();
        let _ = self.kernel_task.await;
    }
}

#[tokio::test]
async fn gateway_manifest_least_privilege_and_full_19_rpc_signal_roundtrip() -> TestResult {
    let h = RealtimeGatewayHarness::start_with_mock().await?;

    // 1. Verify least-privilege manifest enforcement: `ext:realtime` has ZERO `TimelineRead`!
    let forbidden_timeline = h
        .ext_omachine
        .control_ok("timeline.events", json!({ "limit": 5 }))
        .await;
    assert!(
        forbidden_timeline.is_err(),
        "realtime extension must be denied timeline.events (zero TimelineRead)"
    );

    // 2. Verify `control.list` exposes `realtime` namespace with all 19 actions, and `signal.list`
    //    exposes all 5 `realtime.*` custom signals.
    let control_list = h.admin.control_ok("control.list", json!({})).await?;
    let services = control_list["services"]
        .as_array()
        .ok_or("services array missing")?;
    let rt_svc = services
        .iter()
        .find(|s| s["namespace"] == REALTIME_CONTROL_NAMESPACE)
        .ok_or("realtime control namespace missing")?;
    assert_eq!(
        rt_svc["actions"]
            .as_array()
            .ok_or("actions array missing")?
            .len(),
        19
    );

    let signal_list = h.admin.signals().list().await?;
    for expected in [
        SIGNAL_SESSION_OPENED,
        SIGNAL_SESSION_UPDATED,
        SIGNAL_SESSION_CLOSED,
        SIGNAL_FLOOR_CHANGED,
        SIGNAL_PARTICIPANT_EVICTED,
    ] {
        assert!(
            signal_list.iter().any(|s| s.name == expected),
            "missing declared signal '{expected}' in signal.list"
        );
    }

    // 3. Subscribe on real `WS /v1/signal` for `realtime.*` custom broadcasts.
    let mut sig_sub = h
        .admin
        .connect_signals(SignalFilter::custom(["realtime.*"]))
        .await?;

    // 4. `realtime.status` and `realtime.test_config`.
    let status = h.admin.realtime_status().await?;
    assert!(status.configured);
    assert!(status.machine_id.is_some());
    let probe = h.admin.realtime_test_config().await?;
    assert!(probe.ok);

    // 5. Cross-extension `ext:browser` opens a Browser Live View session (`AgentOwned` default floor).
    let opened = h
        .browser_ext
        .realtime_session_open(&RealtimeSessionOpenRequest {
            kind: RealtimeSessionKind::Browser,
            title: Some("Stripe Checkout".to_owned()),
            resource_key: Some("tab:99".to_owned()),
            initial_floor: Some(RealtimeFloorState::AgentOwned),
            ..Default::default()
        })
        .await?;
    assert!(!opened.reused);
    assert_eq!(opened.session.owner_source_id.as_str(), "ext:browser");
    let sid = opened.session.session_id.clone();

    // 6. Operator joins as `Controller`, refreshes token, acquires/renews/releases Floor Control.
    let offer = h
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest {
            session_id: sid.clone(),
            role: RealtimeJoinRole::Controller,
            display_name: Some("Admin Desktop".to_owned()),
            allowed_sources: Vec::new(),
            ttl_secs: Some(90),
            attributes: BTreeMap::new(),
            hidden: false,
        })
        .await?;
    let refreshed = h
        .admin
        .realtime_session_refresh_token(&RealtimeSessionRefreshTokenRequest {
            session_id: sid.clone(),
            participant_identity: offer.participant_identity.clone(),
            ttl_secs: Some(60),
        })
        .await?;
    assert_eq!(refreshed.participant_identity, offer.participant_identity);

    let acquired = h
        .admin
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: sid.clone(),
            participant_identity: offer.participant_identity.clone(),
            lease_secs: Some(60),
            force: false,
        })
        .await?;
    assert_eq!(acquired.floor.state, RealtimeFloorState::HumanOwned);
    assert_eq!(acquired.floor.lease_epoch, 2);

    let renewed = h
        .admin
        .realtime_floor_renew(&RealtimeFloorRenewRequest {
            session_id: sid.clone(),
            lease_epoch: 2,
            lease_secs: Some(120),
        })
        .await?;
    assert_eq!(renewed.floor.lease_epoch, 2);

    let released = h
        .admin
        .realtime_floor_release(&RealtimeFloorReleaseRequest {
            session_id: sid.clone(),
            lease_epoch: Some(2),
        })
        .await?;
    assert_eq!(released.floor.state, RealtimeFloorState::AgentOwned);
    assert_eq!(released.floor.lease_epoch, 3);

    // 7. `session.list`, `session.get(include_live)`, `session.update`, `session.send_data`,
    //    `track.mute`, `dispatch.{create,list,delete}`, `participant.kick`, `session.close`.
    let listed = RealtimeControlHandle::new(&h.admin, REALTIME_CONTROL_NAMESPACE)?
        .session_list(&RealtimeSessionListRequest {
            kind: Some(RealtimeSessionKind::Browser),
            limit: Some(10),
            ..Default::default()
        })
        .await?;
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.total, 1);
    assert!(!listed.has_more);

    let got = h
        .admin
        .realtime_session_get(&RealtimeSessionGetRequest {
            session_id: sid.clone(),
            include_live: true,
        })
        .await?;
    assert!(got.live_participants.is_some());

    let updated = h
        .browser_ext
        .realtime_session_update(&RealtimeSessionUpdateRequest {
            session_id: sid.clone(),
            title: Some("Stripe 3DS".to_owned()),
            tracks: None,
            metadata: Some(json!({ "step": "3ds" })),
        })
        .await?;
    assert_eq!(updated.session.title.as_deref(), Some("Stripe 3DS"));

    let sent = h
        .admin
        .realtime_session_send_data(&RealtimeSessionSendDataRequest {
            session_id: sid.clone(),
            delivery: RealtimeDataDelivery::Reliable,
            topic: TOPIC_CONTROL_RELIABLE.to_owned(),
            payload: json!({ "kind": "hud.banner", "text": "Taking over" }),
            destination_identities: Vec::new(),
        })
        .await?;
    assert!(sent.bytes_sent > 0);

    let muted = h
        .admin
        .realtime_track_mute(&RealtimeTrackMuteRequest {
            session_id: sid.clone(),
            participant_identity: offer.participant_identity.clone(),
            track_sid: "TR_screen_1".to_owned(),
            muted: true,
        })
        .await?;
    assert!(muted.track.muted);

    let disp = h
        .admin
        .realtime_dispatch_create(&RealtimeDispatchCreateRequest {
            session_id: sid.clone(),
            agent_name: "helper-agent".to_owned(),
            metadata: Some("{}".to_owned()),
        })
        .await?;
    let disp_list = h
        .admin
        .realtime_dispatch_list(&RealtimeDispatchListRequest {
            session_id: sid.clone(),
        })
        .await?;
    assert_eq!(disp_list.dispatches.len(), 1);
    let _ = h
        .admin
        .realtime_dispatch_delete(&RealtimeDispatchDeleteRequest {
            session_id: sid.clone(),
            dispatch_id: disp.dispatch.dispatch_id,
        })
        .await?;

    // Join a second window and verify graceful `realtime.session.leave` (no kick / no revoke).
    let second_offer = h
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest::new(
            &sid,
            RealtimeJoinRole::Viewer,
        ))
        .await?;
    assert_eq!(second_offer.kind, RealtimeSessionKind::Browser);
    assert!(!second_offer.permissions.can_publish);
    let left = h
        .admin
        .realtime_session_leave(&RealtimeSessionLeaveRequest {
            session_id: sid.clone(),
            participant_identity: second_offer.participant_identity,
        })
        .await?;
    assert!(left.left_now);
    assert!(!left.session_closed);

    let kicked = h
        .admin
        .realtime_participant_kick(&RealtimeParticipantKickRequest {
            session_id: sid.clone(),
            participant_identity: Some(offer.participant_identity.clone()),
            source_id: None,
            reason: Some("done".to_owned()),
        })
        .await?;
    assert_eq!(kicked.evicted_identities, vec![offer.participant_identity]);

    let closed = h
        .browser_ext
        .realtime_session_close(&RealtimeSessionCloseRequest {
            session_id: sid,
            reason: Some("checkout_done".to_owned()),
        })
        .await?;
    assert!(closed.closed_now);
    assert_eq!(closed.session.status, RealtimeSessionStatus::Closed);

    // 8. Verify all 5 custom signals arrived over live `WS /v1/signal`.
    let expected_signals = [
        SIGNAL_SESSION_OPENED,
        SIGNAL_SESSION_UPDATED,
        SIGNAL_FLOOR_CHANGED,
        SIGNAL_PARTICIPANT_EVICTED,
        SIGNAL_SESSION_CLOSED,
    ];
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !expected_signals
        .iter()
        .all(|exp| seen.iter().any(|name| name == exp))
    {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, sig_sub.recv()).await {
            Ok(Some(Ok(SignalServerFrame::Signal {
                signal: Signal::Custom(custom),
            }))) => {
                seen.push(custom.name);
            }
            Ok(None) | Err(_) => break,
            Ok(Some(_)) => {}
        }
    }
    assert!(
        seen.iter().any(|n| n == SIGNAL_SESSION_OPENED),
        "seen: {seen:?}"
    );
    assert!(
        seen.iter().any(|n| n == SIGNAL_SESSION_UPDATED),
        "seen: {seen:?}"
    );
    assert!(
        seen.iter().any(|n| n == SIGNAL_FLOOR_CHANGED),
        "seen: {seen:?}"
    );
    assert!(
        seen.iter().any(|n| n == SIGNAL_PARTICIPANT_EVICTED),
        "seen: {seen:?}"
    );
    assert!(
        seen.iter().any(|n| n == SIGNAL_SESSION_CLOSED),
        "seen: {seen:?}"
    );

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn real_token_rotate_preserves_session_while_token_revoke_evicts_automatically() -> TestResult
{
    let h = RealtimeGatewayHarness::start_with_mock().await?;
    let mock = h
        .mock_provider
        .as_ref()
        .ok_or("mock provider missing")?
        .clone();

    // 1. Mint a persisted bearer token for `cli:phone` via real `token.create`.
    let phone_source = SourceId::new("cli:phone")?;
    let created = h
        .admin
        .tokens()
        .create(&CreateTokenRequest {
            source_id: phone_source.clone(),
            planes: PlaneAccess::full(),
            label: Some("Test Phone".to_owned()),
            ttl_secs: None,
            extension: None,
        })
        .await?;
    let phone_client = OMachineClient::new(ClientConfig::new(&h.endpoint, &created.token))?;

    // 2. Open a session and have `cli:phone` join in 2 windows and acquire Floor Control.
    let opened = h
        .browser_ext
        .realtime_session_open(&RealtimeSessionOpenRequest {
            kind: RealtimeSessionKind::Browser,
            initial_floor: Some(RealtimeFloorState::AgentOwned),
            ..Default::default()
        })
        .await?;
    let sid = opened.session.session_id.clone();

    let w1 = phone_client
        .realtime_session_join(&RealtimeSessionJoinRequest {
            session_id: sid.clone(),
            role: RealtimeJoinRole::Controller,
            display_name: Some("Phone Window 1".to_owned()),
            allowed_sources: Vec::new(),
            ttl_secs: None,
            attributes: BTreeMap::new(),
            hidden: false,
        })
        .await?;
    let w2 = phone_client
        .realtime_session_join(&RealtimeSessionJoinRequest {
            session_id: sid.clone(),
            role: RealtimeJoinRole::Viewer,
            display_name: Some("Phone Window 2".to_owned()),
            allowed_sources: Vec::new(),
            ttl_secs: None,
            attributes: BTreeMap::new(),
            hidden: false,
        })
        .await?;

    let _ = phone_client
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: sid.clone(),
            participant_identity: w1.participant_identity.clone(),
            lease_secs: Some(120),
            force: false,
        })
        .await?;

    // 3. Rotate `cli:phone`'s token via real `token.rotate(grace_secs = 0)` -> emits
    //    `Signal::TokenRevoked { reason: Rotated, has_other_active_tokens: true }`.
    //    `oms-ext-realtime` MUST NOT evict the live WebRTC joins!
    let mut auth_sub = h
        .admin
        .connect_signals(SignalFilter::topics([SignalTopic::Auth]))
        .await?;
    let rotated = h
        .admin
        .tokens()
        .rotate(&RotateTokenRequest {
            id: Some(created.summary.id.clone()),
            ttl_secs: None,
            grace_secs: Some(0),
        })
        .await?;
    let auth_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_rotated_signal = false;
    while !saw_rotated_signal {
        let Some(remaining) = auth_deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, auth_sub.recv()).await {
            Ok(Some(Ok(SignalServerFrame::Signal {
                signal:
                    Signal::TokenRevoked {
                        token_id,
                        reason: TokenRevocationReason::Rotated,
                        has_other_active_tokens: true,
                        ..
                    },
            }))) if token_id == created.summary.id => {
                saw_rotated_signal = true;
            }
            Ok(None) | Err(_) => break,
            Ok(Some(_)) => {}
        }
    }
    assert!(
        saw_rotated_signal,
        "expected Signal::TokenRevoked(Rotated, has_other_active_tokens=true) on SignalTopic::Auth"
    );
    // Fence on oms-ext-realtime finishing on_signal(TokenRevoked(Rotated)) before checking
    // that no live participant eviction occurred.
    h.wait_revocation_handled(&created.summary.id, TokenRevocationReason::Rotated)
        .await?;
    let after_rotate = h
        .admin
        .realtime_session_get(&RealtimeSessionGetRequest {
            session_id: sid.clone(),
            include_live: false,
        })
        .await?;
    assert_eq!(
        after_rotate.session.floor.state,
        RealtimeFloorState::HumanOwned
    );
    assert!(
        mock.evictions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty(),
        "graceful token.rotate must NOT evict live participants"
    );

    // 4. Now revoke the active token via real `token.revoke` -> emits
    //    `Signal::TokenRevoked { reason: Revoked }` -> automatic floor release + eviction of BOTH windows!
    let revoked = h.admin.tokens().revoke(&rotated.summary.id).await?;
    assert!(revoked);

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if mock
                .evictions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                >= 2
            {
                break;
            }
            mock.eviction_notify.notified().await;
        }
    })
    .await
    .map_err(|_| "expected both windows to be evicted within 5s")?;

    let evictions = mock
        .evictions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        evictions.len(),
        2,
        "expected both windows evicted: {evictions:?}"
    );
    assert!(
        evictions
            .iter()
            .all(|e| e.room == opened.session.room && e.revoke_token_ts_ms.is_some_and(|ts| ts > 0))
    );
    assert!(
        evictions
            .iter()
            .any(|e| e.identity == w1.participant_identity)
    );
    assert!(
        evictions
            .iter()
            .any(|e| e.identity == w2.participant_identity)
    );

    // Floor must have automatically reverted to `AgentOwned`.
    let after = h
        .admin
        .realtime_session_get(&RealtimeSessionGetRequest {
            session_id: sid,
            include_live: false,
        })
        .await?;
    assert_eq!(after.session.floor.state, RealtimeFloorState::AgentOwned);

    h.shutdown().await;
    Ok(())
}

/// Verifies that a sibling extension invoking `ctx.realtime_*` directly on `ExtensionCallContext`
/// (and via `RealtimeControlHandle::new(&ctx, ...)`) routes cleanly across `oms` with automatic
/// `parent_call_id` causal propagation and least-privilege `ext:<id>` ownership.
#[tokio::test]
async fn sibling_extension_call_context_invokes_realtime_with_causal_propagation() -> TestResult {
    struct SiblingHelperExt {
        registered: Arc<Notify>,
    }

    #[async_trait]
    impl sdk::ExtensionHandler for SiblingHelperExt {
        async fn on_registered(&self, _epoch: u64, _reconnected: bool) {
            self.registered.notify_one();
        }

        async fn invoke_control(
            &self,
            _namespace: &str,
            action: &str,
            _payload: proto::Value,
            ctx: sdk::ExtensionCallContext,
        ) -> std::result::Result<proto::Value, sdk::ExtensionHandlerError> {
            if action != "open_and_leave" {
                return Err(sdk::ExtensionHandlerError::not_found("unknown action"));
            }
            let opened = ctx
                .realtime_session_open(
                    &RealtimeSessionOpenRequest::new(RealtimeSessionKind::Device)
                        .with_title("Sibling Causal Hop")
                        .with_resource_key("screen:main")
                        .with_close_when_owner_leaves(true),
                )
                .await
                .map_err(|err| sdk::ExtensionHandlerError::internal(err.to_string()))?;
            let offer = opened
                .join_offer
                .ok_or_else(|| sdk::ExtensionHandlerError::internal("missing join offer"))?;
            let handle = RealtimeControlHandle::new(&ctx, REALTIME_CONTROL_NAMESPACE)
                .map_err(|err| sdk::ExtensionHandlerError::invalid_argument(err.to_string()))?;
            let left = handle
                .session_leave(&RealtimeSessionLeaveRequest {
                    session_id: opened.session.session_id.clone(),
                    participant_identity: offer.participant_identity,
                })
                .await
                .map_err(|err| sdk::ExtensionHandlerError::internal(err.to_string()))?;
            Ok(json!({
                "session_id": opened.session.session_id,
                "owner": opened.session.owner_source_id,
                "left_now": left.left_now,
                "session_closed": left.session_closed,
            }))
        }
    }

    let h = RealtimeGatewayHarness::start_with_mock().await?;

    let helper_id = ExtensionId::new("helper")?;
    let mut perms = ExtensionPermissions::minimal(helper_id.clone());
    perms.upcalls.insert(proto::UpcallKind::Control);
    perms.control_provide.insert("helper".to_owned());
    perms.control_call.insert("realtime.*".to_owned());
    let helper_token = "tok_ext_helper_causal";
    h.kernel
        .gateway()
        .set_memory_token(helper_token, TokenPolicy::extension(perms))?;
    let helper_omachine = OMachineClient::new(ClientConfig::new(&h.endpoint, helper_token))?;
    let helper_reg =
        proto::wire::ExtensionRegistration::new(Source::new(helper_id.source_id(), "extension"))
            .with_control_services(vec![proto::ControlServiceSpec::new("helper").with_actions(
                vec![proto::ControlActionSpec::new(
                    "open_and_leave",
                    "Open a realtime session via ExtensionCallContext and leave cleanly",
                )],
            )]);
    let helper_registered = Arc::new(Notify::new());
    let helper_handler = Arc::new(SiblingHelperExt {
        registered: Arc::clone(&helper_registered),
    });
    let helper_client = ExtensionClient::connect(helper_omachine, helper_reg);
    let helper_shutdown = CancelToken::new();
    let helper_shutdown_bg = helper_shutdown.clone();
    let helper_task = tokio::spawn(async move {
        helper_client.run(helper_handler, helper_shutdown_bg).await;
    });
    tokio::time::timeout(Duration::from_secs(5), helper_registered.notified())
        .await
        .map_err(|_| "helper extension failed to register within 5s")?;

    let res = h
        .admin
        .control_ok("helper.open_and_leave", json!({}))
        .await?;
    assert_eq!(res["owner"], "ext:helper");
    assert_eq!(res["left_now"], true);
    assert_eq!(res["session_closed"], true);

    let sid = res["session_id"].as_str().ok_or("missing session_id")?;
    let got = h
        .admin
        .realtime_session_get(&RealtimeSessionGetRequest {
            session_id: sid.to_owned(),
            include_live: false,
        })
        .await?;
    assert_eq!(got.session.status, RealtimeSessionStatus::Closed);

    helper_shutdown.cancel();
    let _ = helper_task.await;
    h.shutdown().await;
    Ok(())
}
