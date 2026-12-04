// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-platform reusable async Rust client SDK (`OMachineClient`, `DataConnection`,
//! `ResilientDataConnection`, `ExtensionConnection`, `ResilientExtensionConnection`,
//! `ExtensionClient`) with multi-endpoint automatic failover, cryptographic identity verification,
//! and QR pairing.

mod control;
mod data;
mod endpoints;
mod ext;
mod extension;
mod identity;
mod sdk;
mod syscall;
mod ws;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use kernel::store::BlobMeta;
use proto::event::BlobData;
use proto::wire::{ControlRequest, ControlResponse, ExtensionRegistration};
use proto::{BlobId, MachineId, Value};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use serde::{Deserialize, Serialize};

use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::{
    HEADER_BLOB_NAME, HEADER_BLOB_PINNED, PATH_BLOBS, PATH_CONTROL, PATH_HEALTHZ,
    sanitize_header_filename,
};
use endpoints::EndpointPool;

pub use control::{BlobSweepReport, CapabilitySnapshot, StatusSnapshot};
pub use data::{DataConnection, DataEvent, ResilientDataConnection};
pub use extension::{
    ExtensionConnection, ExtensionEvent, ExtensionSender, ResilientExtensionConnection,
};
pub use identity::{CreatePairingRequest, CreatedPairingTicket, PairOptions, PairedClient};
pub use sdk::{ExtensionCallContext, ExtensionClient, ExtensionHandler, ExtensionHandlerError};
pub use syscall::{
    InferenceGenerateRequest, InferenceGenerateResult, StateEntry, TimelineSubmitReceipt,
    TimelineSubmitRequest,
};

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
}

/// Configuration for [`OMachineClient`] (with secret-redacted `Debug` formatting).
#[derive(Clone)]
pub struct ClientConfig {
    /// Ordered candidate server endpoints (`http://...`, `https://...`, `ws://...`, or `wss://...`).
    pub endpoints: Vec<String>,
    /// Optional pinned [`MachineId`] verified during endpoint probing and identity checks.
    pub expected_machine_id: Option<MachineId>,
    /// Bearer token authenticating against the gateway's `TokenStore`.
    pub token: String,
    /// Preferred WebSocket wire codec negotiated via `Sec-WebSocket-Protocol` (`Json` default).
    pub codec: CodecKind,
    /// When `true`, sends the bearer token via browser-style `Sec-WebSocket-Protocol: <codec>, bearer.<token>`.
    pub auth_via_subprotocol: bool,
    /// TCP/TLS connect timeout (`15s` default).
    pub connect_timeout: Duration,
    /// HTTP RPC / blob request timeout (`60s` default).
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
}

impl ClientConfig {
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
            auth_via_subprotocol: false,
            connect_timeout: Duration::from_secs(15),
            request_timeout: Duration::from_secs(60),
            ping_interval: Duration::from_secs(20),
            pong_timeout: Duration::from_secs(45),
            write_timeout: Duration::from_secs(15),
            max_ws_frame_bytes: 4 * 1024 * 1024,
            sync_batch_limit: 128,
            reconnect: ReconnectPolicy::default(),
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
            .field("auth_via_subprotocol", &self.auth_via_subprotocol)
            .field("ping_interval", &self.ping_interval)
            .field("pong_timeout", &self.pong_timeout)
            .field("reconnect", &self.reconnect)
            .finish_non_exhaustive()
    }
}

/// Snapshot returned by `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthStatus {
    /// Always `"ok"` when the gateway is alive.
    pub status: String,
    /// Optional immutable [`MachineId`] advertised by the server when identity is initialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<MachineId>,
    /// Currently active Data Plane WebSocket sessions.
    pub active_data_sessions: u64,
    /// Currently active Extension Plane sessions (local extensions and remote device nodes).
    pub active_extension_sessions: u64,
    /// Currently running specialist Bots.
    pub active_bots: u64,
    /// Whether Foreground is actively running a turn.
    pub foreground_busy: bool,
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
}

impl fmt::Debug for OMachineClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OMachineClient")
            .field("active_endpoint", &self.endpoints.active_endpoint())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OMachineClient {
    /// Constructs an [`OMachineClient`] with dual loopback/remote pooled `reqwest` clients.
    pub fn new(config: ClientConfig) -> Result<Self> {
        if config.token.trim().is_empty() {
            return Err(GatewayError::InvalidArgument(
                "ClientConfig.token must not be empty".to_owned(),
            ));
        }
        let pool = EndpointPool::new(
            &config.endpoints,
            config.connect_timeout,
            config.request_timeout,
        )?;
        Ok(Self {
            endpoints: Arc::new(pool),
            config: Arc::new(config),
        })
    }

    /// Constructs an [`OMachineClient`] using a caller-supplied `reqwest::Client`.
    pub fn with_http_client(config: ClientConfig, http: reqwest::Client) -> Result<Self> {
        if config.token.trim().is_empty() {
            return Err(GatewayError::InvalidArgument(
                "ClientConfig.token must not be empty".to_owned(),
            ));
        }
        let pool = EndpointPool::with_http_client(&config.endpoints, http)?;
        Ok(Self {
            endpoints: Arc::new(pool),
            config: Arc::new(config),
        })
    }

    /// Returns the currently sticky active HTTP(S) endpoint URL.
    pub fn active_endpoint(&self) -> String {
        self.endpoints.active_endpoint()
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
            )
            .await
    }

    /// Queries the unauthenticated `GET /healthz` liveness and metrics endpoint.
    pub async fn healthz(&self) -> Result<HealthStatus> {
        let bytes = self.get_public_bytes(PATH_HEALTHZ).await?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode /healthz response failed: {err}")))
    }

    /// Invokes a Control Plane structured RPC (`POST /v1/control`) with automatic endpoint failover.
    pub async fn control(&self, op: impl Into<String>, payload: Value) -> Result<ControlResponse> {
        let body = serde_json::to_vec(&ControlRequest {
            op: op.into(),
            payload,
        })
        .map_err(|err| GatewayError::Codec(format!("serialize ControlRequest failed: {err}")))?;
        let token = self.config.token.clone();

        let bytes = self
            .run_http_with_failover_policy(false, move |http, base| {
                let body = body.clone();
                let token = token.clone();
                async move {
                    let url = format!("{base}{PATH_CONTROL}");
                    let resp = http
                        .post(url)
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .header(CONTENT_TYPE, "application/json")
                        .body(body)
                        .send()
                        .await
                        .map_err(|e| map_reqwest_err(&e))?;
                    let resp = check_http_status(resp).await?;
                    resp.bytes().await.map_err(|e| map_reqwest_err(&e))
                }
            })
            .await?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode ControlResponse failed: {err}")))
    }

    /// Uploads raw binary bytes directly (`POST /v1/blobs`, zero Base64 bloat).
    pub async fn upload_blob(&self, data: BlobData) -> Result<BlobUploadReceipt> {
        let token = self.config.token.clone();
        let mime = data.mime;
        let name = data.name.as_deref().and_then(sanitize_header_filename);
        let raw_bytes = data.bytes;

        let bytes = self
            .run_http_with_failover(move |http, base| {
                let token = token.clone();
                let mime = mime.clone();
                let name = name.clone();
                let raw_bytes = raw_bytes.clone();
                async move {
                    let url = format!("{base}{PATH_BLOBS}");
                    let mut req = http
                        .post(url)
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .header(CONTENT_TYPE, mime);
                    if let Some(name) = name {
                        req = req.header(HEADER_BLOB_NAME, name);
                    }
                    let resp = req
                        .body(raw_bytes)
                        .send()
                        .await
                        .map_err(|e| map_reqwest_err(&e))?;
                    let resp = check_http_status(resp).await?;
                    resp.bytes().await.map_err(|e| map_reqwest_err(&e))
                }
            })
            .await?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode BlobUploadReceipt failed: {err}")))
    }

    /// Inspects blob metadata (`HEAD /v1/blobs/{id}`) without downloading payload bytes.
    pub async fn head_blob(&self, id: &BlobId) -> Result<BlobMeta> {
        let id_owned = id.clone();
        let token = self.config.token.clone();
        self.run_http_with_failover(move |http, base| {
            let id_owned = id_owned.clone();
            let token = token.clone();
            async move {
                let url = format!("{base}{PATH_BLOBS}/{id_owned}");
                let resp = http
                    .head(url)
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .send()
                    .await
                    .map_err(|e| map_reqwest_err(&e))?;
                let resp = check_http_status(resp).await?;
                Ok(parse_blob_meta_headers(&id_owned, resp.headers()))
            }
        })
        .await
    }

    /// Downloads an entire binary asset (`GET /v1/blobs/{id}`).
    pub async fn download_blob(&self, id: &BlobId) -> Result<BlobData> {
        let id_owned = id.clone();
        let token = self.config.token.clone();
        self.run_http_with_failover(move |http, base| {
            let id_owned = id_owned.clone();
            let token = token.clone();
            async move {
                let url = format!("{base}{PATH_BLOBS}/{id_owned}");
                let resp = http
                    .get(url)
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .send()
                    .await
                    .map_err(|e| map_reqwest_err(&e))?;
                let resp = check_http_status(resp).await?;
                let mime = header_str(resp.headers(), CONTENT_TYPE)
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let name = header_str(resp.headers(), HEADER_BLOB_NAME).map(str::to_owned);
                let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
                Ok(BlobData::new(mime, name, bytes))
            }
        })
        .await
    }

    /// Downloads an inclusive byte range `[start, end]` (`GET /v1/blobs/{id}` with `Range`),
    /// returning `(slice_bytes, total_blob_bytes)` for resumable downloads.
    pub async fn download_blob_range(
        &self,
        id: &BlobId,
        start: u64,
        end: u64,
    ) -> Result<(Bytes, u64)> {
        let id_owned = id.clone();
        let token = self.config.token.clone();
        self.run_http_with_failover(move |http, base| {
            let id_owned = id_owned.clone();
            let token = token.clone();
            async move {
                let url = format!("{base}{PATH_BLOBS}/{id_owned}");
                let resp = http
                    .get(url)
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header(RANGE, format!("bytes={start}-{end}"))
                    .send()
                    .await
                    .map_err(|e| map_reqwest_err(&e))?;
                let resp = check_http_status(resp).await?;
                let total =
                    header_str(resp.headers(), CONTENT_RANGE).and_then(parse_content_range_total);
                let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
                let resolved_total =
                    total.unwrap_or_else(|| u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                Ok((bytes, resolved_total))
            }
        })
        .await
    }

    /// Opens a direct single-session Data Plane WebSocket connection (`WS /v1/data`).
    pub async fn connect_data(&self, source_kind: &str) -> Result<DataConnection> {
        DataConnection::connect(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            source_kind,
        )
        .await
    }

    /// Spawns a self-healing [`ResilientDataConnection`] with Exponential Backoff + Full Jitter
    /// reconnection, multi-endpoint failover, and automatic `Sync { since_id }` catch-up.
    pub fn connect_data_resilient(
        &self,
        source_kind: impl Into<String>,
        initial_since_id: u64,
    ) -> ResilientDataConnection {
        ResilientDataConnection::spawn(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            source_kind.into(),
            initial_since_id,
        )
    }

    /// Opens a direct single-session Extension Plane WebSocket connection (`WS /v1/extension`),
    /// transmits `Register`, and awaits the server's `Registered` handshake confirmation.
    pub async fn connect_extension(
        &self,
        registration: ExtensionRegistration,
    ) -> Result<ExtensionConnection> {
        ExtensionConnection::connect(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            registration,
        )
        .await
    }

    /// Spawns a self-healing [`ResilientExtensionConnection`] that automatically reconnects,
    /// fails over across endpoints, and re-registers its latest Upcalls (monotonic `epoch` takeover).
    pub fn connect_extension_resilient(
        &self,
        registration: ExtensionRegistration,
    ) -> ResilientExtensionConnection {
        ResilientExtensionConnection::spawn(
            Arc::clone(&self.config),
            Arc::clone(&self.endpoints),
            registration,
        )
    }

    pub(super) async fn get_public_bytes(&self, path: &str) -> Result<Bytes> {
        let path_owned = path.to_owned();
        self.run_http_with_failover(move |http, base| {
            let path_owned = path_owned.clone();
            async move {
                let url = format!("{base}{path_owned}");
                let resp = http
                    .get(url)
                    .send()
                    .await
                    .map_err(|e| map_reqwest_err(&e))?;
                let resp = check_http_status(resp).await?;
                resp.bytes().await.map_err(|e| map_reqwest_err(&e))
            }
        })
        .await
    }

    async fn run_http_with_failover<T, F, Fut>(&self, op: F) -> Result<T>
    where
        F: Fn(reqwest::Client, String) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        self.run_http_with_failover_policy(true, op).await
    }

    async fn run_http_with_failover_policy<T, F, Fut>(
        &self,
        retry_on_timeout: bool,
        op: F,
    ) -> Result<T>
    where
        F: Fn(reqwest::Client, String) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let active = self.endpoints.active_endpoint();
        let http = self.endpoints.http_for(&active).clone();
        match op(http, active).await {
            Ok(val) => Ok(val),
            Err(err)
                if err.is_retryable()
                    && (retry_on_timeout || !matches!(err, GatewayError::Timeout(_)))
                    && self.endpoints.len() > 1 =>
            {
                let best = self
                    .endpoints
                    .probe_and_select(
                        self.config.expected_machine_id.as_ref(),
                        self.config.connect_timeout,
                    )
                    .await?;
                let retry_http = self.endpoints.http_for(&best).clone();
                op(retry_http, best).await
            }
            Err(err) => Err(err),
        }
    }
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

fn parse_blob_meta_headers(id: &BlobId, headers: &reqwest::header::HeaderMap) -> BlobMeta {
    let mime = header_str(headers, CONTENT_TYPE)
        .unwrap_or("application/octet-stream")
        .to_owned();
    let name = header_str(headers, HEADER_BLOB_NAME).map(str::to_owned);
    let size_bytes = header_str(headers, CONTENT_LENGTH)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let pinned = header_str(headers, HEADER_BLOB_PINNED).is_some_and(|s| s == "true");
    BlobMeta {
        id: id.clone(),
        mime,
        name,
        size_bytes,
        pinned,
    }
}

fn header_str<K: reqwest::header::AsHeaderName>(
    headers: &reqwest::header::HeaderMap,
    key: K,
) -> Option<&str> {
    headers.get(key).and_then(|v| v.to_str().ok())
}

pub(super) fn map_reqwest_err(err: &reqwest::Error) -> GatewayError {
    let mut detail = err.to_string();
    let mut cur: Option<&dyn std::error::Error> = std::error::Error::source(err);
    while let Some(src) = cur {
        detail.push_str(": ");
        detail.push_str(&src.to_string());
        cur = src.source();
    }
    if err.is_timeout() {
        return GatewayError::Timeout(detail);
    }
    GatewayError::Http {
        status: err.status().map_or(0, |s| s.as_u16()),
        message: detail,
    }
}

pub(super) async fn check_http_status(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    let total_range = header_str(resp.headers(), CONTENT_RANGE).and_then(parse_content_range_total);
    let text = resp.text().await.unwrap_or_default();
    let err = match status {
        401 => GatewayError::Unauthorized(text),
        403 => GatewayError::Forbidden(text),
        400 => GatewayError::InvalidArgument(text),
        404 => GatewayError::NotFound(text),
        413 => GatewayError::PayloadTooLarge { max_bytes: 0 },
        416 => GatewayError::RangeNotSatisfiable {
            total_bytes: total_range.unwrap_or(0),
        },
        _ => GatewayError::Http {
            status,
            message: text,
        },
    };
    Err(err)
}

fn parse_content_range_total(raw: &str) -> Option<u64> {
    let (_, total_str) = raw.rsplit_once('/')?;
    total_str.trim().parse::<u64>().ok()
}
