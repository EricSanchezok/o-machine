// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Layered `o-machine-server` configuration loader (`Default < config.toml < OMACHINE_* env < CLI flags`).
//!
//! Architectural ownership contract:
//! - **`config.toml` is strictly operator-owned**: `o-machine-server` writes a starter file only
//!   during `init` and never silently rewrites an existing operator `config.toml` at runtime.
//! - **Identity metadata (`display_name`, `handle`, `endpoints`) lives exclusively in
//!   `identity/identity_profile.json`** (signed by `0600 identity/signing.key`), never in `config.toml`.
//! - **Live runtime overrides** applied through Control Plane (`config.patch`, `slot.put`) take
//!   effect immediately in `Kernel::LiveConfig` without mutating `config.toml`.

pub mod schema;
pub mod validate;

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::schema::redacted_secret_label;
use crate::env::{apply_env_overrides_from, process_var};
use crate::error::{Result, ServerError};
use host::fs::write_bytes_atomic;

pub use schema::{
    CONFIG_SCHEMA_VERSION, DEFAULT_BIND, DEFAULT_LOG_FILE_PREFIX, DEFAULT_LOG_LEVEL, DEFAULT_MODEL,
    DaemonConfig, ExtensionsSection, ExternalExtensionEntry, FileLoggingSection, IrohSection,
    KernelSection, LogFormat, LogRotation, LoggingSection, OracleSection, ProviderEntry,
    RateLimitSection, RouteEntry, SelfOpsSection, ServerSection, SqliteSyncMode, StorageSection,
    WorkspaceSection,
};

/// Default configuration filename inside `<data-dir>`.
pub const CONFIG_FILE_NAME: &str = "config.toml";

/// Check v1 ticket capacity before first boot can create a signing key. The endpoint ID
/// always occupies the same number of ASCII bytes, independent of the transport key.
fn validate_pairing_endpoints(server: &ServerSection) -> Result<()> {
    let mut endpoints = server.advertised_endpoints.clone();
    if endpoints.is_empty() {
        endpoints.push(format!("http://{}", server.bind));
    }
    if server.iroh.enabled {
        let id = "0".repeat(proto::IROH_ENDPOINT_ID_HEX_LEN);
        let endpoint = proto::IrohEndpointUri::new(&id, server.iroh.relay_urls.clone())
            .map_err(|err| ServerError::Validation(err.to_string()))?;
        endpoints.push(endpoint.to_canonical_string());
    }
    proto::pairing::prepare_pairing_endpoints(&endpoints)
        .map_err(|err| ServerError::Validation(format!("invalid pairing endpoints: {err}")))?;
    Ok(())
}

const STARTER_HEADER: &str = "\
# O-Machine Server configuration (operator-owned; never mutated by the running daemon).\n\
# Identity profile fields (display_name, handle, endpoints) live exclusively in identity/identity_profile.json.\n\
# Prefer \"${ENV_VAR}\" placeholders for provider API keys instead of plaintext secrets.\n\n";

/// Highest-precedence CLI flag overrides merged after `config.toml` and `OMACHINE_*` env vars.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CliConfigOverrides {
    /// Override `[server].bind`.
    pub bind: Option<String>,
    /// Override `[storage]` backend selection.
    pub storage: Option<StorageSection>,
    /// Override `[workspace].dir`.
    pub workspace_dir: Option<PathBuf>,
    /// Override `[logging].format`.
    pub log_format: Option<LogFormat>,
    /// Override `[logging.file].enabled`.
    pub log_file_enabled: Option<bool>,
    /// Override `[self_ops].enabled` (`--self-ops` / `--no-self-ops`).
    pub self_ops_enabled: Option<bool>,
    /// Additional or overriding external sidecar extensions (`--external-extension`).
    pub external_extensions: Vec<ExternalExtensionEntry>,
}

impl DaemonConfig {
    /// Parses a TOML string into [`DaemonConfig`] (inspecting `schema_version` first for clean
    /// downgrade rejection or forward migration, then enforcing strict `deny_unknown_fields`).
    pub fn parse_toml(raw: &str) -> Result<Self> {
        let prepared = crate::migrate::config::prepare_config_toml(raw)?;
        let effective = prepared.upgraded_toml.as_deref().unwrap_or(raw);
        toml::from_str(effective)
            .map_err(|err| ServerError::Config(format!("invalid TOML configuration: {err}")))
    }

    /// Reads and parses an existing TOML file from `path` (fails if `path` does not exist).
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).map_err(|err| {
            ServerError::Config(format!("failed to read '{}': {err}", path.display()))
        })?;
        Self::parse_toml(&raw).map_err(|err| match err {
            ServerError::Config(msg) => {
                ServerError::Config(format!("invalid TOML in '{}': {msg}", path.display()))
            }
            other => other,
        })
    }

    /// Loads `path` when present, or returns [`DaemonConfig::default`] when absent.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load_from_file(path)
    }

    /// Resolves the full 4-tier stack (`Default < config.toml < OMACHINE_* env < CLI flags`)
    /// and validates the result before returning.
    pub fn load_resolved(
        explicit_path: Option<&Path>,
        default_path: &Path,
        cli: &CliConfigOverrides,
    ) -> Result<Self> {
        let cfg = match explicit_path {
            Some(path) => Self::load_from_file(path)?,
            None => Self::load_or_default(default_path)?,
        };
        Self::resolve_with_env(cfg, process_var, cli)
    }

    /// Deterministic testable variant of [`DaemonConfig::load_resolved`] accepting an env lookup closure.
    pub fn resolve_with_env(
        base: Self,
        lookup: impl Fn(&str) -> Option<String>,
        cli: &CliConfigOverrides,
    ) -> Result<Self> {
        let mut cfg = base;
        apply_env_overrides_from(&mut cfg, lookup)?;
        cfg.apply_cli_overrides(cli);
        cfg.validate()?;
        Ok(cfg)
    }

    /// Applies highest-precedence CLI flag overrides in place.
    pub fn apply_cli_overrides(&mut self, cli: &CliConfigOverrides) {
        if let Some(bind) = &cli.bind {
            self.server.bind.clone_from(bind);
        }
        if let Some(storage) = &cli.storage {
            self.storage = storage.clone();
        }
        if let Some(ws) = &cli.workspace_dir {
            self.workspace.dir.clone_from(ws);
        }
        if let Some(fmt) = cli.log_format {
            self.logging.format = fmt;
        }
        if let Some(enabled) = cli.log_file_enabled {
            self.logging.file.enabled = enabled;
        }
        if let Some(enabled) = cli.self_ops_enabled {
            self.self_ops.enabled = enabled;
        }
        for entry in &cli.external_extensions {
            if let Some(existing) = self.extensions.external.iter_mut().find(|e| {
                (entry.manifest_file.is_some() && e.manifest_file == entry.manifest_file)
                    || (entry.extension_id.is_some()
                        && e.extension_id.as_deref().map(str::trim)
                            == entry.extension_id.as_deref().map(str::trim))
            }) {
                existing.clone_from(entry);
            } else {
                self.extensions.external.push(entry.clone());
            }
        }
    }

    /// Atomically writes a clean starter `config.toml` (`temp -> sync_all -> rename`), skipping
    /// existing files unless `overwrite` is `true`.
    pub fn write_starter_atomic(&self, path: &Path, overwrite: bool) -> Result<bool> {
        if path.exists() && !overwrite {
            return Ok(false);
        }
        self.validate()?;
        let body = toml::to_string_pretty(self).map_err(|err| {
            ServerError::Config(format!("serialize starter config failed: {err}"))
        })?;
        let rendered = format!("{STARTER_HEADER}{body}");
        write_bytes_atomic(path, rendered.as_bytes())?;
        Ok(true)
    }

    /// Returns a cloned config with any literal `api_key` and `headers` values replaced by
    /// `"[REDACTED]"` while preserving `"${ENV_VAR}"` references for operator inspection.
    #[must_use]
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        for entry in copy.oracle.providers.values_mut() {
            if let Some(raw) = entry.api_key.as_deref() {
                entry.api_key = Some(redacted_secret_label(raw).to_owned());
            }
            for val in entry.headers.values_mut() {
                *val = redacted_secret_label(val).to_owned();
            }
        }
        copy
    }

    /// Renders the redacted effective configuration as pretty TOML (safe for terminal/logs).
    pub fn render_redacted_toml(&self) -> Result<String> {
        toml::to_string_pretty(&self.redacted())
            .map_err(|err| ServerError::Config(format!("failed to render redacted TOML: {err}")))
    }

    /// Renders the redacted effective configuration as pretty JSON (safe for terminal/logs).
    pub fn render_redacted_json(&self) -> Result<String> {
        serde_json::to_string_pretty(&self.redacted())
            .map_err(|err| ServerError::Config(format!("failed to render redacted JSON: {err}")))
    }
}
