// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strict TOML configuration schema for `o-machine-server`.
//!
//! Every configuration structure enforces `#[serde(deny_unknown_fields)]` so typos or obsolete
//! keys fail fast instead of being silently ignored. Identity metadata (`display_name`, `handle`,
//! `endpoints`) is intentionally excluded from `config.toml` because `identity_profile.json` is
//! its single cryptographic source of truth.

use std::collections::BTreeMap;
use std::fmt;

use oracle::WireProtocol;
use serde::{Deserialize, Serialize};

/// Supported `config.toml` schema version.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Top-level `o-machine-server` configuration resolved from `Default < config.toml < OMACHINE_* env < CLI flags`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonConfig {
    /// Configuration schema version (must equal [`CONFIG_SCHEMA_VERSION`]).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Network listener, advertised endpoints, transport limits, and shutdown timeout.
    #[serde(default)]
    pub server: ServerSection,
    /// Persistence backend selection (`[storage]`).
    #[serde(default)]
    pub storage: StorageSection,
    /// Microkernel model routing defaults and execution guardrails (`[kernel]`).
    #[serde(default)]
    pub kernel: KernelSection,
    /// Multi-vendor LLM provider and route defaults (`[oracle]`).
    #[serde(default)]
    pub oracle: OracleSection,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            server: ServerSection::default(),
            storage: StorageSection::default(),
            kernel: KernelSection::default(),
            oracle: OracleSection::default(),
        }
    }
}

/// `[server]` section in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSection {
    /// TCP socket address to bind (`"127.0.0.1:8080"` default).
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Public/LAN HTTP(S) endpoints advertised in pairing QR codes and initial identity setup.
    #[serde(default)]
    pub advertised_endpoints: Vec<String>,
    /// Optional explicit CORS allowed origins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors_allowed_origins: Option<Vec<String>>,
    /// WebSocket Ping heartbeat interval in seconds (`20` default).
    #[serde(default = "default_ping_secs")]
    pub ping_interval_secs: u64,
    /// WebSocket Pong timeout ceiling in seconds (`45` default; must exceed `ping_interval_secs`).
    #[serde(default = "default_pong_secs")]
    pub pong_timeout_secs: u64,
    /// Maximum raw binary blob upload size in MiB (`50` default).
    #[serde(default = "default_max_blob_mb")]
    pub max_blob_upload_mb: usize,
    /// Maximum graceful shutdown drain timeout in seconds (`5` default).
    #[serde(default = "default_shutdown_timeout_secs")]
    pub shutdown_timeout_secs: u64,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            advertised_endpoints: Vec::new(),
            cors_allowed_origins: None,
            ping_interval_secs: default_ping_secs(),
            pong_timeout_secs: default_pong_secs(),
            max_blob_upload_mb: default_max_blob_mb(),
            shutdown_timeout_secs: default_shutdown_timeout_secs(),
        }
    }
}

/// `[storage]` section selecting the concrete persistence backend assembled by `assembly.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum StorageSection {
    /// Volatile in-memory backend: events, bots, tokens, pairings, and blobs live in RAM and reset
    /// on restart while identity files and `config.toml` remain persisted on disk.
    InMemory {},
}

impl Default for StorageSection {
    fn default() -> Self {
        Self::InMemory {}
    }
}

impl StorageSection {
    /// Canonical `snake_case` backend identifier matching TOML and CLI arguments.
    #[inline]
    #[must_use]
    pub const fn backend_name(&self) -> &'static str {
        match self {
            Self::InMemory {} => "in_memory",
        }
    }

    /// Returns `true` when this backend drops runtime state across server restarts.
    #[inline]
    #[must_use]
    pub const fn is_volatile(&self) -> bool {
        match self {
            Self::InMemory {} => true,
        }
    }

    /// Parses a canonical backend identifier string (used by CLI flags and `OMACHINE_STORAGE_BACKEND`).
    pub fn from_backend_name(raw: &str) -> std::result::Result<Self, String> {
        match raw.trim() {
            "in_memory" => Ok(Self::InMemory {}),
            other => Err(format!(
                "unsupported storage backend '{other}' (currently available: in_memory)"
            )),
        }
    }
}

/// `[kernel]` section in `config.toml` providing startup defaults for `KernelConfig`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelSection {
    /// Primary model route/ID for Foreground inference and Foreground compaction.
    #[serde(default = "default_model_name")]
    pub default_model: String,
    /// Optional dedicated model route/ID for specialist Bots (`None` falls back to `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_model: Option<String>,
    /// Optional lightweight utility model route/ID (`None` falls back to `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utility_model: Option<String>,
    /// Sliding capability liveness timeout in seconds (`180` default; `0` disables).
    #[serde(default = "default_cap_idle_secs")]
    pub capability_idle_timeout_secs: u64,
}

impl Default for KernelSection {
    fn default() -> Self {
        Self {
            default_model: default_model_name(),
            bot_model: None,
            utility_model: None,
            capability_idle_timeout_secs: default_cap_idle_secs(),
        }
    }
}

/// `[oracle]` section in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OracleSection {
    /// Auto-discover configured LLM providers from standard environment variables (`true` default).
    #[serde(default = "default_true")]
    pub discover_from_env: bool,
    /// Explicit provider entries (`api_key` and `headers` support `"${ENV_VAR}"` expansion).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderEntry>,
    /// Named model route aliases mapping to ordered failover targets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, Vec<RouteEntry>>,
}

impl Default for OracleSection {
    fn default() -> Self {
        Self {
            discover_from_env: true,
            providers: BTreeMap::new(),
            routes: BTreeMap::new(),
        }
    }
}

/// Explicit LLM provider declaration inside `[oracle.providers.<id>]`.
///
/// Implements custom [`fmt::Debug`] so `api_key` is never leaked in logs or panic messages.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderEntry {
    /// Upstream wire protocol (`"open_ai_chat"`, `"open_ai_responses"`, `"anthropic"`, `"gemini"`).
    pub protocol: WireProtocol,
    /// Provider base URL.
    pub base_url: String,
    /// Optional API key (prefer `"${ENV_VAR}"` placeholder to keep secrets out of TOML files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Optional static HTTP headers (values also support `"${ENV_VAR}"` expansion).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl fmt::Debug for ProviderEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEntry")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field(
                "api_key",
                &self.api_key.as_deref().map(redacted_secret_label),
            )
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Single ordered target inside an `[[oracle.routes.<alias>]]` failover chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteEntry {
    /// Provider identifier.
    pub provider: String,
    /// Concrete model ID.
    pub model: String,
}

/// Returns `"[REDACTED]"` for literal secrets while keeping `"${ENV_VAR}"` references readable.
pub(crate) fn redacted_secret_label(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.starts_with("${") && trimmed.ends_with('}') && trimmed.len() > 3 {
        trimmed
    } else {
        "[REDACTED]"
    }
}

const fn default_schema_version() -> u32 {
    CONFIG_SCHEMA_VERSION
}

fn default_bind() -> String {
    "127.0.0.1:8080".to_owned()
}

fn default_model_name() -> String {
    "default".to_owned()
}

const fn default_ping_secs() -> u64 {
    20
}

const fn default_pong_secs() -> u64 {
    45
}

const fn default_max_blob_mb() -> usize {
    50
}

const fn default_shutdown_timeout_secs() -> u64 {
    5
}

const fn default_cap_idle_secs() -> u64 {
    180
}

const fn default_true() -> bool {
    true
}
