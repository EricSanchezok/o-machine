// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed configuration, wire-protocol selection, pricing models, and secret-redacted
//! provider descriptors for [`crate::OracleRouter`].

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

pub use proto::oracle::{ModelOverride, ModelPricing, RetryPolicy, RouteTarget, WireProtocol};
use serde::{Deserialize, Serialize};

/// Default ceiling for inlining a single `Part::Blob` payload into a provider request (`20 MiB`).
pub const DEFAULT_MAX_INLINE_BLOB_BYTES: usize = 20 * 1024 * 1024;

/// Default TCP + TLS connect timeout for upstream provider calls (`15s`).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default per-attempt HTTP header/read timeout when no bytes arrive (`120s`).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Concrete upstream provider endpoint, wire protocol, and authentication configuration.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Upstream wire protocol spoken by this endpoint.
    pub protocol: WireProtocol,
    /// Base API URL without trailing path segment (e.g. `"https://api.openai.com/v1"`).
    pub base_url: String,
    /// Optional API key (`None` permitted for local endpoints such as Ollama or vLLM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Additional static HTTP headers sent with every request (e.g. `OpenRouter` `HTTP-Referer`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Explicit per-model overrides taking highest precedence over `ModelCatalog`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelOverride>,
}

impl ProviderConfig {
    /// Constructs a [`ProviderConfig`] with default empty headers and model overrides.
    pub fn new(
        protocol: WireProtocol,
        base_url: impl Into<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            protocol,
            base_url: base_url.into(),
            api_key,
            headers: BTreeMap::new(),
            models: BTreeMap::new(),
        }
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("headers_count", &self.headers.len())
            .field("models_count", &self.models.len())
            .finish()
    }
}

/// Ordered failover chain bound to a logical route alias (e.g. `"smart"` or `"foreground"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteConfig {
    /// Candidate targets tried in order on pre-first-delta retryable errors.
    pub targets: Vec<RouteTarget>,
}

impl RouteConfig {
    /// Creates a [`RouteConfig`] from an ordered target list.
    pub fn new(targets: Vec<RouteTarget>) -> Self {
        Self { targets }
    }
}

/// Top-level configuration for constructing an [`crate::OracleRouter`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OracleConfig {
    /// Registered provider configurations keyed by provider ID (e.g. `"openai"`, `"deepseek"`).
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Logical route aliases mapping to ordered failover chains.
    #[serde(default)]
    pub routes: BTreeMap<String, RouteConfig>,
    /// TCP/TLS connect timeout.
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout: Duration,
    /// Per-attempt HTTP response/read idle timeout.
    #[serde(default = "default_request_timeout")]
    pub request_timeout: Duration,
    /// Maximum byte size of a single `Part::Blob` inlined as Base64 before graceful text fallback.
    #[serde(default = "default_max_inline_blob_bytes")]
    pub max_inline_blob_bytes: usize,
    /// Pre-first-delta transient retry and backoff bounds for [`crate::OracleRouter`].
    #[serde(default)]
    pub retry_policy: RetryPolicy,
}

const fn default_connect_timeout() -> Duration {
    DEFAULT_CONNECT_TIMEOUT
}

const fn default_request_timeout() -> Duration {
    DEFAULT_REQUEST_TIMEOUT
}

const fn default_max_inline_blob_bytes() -> usize {
    DEFAULT_MAX_INLINE_BLOB_BYTES
}

impl Default for OracleConfig {
    fn default() -> Self {
        Self {
            providers: BTreeMap::new(),
            routes: BTreeMap::new(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_inline_blob_bytes: DEFAULT_MAX_INLINE_BLOB_BYTES,
            retry_policy: RetryPolicy::default(),
        }
    }
}
