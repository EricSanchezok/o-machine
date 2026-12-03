// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! TOML configuration (`config.toml`) for `o-machine-server` with `${ENV_VAR}` secret expansion.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use gateway::ServerConfig;
use kernel::KernelConfig;
use oracle::{
    ModelCatalog, OracleConfig, ProviderConfig, RouteConfig, RouteTarget, WireProtocol,
    discover_providers_from_process_env,
};
use serde::{Deserialize, Serialize};

use crate::error::{Result, ServerError};

/// Default configuration filename inside `<data-dir>`.
pub const CONFIG_FILE_NAME: &str = "config.toml";

/// Top-level `o-machine-server` TOML configuration.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ServerFileConfig {
    /// Network listener, endpoints, and transport limits.
    #[serde(default)]
    pub server: ServerSection,
    /// Default mutable identity profile fields applied on first initialization.
    #[serde(default)]
    pub identity: IdentitySection,
    /// Microkernel model routing and execution guardrails.
    #[serde(default)]
    pub kernel: KernelSection,
    /// Multi-vendor LLM provider and route overrides.
    #[serde(default)]
    pub oracle: OracleSection,
}

/// `[server]` section in `config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerSection {
    /// Socket address to bind (`"127.0.0.1:8080"` default).
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Public/LAN HTTP(S) URLs advertised in `IdentityProfile` and pairing QR codes.
    #[serde(default)]
    pub advertised_endpoints: Vec<String>,
    /// Optional explicit CORS allowed origins.
    #[serde(default)]
    pub cors_allowed_origins: Option<Vec<String>>,
    /// WebSocket Ping heartbeat interval in seconds (`20` default).
    #[serde(default = "default_ping_secs")]
    pub ping_interval_secs: u64,
    /// WebSocket Pong timeout ceiling in seconds (`45` default).
    #[serde(default = "default_pong_secs")]
    pub pong_timeout_secs: u64,
    /// Maximum raw binary blob upload size in MiB (`50` default).
    #[serde(default = "default_max_blob_mb")]
    pub max_blob_upload_mb: usize,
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
        }
    }
}

/// `[identity]` section in `config.toml`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct IdentitySection {
    /// Optional human-readable display name (e.g. `"Eric's O-Machine"`).
    #[serde(default)]
    pub display_name: Option<String>,
    /// Optional human-readable handle or domain alias (e.g. `"eric.dev"`).
    #[serde(default)]
    pub handle: Option<String>,
}

/// `[kernel]` section in `config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelSection {
    /// Primary model route/ID for Foreground inference and compaction.
    #[serde(default = "default_model_name")]
    pub default_model: String,
    /// Optional dedicated model route/ID for specialist Bots.
    #[serde(default)]
    pub bot_model: Option<String>,
    /// Optional lightweight utility model route/ID.
    #[serde(default)]
    pub utility_model: Option<String>,
    /// Sliding capability liveness timeout in seconds (`180` default).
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OracleSection {
    /// Auto-discover configured LLM providers from standard environment variables (`true` default).
    #[serde(default = "default_true")]
    pub discover_from_env: bool,
    /// Explicit provider overrides (`api_key` supports `"${ENV_VAR}"` expansion).
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderEntry>,
    /// Named model route aliases mapping to ordered failover targets.
    #[serde(default)]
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

/// Single explicit LLM provider declaration in `config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    /// Wire protocol (`"open_ai_chat"`, `"open_ai_responses"`, `"anthropic"`, `"gemini"`).
    pub protocol: WireProtocol,
    /// Provider base URL.
    pub base_url: String,
    /// Optional API key (supports `"${ENV_VAR}"` expansion to keep secrets out of TOML files).
    #[serde(default)]
    pub api_key: Option<String>,
}

/// Single ordered target inside an `[oracle.routes]` alias list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteEntry {
    /// Provider identifier.
    pub provider: String,
    /// Concrete model ID.
    pub model: String,
}

impl ServerFileConfig {
    /// Loads TOML config from `path`, or returns defaults when `path` does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|err| {
            ServerError::Config(format!("failed to read '{}': {err}", path.display()))
        })?;
        toml::from_str(&raw).map_err(|err| {
            ServerError::Config(format!("invalid TOML in '{}': {err}", path.display()))
        })
    }

    /// Writes a clean starter `config.toml` if one does not already exist at `path`.
    pub fn write_starter_if_missing(&self, path: &Path) -> Result<bool> {
        if path.exists() {
            return Ok(false);
        }
        let rendered = toml::to_string_pretty(self).map_err(|err| {
            ServerError::Config(format!("serialize starter config failed: {err}"))
        })?;
        fs::write(path, rendered)?;
        Ok(true)
    }

    /// Builds [`ServerConfig`] for [`gateway::GatewayServer`].
    #[must_use]
    pub fn to_gateway_server_config(&self) -> ServerConfig {
        ServerConfig {
            ping_interval: Duration::from_secs(self.server.ping_interval_secs.max(1)),
            pong_timeout: Duration::from_secs(self.server.pong_timeout_secs.max(2)),
            max_blob_upload_bytes: self
                .server
                .max_blob_upload_mb
                .max(1)
                .saturating_mul(1024 * 1024),
            cors_allowed_origins: self.server.cors_allowed_origins.clone(),
            ..ServerConfig::default()
        }
    }

    /// Builds [`KernelConfig`] for [`kernel::Kernel`].
    #[must_use]
    pub fn to_kernel_config(&self) -> KernelConfig {
        KernelConfig {
            default_model: self.kernel.default_model.clone(),
            bot_model: self.kernel.bot_model.clone(),
            utility_model: self.kernel.utility_model.clone(),
            capability_idle_timeout: Duration::from_secs(self.kernel.capability_idle_timeout_secs),
            ..KernelConfig::default()
        }
    }

    /// Builds [`OracleConfig`] combining optional env auto-discovery with explicit TOML entries.
    pub fn to_oracle_config(&self, catalog: &ModelCatalog) -> Result<OracleConfig> {
        let mut cfg = OracleConfig::default();
        if self.oracle.discover_from_env {
            for (id, provider) in discover_providers_from_process_env(catalog) {
                cfg.providers.insert(id, provider);
            }
        }
        for (id, entry) in &self.oracle.providers {
            let api_key = match entry.api_key.as_deref() {
                Some(raw) => Some(expand_env_placeholder(raw)?),
                None => None,
            };
            let provider = ProviderConfig::new(entry.protocol, &entry.base_url, api_key);
            cfg.providers.insert(id.clone(), provider);
        }
        for (alias, targets) in &self.oracle.routes {
            let list = targets
                .iter()
                .map(|t| RouteTarget::new(&t.provider, &t.model))
                .collect();
            cfg.routes.insert(alias.clone(), RouteConfig::new(list));
        }
        Ok(cfg)
    }
}

/// Expands `"${ENV_VAR}"` placeholders so secrets can stay in environment variables rather than TOML.
pub fn expand_env_placeholder(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    {
        let var = inner.trim();
        return std::env::var(var).map_err(|_| {
            ServerError::Config(format!(
                "referenced environment variable '{var}' is not set"
            ))
        });
    }
    Ok(trimmed.to_owned())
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

const fn default_cap_idle_secs() -> u64 {
    180
}

const fn default_true() -> bool {
    true
}
