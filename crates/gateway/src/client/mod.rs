// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-platform reusable async Rust client SDK (`GatewayClient`, `ResilientDataClient`,
//! `ResilientCapabilityClient`) with `TCP_NODELAY`, `rustls` TLS, negotiated `WireCodec`,
//! Ping/Pong liveness detection, and Exponential Backoff + Full Jitter self-healing reconnect.

mod capability;
mod data;
mod ws;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use kernel::store::BlobMeta;
use proto::capability::CapabilityGroup;
use proto::event::{BlobData, Source};
use proto::wire::{ControlRequest, ControlResponse};
use proto::{BlobId, Value};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use serde::{Deserialize, Serialize};

use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::{
    HEADER_BLOB_NAME, HEADER_BLOB_PINNED, PATH_BLOBS, PATH_CONTROL, PATH_HEALTHZ,
    is_loopback_base_url, normalize_http_base_url, sanitize_header_filename,
};

pub use capability::{CapabilityClientEvent, CapabilityConnection, ResilientCapabilityClient};
pub use data::{DataClientEvent, DataConnection, ResilientDataClient};

/// Exponential Backoff + Full Jitter reconnection policy preventing thundering herds on reconnect.
// Source: "Exponential Backoff and Jitter" (AWS Architecture Blog) —
// https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
// Derived: full jitter `random_between(0, min(max_delay, initial_delay * 2^attempt))` decorrelates
// reconnecting devices after cloud restarts or network transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectPolicy {
    /// Base backoff delay for the first retry attempt (`250ms` default).
    pub initial_delay: Duration,
    /// Upper ceiling for backoff intervals (`30s` default).
    pub max_delay: Duration,
    /// Optional maximum consecutive failed reconnect attempts (`None` = retry indefinitely).
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(30),
            max_attempts: None,
        }
    }
}

impl ReconnectPolicy {
    /// Computes deterministic backoff delay for 0-based `attempt` given `jitter_unit` in `[0.0, 1.0)`.
    ///
    /// Returns `None` once `max_attempts` has been exhausted.
    pub fn compute_delay(&self, attempt: u32, jitter_unit: f64) -> Option<Duration> {
        if let Some(max) = self.max_attempts
            && attempt >= max
        {
            return None;
        }
        let exp = 1_u32.checked_shl(attempt.min(30)).unwrap_or(u32::MAX);
        let uncapped = self.initial_delay.saturating_mul(exp);
        let cap = uncapped.min(self.max_delay);
        let unit = if jitter_unit.is_finite() {
            jitter_unit.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Some(cap.mul_f64(unit))
    }

    /// Computes a randomized Full-Jitter backoff delay for 0-based `attempt`.
    pub fn next_delay(&self, attempt: u32) -> Option<Duration> {
        let jitter: f64 = rand::random();
        self.compute_delay(attempt, jitter)
    }
}

/// Configuration for [`GatewayClient`] (with secret-redacted `Debug` formatting).
#[derive(Clone)]
pub struct GatewayClientConfig {
    /// Server base URL (`http://...`, `https://...`, `ws://...`, or `wss://...`).
    pub base_url: String,
    /// Bearer token authenticating against the gateway's `TokenStore`.
    pub token: String,
    /// Preferred WebSocket wire codec negotiated via `Sec-WebSocket-Protocol` (`Json` default).
    pub codec: CodecKind,
    /// When `true`, sends the bearer token via browser-style `Sec-WebSocket-Protocol: <codec>, bearer.<token>`
    /// instead of the `Authorization` header (useful for browser-equivalent flows and testing).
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
    /// Page size used by [`ResilientDataClient`] during automatic post-reconnect `Sync` catch-up (`128` default).
    pub sync_batch_limit: u32,
    /// Self-healing reconnect backoff policy.
    pub reconnect: ReconnectPolicy,
}

impl GatewayClientConfig {
    /// Creates a [`GatewayClientConfig`] with production-ready defaults for `base_url` and `token`.
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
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

impl fmt::Debug for GatewayClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayClientConfig")
            .field("base_url", &self.base_url)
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
    /// Currently active Data Plane WebSocket sessions.
    pub active_data_sessions: u64,
    /// Currently active Capability Plane remote node sessions.
    pub active_capability_sessions: u64,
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

/// Reusable async Rust client for O-Machine's Data, Control (RPC + Blobs), and Capability planes.
#[derive(Clone)]
pub struct GatewayClient {
    http: reqwest::Client,
    http_base_url: String,
    config: Arc<GatewayClientConfig>,
}

impl fmt::Debug for GatewayClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayClient")
            .field("http_base_url", &self.http_base_url)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl GatewayClient {
    /// Constructs a [`GatewayClient`] with a dedicated pooled `reqwest::Client`.
    pub fn new(config: GatewayClientConfig) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .tcp_nodelay(true);
        if is_loopback_base_url(&config.base_url) {
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|err| GatewayError::Http {
            status: 0,
            message: format!("build gateway HTTP client failed: {err}"),
        })?;
        Self::with_http_client(config, http)
    }

    /// Constructs a [`GatewayClient`] using a caller-supplied `reqwest::Client`.
    pub fn with_http_client(config: GatewayClientConfig, http: reqwest::Client) -> Result<Self> {
        if config.token.trim().is_empty() {
            return Err(GatewayError::InvalidArgument(
                "GatewayClientConfig.token must not be empty".to_owned(),
            ));
        }
        let http_base_url = normalize_http_base_url(&config.base_url)?;
        Ok(Self {
            http,
            http_base_url,
            config: Arc::new(config),
        })
    }

    /// Queries the unauthenticated `GET /healthz` liveness and metrics endpoint.
    pub async fn healthz(&self) -> Result<HealthStatus> {
        let url = format!("{}{PATH_HEALTHZ}", self.http_base_url);
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode /healthz response failed: {err}")))
    }

    /// Invokes a Control Plane structured RPC (`POST /v1/control`).
    pub async fn control(&self, op: impl Into<String>, payload: Value) -> Result<ControlResponse> {
        let url = format!("{}{PATH_CONTROL}", self.http_base_url);
        let body = serde_json::to_vec(&ControlRequest {
            op: op.into(),
            payload,
        })
        .map_err(|err| GatewayError::Codec(format!("serialize ControlRequest failed: {err}")))?;

        let resp = self
            .http
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode ControlResponse failed: {err}")))
    }

    /// Uploads raw binary bytes directly (`POST /v1/blobs`, zero Base64 bloat).
    pub async fn upload_blob(&self, data: BlobData) -> Result<BlobUploadReceipt> {
        let url = format!("{}{PATH_BLOBS}", self.http_base_url);
        let mut req = self
            .http
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .header(CONTENT_TYPE, data.mime);
        if let Some(name) = data.name.as_deref().and_then(sanitize_header_filename) {
            req = req.header(HEADER_BLOB_NAME, name);
        }
        let resp = req
            .body(data.bytes)
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode BlobUploadReceipt failed: {err}")))
    }

    /// Inspects blob metadata (`HEAD /v1/blobs/{id}`) without downloading payload bytes.
    pub async fn head_blob(&self, id: &BlobId) -> Result<BlobMeta> {
        let url = format!("{}{PATH_BLOBS}/{id}", self.http_base_url);
        let resp = self
            .http
            .head(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let headers = resp.headers();

        let mime = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let name = headers
            .get(HEADER_BLOB_NAME)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let size_bytes = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let pinned = headers
            .get(HEADER_BLOB_PINNED)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s == "true");

        Ok(BlobMeta {
            id: id.clone(),
            mime,
            name,
            size_bytes,
            pinned,
        })
    }

    /// Downloads an entire binary asset (`GET /v1/blobs/{id}`).
    pub async fn download_blob(&self, id: &BlobId) -> Result<BlobData> {
        let url = format!("{}{PATH_BLOBS}/{id}", self.http_base_url);
        let resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let mime = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let name = resp
            .headers()
            .get(HEADER_BLOB_NAME)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
        Ok(BlobData::new(mime, name, bytes))
    }

    /// Downloads an inclusive byte range `[start, end]` (`GET /v1/blobs/{id}` with `Range`),
    /// returning `(slice_bytes, total_blob_bytes)` for resumable downloads.
    pub async fn download_blob_range(
        &self,
        id: &BlobId,
        start: u64,
        end: u64,
    ) -> Result<(Bytes, u64)> {
        let url = format!("{}{PATH_BLOBS}/{id}", self.http_base_url);
        let resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.token))
            .header(RANGE, format!("bytes={start}-{end}"))
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let total = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);
        let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
        let resolved_total =
            total.unwrap_or_else(|| u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        Ok((bytes, resolved_total))
    }

    /// Opens a direct single-session Data Plane WebSocket connection (`WS /v1/data`).
    pub async fn connect_data(&self, source_kind: &str) -> Result<DataConnection> {
        DataConnection::connect(Arc::clone(&self.config), source_kind).await
    }

    /// Spawns a self-healing [`ResilientDataClient`] with Exponential Backoff + Full Jitter
    /// reconnection and automatic `Sync { since_id }` catch-up on every reconnect.
    pub fn connect_data_resilient(
        &self,
        source_kind: impl Into<String>,
        initial_since_id: u64,
    ) -> ResilientDataClient {
        ResilientDataClient::spawn(
            Arc::clone(&self.config),
            source_kind.into(),
            initial_since_id,
        )
    }

    /// Opens a direct single-session Capability Plane WebSocket connection (`WS /v1/capability`)
    /// and transmits the initial `Register` handshake frame.
    pub async fn connect_capability(
        &self,
        source: Source,
        groups: Vec<CapabilityGroup>,
    ) -> Result<CapabilityConnection> {
        CapabilityConnection::connect(Arc::clone(&self.config), source, groups).await
    }

    /// Spawns a self-healing [`ResilientCapabilityClient`] that automatically reconnects and
    /// re-registers `groups` (triggering seamless monotonic `epoch` takeover on the kernel).
    pub fn connect_capability_resilient(
        &self,
        source: Source,
        groups: Vec<CapabilityGroup>,
    ) -> ResilientCapabilityClient {
        ResilientCapabilityClient::spawn(Arc::clone(&self.config), source, groups)
    }
}

fn map_reqwest_err(err: &reqwest::Error) -> GatewayError {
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

async fn check_http_status(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    let total_range = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range_total);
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
