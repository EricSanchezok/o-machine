// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Low-level async Rust transport client (`OMachineClient`, `DataConnection`,
//! `ResilientDataConnection`, `ExtensionConnection`, `ResilientExtensionConnection`) with
//! multi-endpoint automatic failover, cryptographic identity verification, and QR pairing —
//! zero dependency on `kernel` or high-level extension dispatch frameworks.

mod api;
mod data;
mod endpoints;
mod extension;
#[cfg(feature = "iroh-client")]
mod iroh;
mod resilient;
mod signal;
mod transport;
mod ws;

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderMap, HeaderValue, StatusCode};
use proto::identity::SignedIdentityProfile;
use proto::signal::SignalFilter;
use proto::wire::{ControlRequest, ControlResponse, ExtensionRegistration};
use proto::{BlobId, ConnectionTransport, IrohRelayMode, MachineId, Value};
use serde::{Deserialize, Serialize};

use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::{
    HEADER_MACHINE_ID, HEADER_PRESENTATION_FORMATS, HEADER_PROFILE_VERSION, PATH_CONTROL,
    PATH_HEALTHZ,
};
use endpoints::{EndpointPool, ensure_endpoint_transport_allowed};
use transport::{
    ClientTransport, HttpRequestBody, HttpRequestSpec, HttpResponseData, HttpResponseStream,
};

/// Callback invoked whenever [`OMachineClient`] verifies a newer [`SignedIdentityProfile`],
/// receiving both the intact signed profile and the client's effective transport-policy-filtered
/// endpoint list (including any retained active fallback endpoint).
pub type IdentityUpdateHook = Arc<dyn Fn(&SignedIdentityProfile, &[String]) + Send + Sync>;

const IDENTITY_SYNC_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

pub use api::{
    AgentExposure, BlobChunk, BlobDisposition, BlobInspection, BlobPresignReceipt,
    BlobPresignRequest, BlobSweepReport, BlobsApi, BotPatch, BotPolicy, BotPolicyLayer,
    BotPolicyPatch, BotSpawnRequest, BotTalkReceipt, BotTalkRequest, BotsApi,
    CapabilityGroupSummary, CapabilitySelector, CapabilitySnapshot, CatalogModelSummary,
    CatalogProviderSummary, CatalogRefreshResult, ChannelLedgerSummary, ConfigApi,
    ConfigApplyAction, ConfigCondition, ConfigEvaluation, ConfigFieldSpec, ConfigFieldType,
    ConfigReloadMode, ConfigSuggestionSource, ControlActionSpec, ControlListRequest,
    ControlListScope, ControlServiceSpec, ControlServiceSummary, CreatePairingRequest,
    CreateTokenRequest, CreatedPairingTicket, CreatedToken, DoctorCheck, DoctorReport,
    DoctorStatus, DraftProviderProbe, EventAppendReceipt, EventAppendRequest, EventAppendRole,
    EventGetRequest, EventGetResponse, EventPage, EventSearchPage, EventSearchRequest,
    ExtensionConfigPatchRequest, ExtensionConfigPatchResult, ExtensionConfigSchema,
    ExtensionConfigSnapshot, ExtensionConfigTestRequest, ExtensionConfigTestResult,
    ExtensionConfigView, ExtensionManagement, ExtensionsApi, HOST_CONTROL_NAMESPACE, HookSelector,
    HostApi, IGNORED_SKILL_ENTRIES, IdentityApi, IdentitySignRequest, IdentitySignature,
    InferenceApi, InferenceGenerateRequest, InferenceGenerateResult, InferenceTarget,
    LocalSkillFile, MOUNT_POLICY_LAYER, ModelOverride, ModelPricing, ModelSlot, ModelSnapshot,
    ORACLE_CONTROL_NAMESPACE, OracleApi, OracleProbeRequest, PairOptions, PairedClient, PairingApi,
    PolicyRule, ProbeReport, ProviderDeleteResult, ProviderDetail, ProviderOrigin,
    ProviderPutRequest, ProviderPutResult, ProviderResetResult, ProviderSummary, ReasoningEffort,
    RemoteSkillSpec, ResolvedSkillMetadata, RotateTokenRequest, RotatedToken, RouteDeleteResult,
    RoutePutRequest, RoutePutResult, RouteResetResult, RouteSummary, RouteTarget, RuntimeApi,
    RuntimeChangeKind, SecretFieldStatus, SecretsApi, SignalEmitReceipt, SignalEmitRequest,
    SignalSpec, SignalSummary, SignalsApi, SkillFile, SkillFrontmatter, SkillListResponse,
    SkillPutFile, SkillPutRequest, SkillPutTreeOutcome, SkillRecord, SkillSelector, SkillSummary,
    SkillsApi, SlotSelector, SlotsApi, StateApi, StateEntry, StateScanPage, StatusSnapshot,
    SurfaceCapabilitySummary, SurfaceSlotSummary, TelemetryApi, TimelineApi,
    TimelineCompactReceipt, TimelineCompactRequest, TimelineContextSnapshot, TimelineSubmitReceipt,
    TimelineSubmitRequest, TimelineSurfaceSnapshot, TokenRevocationReason, TokenWhoami, TokensApi,
    WireProtocol, infer_skill_name_from_path, parse_skill_frontmatter, resolve_skill_metadata,
};
pub use data::{DataConnection, DataEvent, ResilientDataConnection};
pub use extension::{
    ExtensionConnection, ExtensionEvent, ExtensionSender, ResilientExtensionConnection,
};
pub use proto::{Presentation, PresentationDocument, PresentationFormats};
pub use signal::{ResilientSignalConnection, SignalConnection, SignalStreamEvent};

/// Exponential Backoff with Full Jitter reconnection policy for resilient WebSocket clients.
// Source: "Exponential Backoff and Jitter" — https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
// Derived: Full Jitter `random_between(0, min(max_delay, initial_delay * 2^attempt))` prevents retry storms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// Base backoff delay for attempt 0 (`500ms` default).
    pub initial_delay: Duration,
    /// Upper backoff ceiling (`30s` default).
    pub max_delay: Duration,
    /// Optional cap on consecutive failed reconnect attempts (`None` retries indefinitely).
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(30),
            max_attempts: None,
        }
    }
}

impl ReconnectPolicy {
    /// Computes the Full-Jitter delay for 0-based `attempt` given `jitter_unit` in `[0.0, 1.0]`.
    pub fn compute_delay(&self, attempt: u32, jitter_unit: f64) -> Option<Duration> {
        if let Some(max) = self.max_attempts
            && attempt >= max
        {
            return None;
        }
        let exp = 1_u64.checked_shl(attempt.min(30)).unwrap_or(u64::MAX);
        let init_ms = u64::try_from(self.initial_delay.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.max_delay.as_millis()).unwrap_or(u64::MAX);
        let ceiling = init_ms.saturating_mul(exp).min(max_ms);
        let scale = quantize_unit_ten_thousandths(jitter_unit);
        let scaled = u128::from(ceiling)
            .saturating_mul(u128::from(scale))
            .saturating_add(5_000)
            / 10_000;
        let jittered_ms = u64::try_from(scaled).unwrap_or(ceiling);
        Some(Duration::from_millis(jittered_ms.min(ceiling)))
    }

    /// Computes a randomized Full-Jitter backoff delay for 0-based `attempt`.
    pub fn next_delay(&self, attempt: u32) -> Option<Duration> {
        let jitter: f64 = rand::random();
        self.compute_delay(attempt, jitter)
    }

    /// Computes the next backoff delay honoring any server-supplied `Retry-After` hint on `429`.
    pub(super) fn delay_for_error(&self, attempt: u32, err: &GatewayError) -> Option<Duration> {
        if !err.is_retryable() {
            return None;
        }
        let base = self.next_delay(attempt)?;
        if let GatewayError::RateLimited {
            retry_after_secs: Some(secs),
            ..
        } = err
        {
            Some(base.max(Duration::from_secs(*secs)))
        } else {
            Some(base)
        }
    }
}

/// Configuration for [`OMachineClient`] (with secret-redacted `Debug` formatting).
#[derive(Clone)]
pub struct ClientConfig {
    /// Ordered candidate server endpoints (`http://...`, `https://...`, `ws://...`, `wss://...`, or `iroh://...`).
    pub endpoints: Vec<String>,
    /// Optional pinned [`MachineId`] verified during endpoint probing and identity checks.
    pub expected_machine_id: Option<MachineId>,
    /// Bearer token authenticating against the gateway's `TokenStore`.
    pub token: String,
    /// Preferred WebSocket wire codec negotiated via `Sec-WebSocket-Protocol` (`Json` default).
    pub codec: CodecKind,
    /// Supported presentation formats (empty by default). Never grants additional permissions.
    pub presentation_formats: PresentationFormats,
    /// When `true`, sends the bearer token via browser-style `Sec-WebSocket-Protocol: <codec>, bearer.<token>`.
    pub auth_via_subprotocol: bool,
    /// Explicitly permits transmitting bearer tokens over non-loopback plaintext `http://`/`ws://`
    /// endpoints (`false` by default; `localhost`/`127.0.0.0/8`/`[::1]` is always allowed).
    pub allow_insecure_http: bool,
    /// Last locally persisted [`SignedIdentityProfile`] version (`0` when unknown).
    pub known_profile_version: u64,
    /// Optional callback invoked after cryptographically verifying a newer [`SignedIdentityProfile`].
    pub on_identity_updated: Option<IdentityUpdateHook>,
    /// TCP/TLS connect timeout (`15s` default).
    pub connect_timeout: Duration,
    /// HTTP RPC and header timeout (`75s` default, above the kernel's `60s`
    /// remote control deadline). For downloads this is the maximum time
    /// without body progress. A separate size-based budget bounds the transfer.
    pub request_timeout: Duration,
    /// Client-side WebSocket Ping interval (`20s` default).
    pub ping_interval: Duration,
    /// Client-side Pong silence ceiling before declaring the socket dead (`45s` default).
    pub pong_timeout: Duration,
    /// Per-frame WebSocket write timeout (`15s` default).
    pub write_timeout: Duration,
    /// Maximum encoded or decoded WebSocket frame size in bytes (`4 MiB` default).
    pub max_ws_frame_bytes: usize,
    /// Page size used by [`ResilientDataConnection`] during automatic post-reconnect `Sync` (`128` default).
    pub sync_batch_limit: u32,
    /// Self-healing reconnect backoff policy.
    pub reconnect: ReconnectPolicy,
    /// Relay configuration used when dialing `iroh://` endpoints (`IrohRelayMode::Default` by default).
    pub iroh_relay_mode: IrohRelayMode,
    /// Custom relay URLs used when `iroh_relay_mode == IrohRelayMode::Custom`.
    pub iroh_relay_urls: Vec<String>,
}

impl ClientConfig {
    fn advertise_presentations(&self, headers: &mut HeaderMap) -> Result<()> {
        if let Some(value) = self.presentation_formats.header_value() {
            let header = HeaderValue::from_str(&value).map_err(|err| {
                GatewayError::InvalidArgument(format!("invalid presentation formats: {err}"))
            })?;
            headers.insert(HEADER_PRESENTATION_FORMATS, header);
        }
        Ok(())
    }

    /// Creates a [`ClientConfig`] targeting a single endpoint URL with production defaults.
    pub fn new(endpoint: impl Into<String>, token: impl Into<String>) -> Self {
        Self::with_endpoints(vec![endpoint.into()], token)
    }

    /// Creates a [`ClientConfig`] with multiple ordered failover/racing endpoints.
    pub fn with_endpoints(endpoints: Vec<String>, token: impl Into<String>) -> Self {
        Self {
            endpoints,
            expected_machine_id: None,
            token: token.into(),
            codec: CodecKind::Json,
            presentation_formats: PresentationFormats::default(),
            auth_via_subprotocol: false,
            allow_insecure_http: false,
            known_profile_version: 0,
            on_identity_updated: None,
            connect_timeout: Duration::from_secs(15),
            request_timeout: Duration::from_secs(75),
            ping_interval: Duration::from_secs(20),
            pong_timeout: Duration::from_secs(45),
            write_timeout: Duration::from_secs(15),
            max_ws_frame_bytes: 4 * 1024 * 1024,
            sync_batch_limit: 128,
            reconnect: ReconnectPolicy::default(),
            iroh_relay_mode: IrohRelayMode::Default,
            iroh_relay_urls: Vec::new(),
        }
    }
}

impl fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientConfig")
            .field("endpoints", &self.endpoints)
            .field("expected_machine_id", &self.expected_machine_id)
            .field("token", &"[REDACTED]")
            .field("codec", &self.codec)
            .field("presentation_formats", &self.presentation_formats)
            .field("auth_via_subprotocol", &self.auth_via_subprotocol)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("known_profile_version", &self.known_profile_version)
            .field("has_identity_hook", &self.on_identity_updated.is_some())
            .field("ping_interval", &self.ping_interval)
            .field("pong_timeout", &self.pong_timeout)
            .field("reconnect", &self.reconnect)
            .field("iroh_relay_mode", &self.iroh_relay_mode)
            .field("iroh_relay_urls", &self.iroh_relay_urls)
            .finish_non_exhaustive()
    }
}

/// Minimal unauthenticated liveness snapshot returned by `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthStatus {
    /// Always `"ok"` when the gateway is alive.
    pub status: String,
    /// Optional immutable [`MachineId`] advertised by the server when identity is initialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<MachineId>,
}

/// Optional causal metadata propagated across Control Plane RPC hops (`POST /v1/control`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlCallMeta {
    /// Active parent Control RPC `call_id` for cross-extension hop, deadline, and cancel cascades.
    pub parent_call_id: Option<String>,
    /// Active causal `Signal::Custom` identifier for cross-channel `Signal -> Control -> Signal` hop tracking.
    pub parent_signal_id: Option<String>,
}

/// Receipt returned by `POST /v1/blobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobUploadReceipt {
    /// Content-addressed [`BlobId`] (`"sha256:<64-hex>"`).
    pub id: BlobId,
    /// Stored MIME type.
    pub mime: String,
    /// Optional sanitized filename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Exact uploaded byte length.
    pub size_bytes: u64,
}

/// Reusable async Rust client for O-Machine's Data, Control (RPC + Blobs), Extension, and
/// Identity/Pairing planes across CLI, desktop, local extensions, device nodes, and mobile FFI.
#[derive(Clone)]
pub struct OMachineClient {
    endpoints: Arc<EndpointPool>,
    config: Arc<ClientConfig>,
    known_profile_version: Arc<AtomicU64>,
    profile_update_lock: Arc<Mutex<()>>,
    identity_sync_lock: Arc<tokio::sync::Mutex<()>>,
    last_failed_sync: Arc<Mutex<Option<(u64, Instant)>>>,
}

impl fmt::Debug for OMachineClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OMachineClient")
            .field("active_endpoint", &self.endpoints.active_endpoint())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HttpPolicy {
    PublicRead,
    AuthenticatedIdempotent,
    BeforeSendOnly,
}

impl HttpPolicy {
    fn may_fail_over(self, err: &GatewayError, identity_error: bool) -> bool {
        match self {
            Self::BeforeSendOnly => matches!(err, GatewayError::Connect(_)),
            Self::AuthenticatedIdempotent | Self::PublicRead => {
                identity_error || err.is_retryable()
            }
        }
    }
}

impl OMachineClient {
    /// Constructs an [`OMachineClient`] with dual loopback/remote pooled HTTP clients and lazy
    /// Iroh QUIC dialer support.
    pub fn new(config: ClientConfig) -> Result<Self> {
        if config.token.trim().is_empty() {
            return Err(GatewayError::InvalidArgument(
                "ClientConfig.token must not be empty".to_owned(),
            ));
        }
        let transport = Arc::new(ClientTransport::new(
            config.connect_timeout,
            config.request_timeout,
            config.iroh_relay_mode,
            config.iroh_relay_urls.clone(),
        )?);
        let pool = EndpointPool::new_with_policy(
            &config.endpoints,
            transport,
            config.allow_insecure_http,
        )?;
        let initial_ver = config.known_profile_version;
        Ok(Self {
            endpoints: Arc::new(pool),
            config: Arc::new(config),
            known_profile_version: Arc::new(AtomicU64::new(initial_ver)),
            profile_update_lock: Arc::new(Mutex::new(())),
            identity_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_failed_sync: Arc::new(Mutex::new(None)),
        })
    }

    /// Constructs an [`OMachineClient`] using a caller-supplied `reqwest::Client`.
    pub fn with_http_client(config: ClientConfig, http: reqwest::Client) -> Result<Self> {
        if config.token.trim().is_empty() {
            return Err(GatewayError::InvalidArgument(
                "ClientConfig.token must not be empty".to_owned(),
            ));
        }
        let transport = Arc::new(ClientTransport::with_http_client(
            http,
            config.connect_timeout,
            config.request_timeout,
            config.iroh_relay_mode,
            config.iroh_relay_urls.clone(),
        ));
        let pool = EndpointPool::new_with_policy(
            &config.endpoints,
            transport,
            config.allow_insecure_http,
        )?;
        let initial_ver = config.known_profile_version;
        Ok(Self {
            endpoints: Arc::new(pool),
            config: Arc::new(config),
            known_profile_version: Arc::new(AtomicU64::new(initial_ver)),
            profile_update_lock: Arc::new(Mutex::new(())),
            identity_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_failed_sync: Arc::new(Mutex::new(None)),
        })
    }

    /// Returns the highest cryptographically verified [`SignedIdentityProfile`] version observed.
    #[inline]
    pub fn known_profile_version(&self) -> u64 {
        self.known_profile_version.load(Ordering::Acquire)
    }

    pub(super) fn record_verified_profile(&self, profile: &SignedIdentityProfile) {
        let hook_payload = {
            let _guard = self
                .profile_update_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next_ver = profile.profile.version;
            let prev = self.known_profile_version.load(Ordering::Acquire);
            if next_ver < prev {
                tracing::warn!(
                    known_version = prev,
                    received_version = next_ver,
                    "ignoring signed identity profile downgrade"
                );
                return;
            }
            let effective_endpoints = self.endpoints.apply_verified_endpoints(
                &profile.profile.endpoints,
                self.config.allow_insecure_http,
            );
            self.known_profile_version
                .store(next_ver, Ordering::Release);
            if next_ver > prev {
                *self
                    .last_failed_sync
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                Some(effective_endpoints)
            } else {
                None
            }
        };
        if let Some(effective_endpoints) = hook_payload
            && let Some(hook) = &self.config.on_identity_updated
        {
            hook(profile, &effective_endpoints);
        }
    }

    /// Single-flight cryptographic refresh triggered strictly when the server advertises a newer
    /// `x-o-machine-profile-version` header than `known_profile_version`, with a 30s per-version
    /// failure cooldown to avoid retry storms when `/v1/identity` is temporarily unreachable.
    pub(super) async fn sync_identity_if_stale(&self, advertised_version: Option<u64>) {
        let Some(ver) = advertised_version else {
            return;
        };
        if self.config.expected_machine_id.is_none()
            || ver <= self.known_profile_version.load(Ordering::Acquire)
        {
            return;
        }
        if self.is_sync_version_cooling_down(ver) {
            return;
        }
        let _guard = self.identity_sync_lock.lock().await;
        if ver <= self.known_profile_version.load(Ordering::Acquire)
            || self.is_sync_version_cooling_down(ver)
        {
            return;
        }
        if let Err(err) = self.identity().fetch(false).await {
            *self
                .last_failed_sync
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((ver, Instant::now()));
            tracing::warn!(
                advertised_version = ver,
                error = %err,
                "failed to auto-refresh updated server identity profile"
            );
        }
    }

    fn is_sync_version_cooling_down(&self, version: u64) -> bool {
        let guard = self
            .last_failed_sync
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.is_some_and(|(failed_ver, failed_at)| {
            failed_ver == version && failed_at.elapsed() < IDENTITY_SYNC_FAILURE_COOLDOWN
        })
    }

    /// Returns the currently sticky active endpoint URL (`https://`, `http://`, or `iroh://`).
    pub fn active_endpoint(&self) -> String {
        self.endpoints.active_endpoint()
    }

    /// Returns the live transport path currently backing [`Self::active_endpoint`].
    /// Returns None until an Iroh path has been selected or after the connection closes.
    pub fn active_transport(&self) -> Option<ConnectionTransport> {
        self.endpoints.active_transport()
    }

    /// Returns a snapshot of all configured and discovered candidate endpoints.
    pub fn endpoints(&self) -> Vec<String> {
        self.endpoints.endpoints_snapshot()
    }

    /// Probes all candidate endpoints in parallel and promotes the fastest healthy match.
    pub async fn select_best_endpoint(&self) -> Result<String> {
        self.endpoints
            .probe_and_select(
                self.config.expected_machine_id.as_ref(),
                self.config.connect_timeout,
                None,
            )
            .await
    }

    /// Queries the unauthenticated `GET /healthz` liveness and metrics endpoint.
    pub async fn healthz(&self) -> Result<HealthStatus> {
        let bytes = self.get_public_bytes(PATH_HEALTHZ).await?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode /healthz response failed: {err}")))
    }

    /// Invokes a Control Plane structured RPC (`POST /v1/control`) with failover only before submission.
    pub async fn control(&self, op: impl Into<String>, payload: Value) -> Result<ControlResponse> {
        self.control_inner(
            op,
            payload,
            ControlCallMeta::default(),
            true,
            self.config.request_timeout,
        )
        .await
    }

    /// Invokes a Control Plane structured RPC while propagating an active `parent_call_id` for
    /// cross-extension cycle detection, hop enforcement, and distributed call tracing.
    pub async fn control_with_parent(
        &self,
        op: impl Into<String>,
        payload: Value,
        parent_call_id: Option<String>,
    ) -> Result<ControlResponse> {
        self.control_with_meta(
            op,
            payload,
            ControlCallMeta {
                parent_call_id,
                parent_signal_id: None,
            },
        )
        .await
    }

    /// Invokes a Control Plane structured RPC with explicit causal metadata (`parent_call_id` and
    /// `parent_signal_id`) for multi-hop cancel/deadline cascades and cross-channel signal hop tracking.
    pub async fn control_with_meta(
        &self,
        op: impl Into<String>,
        payload: Value,
        meta: ControlCallMeta,
    ) -> Result<ControlResponse> {
        self.control_inner(op, payload, meta, true, self.config.request_timeout)
            .await
    }

    pub(crate) async fn control_with_timeout(
        &self,
        op: impl Into<String>,
        payload: Value,
        timeout: Duration,
    ) -> Result<ControlResponse> {
        self.control_inner(op, payload, ControlCallMeta::default(), true, timeout)
            .await
    }

    pub(super) async fn control_inner(
        &self,
        op: impl Into<String>,
        payload: Value,
        meta: ControlCallMeta,
        auto_sync_identity: bool,
        timeout: Duration,
    ) -> Result<ControlResponse> {
        let body = Bytes::from(
            serde_json::to_vec(&ControlRequest {
                op: op.into(),
                payload,
                parent_call_id: meta.parent_call_id,
                parent_signal_id: meta.parent_signal_id,
            })
            .map_err(|err| {
                GatewayError::Codec(format!("serialize ControlRequest failed: {err}"))
            })?,
        );
        let auth_header = bearer_header_value(&self.config.token)?;

        let (bytes, advertised_ver) = self
            .run_http(HttpPolicy::BeforeSendOnly, move |base| {
                let body = body.clone();
                let auth_header = auth_header.clone();
                async move {
                    let mut req = HttpRequestSpec::post(PATH_CONTROL, HttpRequestBody::Bytes(body));
                    self.config.advertise_presentations(&mut req.headers)?;
                    req.headers.insert(AUTHORIZATION, auth_header);
                    req.headers
                        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                    // Keep concurrent Control queries from embedding a full
                    // transport state machine per branch in their parent future.
                    let resp =
                        Box::pin(self.send_authenticated_http_with_timeout(&base, req, timeout))
                            .await
                            .map_err(|err| match err {
                                // Exceeding our reply budget after submission leaves the
                                // outcome unknown. An authenticated HTTP 413 is conclusive.
                                GatewayError::PayloadTooLarge { .. } => {
                                    GatewayError::OutcomeUnknown(err.to_string())
                                }
                                _ => control_failure(err),
                            })?;
                    let ver = parse_profile_version_header(&resp.headers);
                    let resp = check_http_response(resp).map_err(control_failure)?;
                    Ok((resp.body, ver))
                }
            })
            .await?;
        if auto_sync_identity {
            self.sync_identity_if_stale(advertised_ver).await;
        }
        serde_json::from_slice(&bytes).map_err(|err| {
            GatewayError::OutcomeUnknown(format!("decode ControlResponse failed: {err}"))
        })
    }

    /// Opens a direct single-session Data Plane WebSocket connection (`WS /v1/data`).
    pub async fn connect_data(&self, source_kind: &str) -> Result<DataConnection> {
        let conn = DataConnection::connect(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            source_kind,
        )
        .await?;
        self.sync_identity_if_stale(conn.server_profile_version())
            .await;
        Ok(conn)
    }

    /// Spawns a self-healing [`ResilientDataConnection`] with Exponential Backoff + Full Jitter
    /// reconnection, multi-endpoint failover, and automatic `Sync { since_id }` catch-up.
    pub fn connect_data_resilient(
        &self,
        source_kind: impl Into<String>,
        initial_since_id: u64,
    ) -> ResilientDataConnection {
        ResilientDataConnection::spawn(self.clone(), source_kind.into(), initial_since_id)
    }

    /// Opens a direct non-exclusive Signal Bus WebSocket connection (`WS /v1/signal`),
    /// transmits the initial `Subscribe` filter, and awaits the server's `Subscribed` confirmation.
    pub async fn connect_signals(&self, filter: SignalFilter) -> Result<SignalConnection> {
        let conn = SignalConnection::connect(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            filter,
        )
        .await?;
        self.sync_identity_if_stale(conn.server_profile_version())
            .await;
        Ok(conn)
    }

    /// Spawns a self-healing [`ResilientSignalConnection`] that automatically reconnects,
    /// fails over across endpoints, resubscribes its latest [`SignalFilter`], and stops on
    /// terminal `Close(1008)` token revocation.
    pub fn connect_signals_resilient(&self, filter: SignalFilter) -> ResilientSignalConnection {
        ResilientSignalConnection::spawn(self.clone(), filter)
    }

    /// Opens a direct single-session Extension Plane WebSocket connection (`WS /v1/extension`),
    /// transmits `Register`, and awaits the server's `Registered` handshake confirmation.
    pub async fn connect_extension(
        &self,
        registration: ExtensionRegistration,
    ) -> Result<ExtensionConnection> {
        let conn = ExtensionConnection::connect(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            registration,
        )
        .await?;
        self.sync_identity_if_stale(conn.server_profile_version())
            .await;
        Ok(conn)
    }

    /// Spawns a self-healing [`ResilientExtensionConnection`] that automatically reconnects,
    /// fails over across endpoints, and re-registers its latest Upcalls (monotonic `epoch` takeover).
    pub fn connect_extension_resilient(
        &self,
        registration: ExtensionRegistration,
    ) -> ResilientExtensionConnection {
        ResilientExtensionConnection::spawn(self.clone(), registration)
    }

    pub(super) async fn get_public_bytes(&self, path: &str) -> Result<Bytes> {
        let path_owned = path.to_owned();
        self.run_http(HttpPolicy::PublicRead, move |base| {
            let path_owned = path_owned.clone();
            async move {
                let resp = self
                    .endpoints
                    .transport()
                    .send_handshake(&base, HttpRequestSpec::get(path_owned))
                    .await?;
                let resp = check_http_response(resp)?;
                Ok(resp.body)
            }
        })
        .await
    }

    /// Verify bearer responses at the header boundary, including error replies.
    async fn open_authenticated_http(
        &self,
        base: &str,
        request: HttpRequestSpec,
        header_timeout: Duration,
        body_budget: Duration,
    ) -> Result<HttpResponseStream> {
        let response = self
            .endpoints
            .transport()
            .open_http(base, request, header_timeout, body_budget)
            .await?;
        if let Err(error) = self.verify_response_machine_id(response.status, &response.headers) {
            self.endpoints.invalidate_verified();
            return Err(error);
        }
        Ok(response)
    }

    /// Control pages may contain many events. File bodies have separate
    /// per-consumer limits and progress deadlines.
    async fn send_authenticated_http(
        &self,
        base: &str,
        request: HttpRequestSpec,
    ) -> Result<HttpResponseData> {
        self.send_authenticated_http_with_timeout(base, request, self.config.request_timeout)
            .await
    }

    /// Executes an authenticated HTTP request with an explicit header/body timeout budget
    /// (used for long-running Control RPCs like `ext.install` and large blob uploads).
    async fn send_authenticated_http_with_timeout(
        &self,
        base: &str,
        request: HttpRequestSpec,
        budget: Duration,
    ) -> Result<HttpResponseData> {
        const MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;
        let head = request.method == http::Method::HEAD;
        let deadline = tokio::time::Instant::now() + budget;
        let response = self
            .open_authenticated_http(base, request, budget, budget)
            .await?;
        if head {
            // HEAD advertises the size of a different response.
            return Ok(HttpResponseData {
                status: response.status,
                headers: response.headers,
                body: Bytes::new(),
            });
        }
        tokio::time::timeout_at(deadline, response.collect(MAX_DOCUMENT_BYTES, budget))
            .await
            .map_err(|_| GatewayError::Timeout("HTTP response body timed out".to_owned()))?
    }

    /// Discard unverified intermediary failures without accepting their body
    /// or treating them as a claim that the machine identity has changed.
    fn verify_response_machine_id(&self, status: StatusCode, headers: &HeaderMap) -> Result<()> {
        let Some(expected) = self.config.expected_machine_id.as_ref() else {
            return Ok(());
        };
        if !headers.contains_key(HEADER_MACHINE_ID) && !status.is_success() {
            // The next credentialed request must pass a fresh health probe.
            // No trusted status exists. Control retains its unknown-outcome rule.
            return Err(GatewayError::Http {
                status: 0,
                message: format!("unverified upstream response ({status})"),
            });
        }
        let mut identities = headers.get_all(HEADER_MACHINE_ID).iter();
        let Some(raw) = identities.next().and_then(|value| value.to_str().ok()) else {
            return Err(GatewayError::IdentityVerification(format!(
                "server response missing '{HEADER_MACHINE_ID}' header (expected '{expected}')"
            )));
        };
        if identities.next().is_some() {
            return Err(GatewayError::IdentityVerification(
                "ambiguous machine identity".to_owned(),
            ));
        }
        let actual = MachineId::new(raw).map_err(|err| {
            GatewayError::IdentityVerification(format!(
                "server returned invalid '{HEADER_MACHINE_ID}' header '{raw}': {err}"
            ))
        })?;
        if &actual != expected {
            return Err(GatewayError::IdentityMismatch {
                expected: expected.to_string(),
                actual: actual.to_string(),
            });
        }
        Ok(())
    }

    async fn run_http<T, F, Fut>(&self, policy: HttpPolicy, op: F) -> Result<T>
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let authenticated = policy != HttpPolicy::PublicRead;
        let active = if authenticated {
            let ep = self
                .endpoints
                .ensure_verified_active(
                    self.config.expected_machine_id.as_ref(),
                    self.config.connect_timeout,
                )
                .await?;
            ensure_endpoint_transport_allowed(&ep, self.config.allow_insecure_http)?;
            ep
        } else {
            self.endpoints.active_endpoint()
        };
        match op(active).await {
            Ok(val) => Ok(val),
            Err(err) => {
                let is_identity_err = matches!(
                    err,
                    GatewayError::IdentityMismatch { .. } | GatewayError::IdentityVerification(_)
                );
                let can_failover =
                    self.endpoints.len() > 1 && policy.may_fail_over(&err, is_identity_err);
                if can_failover {
                    let best = self
                        .endpoints
                        .probe_and_select(
                            self.config.expected_machine_id.as_ref(),
                            self.config.connect_timeout,
                            None,
                        )
                        .await?;
                    if authenticated {
                        ensure_endpoint_transport_allowed(&best, self.config.allow_insecure_http)?;
                    }
                    op(best).await
                } else {
                    Err(err)
                }
            }
        }
    }
}

pub(in crate::client) fn bearer_header_value(token: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(&format!("Bearer {token}")).map_err(|err| {
        GatewayError::InvalidArgument(format!("invalid Authorization header: {err}"))
    })
}

fn quantize_unit_ten_thousandths(unit: f64) -> u64 {
    if !unit.is_finite() {
        return 10_000;
    }
    let clamped = unit.clamp(0.0, 1.0);
    let mut lo: u32 = 0;
    let mut hi: u32 = 10_000;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if f64::from(mid) / 10_000.0 < clamped {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    u64::from(lo)
}

pub(super) fn parse_profile_version_header(headers: &HeaderMap) -> Option<u64> {
    header_str(headers, HEADER_PROFILE_VERSION).and_then(|raw| raw.trim().parse::<u64>().ok())
}

pub(super) fn header_str<K: http::header::AsHeaderName>(
    headers: &HeaderMap,
    key: K,
) -> Option<&str> {
    headers.get(key).and_then(|v| v.to_str().ok())
}

fn control_failure(err: GatewayError) -> GatewayError {
    match err {
        GatewayError::Timeout(_)
        | GatewayError::Io(_)
        | GatewayError::Http {
            status: 0 | 500..=599,
            ..
        } => GatewayError::OutcomeUnknown(err.to_string()),
        other => other,
    }
}

pub(super) fn map_reqwest_err(err: &reqwest::Error) -> GatewayError {
    let mut detail = err.to_string();
    let mut cur: Option<&dyn std::error::Error> = std::error::Error::source(err);
    while let Some(src) = cur {
        detail.push_str(": ");
        detail.push_str(&src.to_string());
        cur = src.source();
    }
    if err.is_connect() {
        return GatewayError::Connect(detail);
    }
    if err.is_timeout() {
        return GatewayError::Timeout(detail);
    }
    GatewayError::Http {
        status: err.status().map_or(0, |s| s.as_u16()),
        message: detail,
    }
}

pub(in crate::client) fn check_http_response(resp: HttpResponseData) -> Result<HttpResponseData> {
    if resp.status.is_success() {
        return Ok(resp);
    }
    Err(http_response_error(&resp))
}

fn http_response_error(resp: &HttpResponseData) -> GatewayError {
    let status = resp.status.as_u16();
    let total_range = header_str(&resp.headers, CONTENT_RANGE).and_then(parse_content_range_total);
    let retry_after_secs =
        header_str(&resp.headers, RETRY_AFTER).and_then(|v| v.trim().parse::<u64>().ok());
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    match status {
        401 => GatewayError::Unauthorized(text),
        403 => GatewayError::Forbidden(text),
        400 => GatewayError::InvalidArgument(text),
        404 => GatewayError::NotFound(text),
        413 => GatewayError::PayloadTooLarge { max_bytes: 0 },
        416 => GatewayError::RangeNotSatisfiable {
            total_bytes: total_range.unwrap_or(0),
        },
        429 => GatewayError::RateLimited {
            retry_after_secs,
            message: text,
        },
        _ => GatewayError::Http {
            status,
            message: text,
        },
    }
}

pub(super) fn parse_content_range_total(raw: &str) -> Option<u64> {
    let (_, total_str) = raw.rsplit_once('/')?;
    total_str.trim().parse::<u64>().ok()
}
