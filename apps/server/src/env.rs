// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `o-machine-server`.
//!
//! Architectural invariant: this module is the **only** place in `apps/server` that defines
//! environment variable names or reads `std::env`. Every CLI `#[arg(env = ...)]`, config
//! override, color probe, home-dir lookup, and secret placeholder expansion routes through here
//! so changing or adding a variable never drifts across call sites.

use std::path::PathBuf;

use crate::config::schema::{
    DEFAULT_BIND, DEFAULT_LOG_LEVEL, DEFAULT_MODEL, DaemonConfig, LogFormat, StorageSection,
};
use crate::error::{Result, ServerError};
use crate::layout::WORKSPACE_DIR_NAME;

/// Default server home directory (`--data-dir`).
pub const OMACHINE_DATA_DIR: &str = "OMACHINE_DATA_DIR";
/// Explicit path to `config.toml` (`--config`).
pub const OMACHINE_CONFIG: &str = "OMACHINE_CONFIG";
/// Overrides `[server].bind`.
pub const OMACHINE_BIND: &str = "OMACHINE_BIND";
/// Overrides `[server].advertised_endpoints` (comma-separated HTTP(S) URLs).
pub const OMACHINE_ADVERTISED_ENDPOINTS: &str = "OMACHINE_ADVERTISED_ENDPOINTS";
/// Overrides `[storage].backend`.
pub const OMACHINE_STORAGE_BACKEND: &str = "OMACHINE_STORAGE_BACKEND";
/// Overrides `[workspace].dir`.
pub const OMACHINE_WORKSPACE_DIR: &str = "OMACHINE_WORKSPACE_DIR";
/// Overrides `[logging].level` (overridden by `RUST_LOG` when both are set).
pub const OMACHINE_LOG: &str = "OMACHINE_LOG";
/// Standard Rust tracing filter directive (highest-priority log filter override).
pub const RUST_LOG: &str = "RUST_LOG";
/// Overrides `[logging].format` (`pretty`/`compact`/`json`).
pub const OMACHINE_LOG_FORMAT: &str = "OMACHINE_LOG_FORMAT";
/// Overrides `[logging.file].enabled` (`true`/`false`/`1`/`0`).
pub const OMACHINE_LOG_FILE_ENABLED: &str = "OMACHINE_LOG_FILE_ENABLED";
/// Overrides `[kernel].default_model`.
pub const OMACHINE_DEFAULT_MODEL: &str = "OMACHINE_DEFAULT_MODEL";
/// Overrides `[kernel].bot_model` (empty string clears override).
pub const OMACHINE_BOT_MODEL: &str = "OMACHINE_BOT_MODEL";
/// Overrides `[kernel].utility_model` (empty string clears override).
pub const OMACHINE_UTILITY_MODEL: &str = "OMACHINE_UTILITY_MODEL";
/// Overrides `[oracle].discover_from_env` (`true`/`false`/`1`/`0`).
pub const OMACHINE_DISCOVER_FROM_ENV: &str = "OMACHINE_DISCOVER_FROM_ENV";
/// Offline `om-rec-...` Recovery Key consumed by `identity rotate-key`.
pub const OMACHINE_RECOVERY_KEY: &str = "OMACHINE_RECOVERY_KEY";
/// Standard cross-CLI convention disabling ANSI colors when set to any value.
pub const NO_COLOR: &str = "NO_COLOR";

const ENV_HOME: &str = "HOME";
const ENV_USERPROFILE: &str = "USERPROFILE";

/// Static descriptor documenting one environment variable honored by `o-machine-server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvVarSpec {
    /// Exact environment variable name.
    pub name: &'static str,
    /// Owning config section or operational domain.
    pub scope: &'static str,
    /// Effective fallback when unset.
    pub default_hint: &'static str,
    /// When `true`, live inspection (`config env`) masks the value as `[SET]` instead of printing it.
    pub sensitive: bool,
    /// Concise operator description.
    pub description: &'static str,
}

/// Live presence state reported by [`env_status_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvVarStatus {
    /// Variable is not set in the current environment.
    Unset,
    /// Non-sensitive variable is set to the displayed value.
    Set(String),
    /// Sensitive variable is set (value masked for safety).
    SetRedacted,
}

/// Complete, self-documenting registry of every environment variable read by `o-machine-server`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_DATA_DIR,
        scope: "host",
        default_hint: "~/.o-machine",
        sensitive: false,
        description: "Root server home directory (identity/, data/, logs/, workspace/, config.toml)",
    },
    EnvVarSpec {
        name: OMACHINE_CONFIG,
        scope: "host",
        default_hint: "<data-dir>/config.toml",
        sensitive: false,
        description: "Explicit path to operator config.toml",
    },
    EnvVarSpec {
        name: OMACHINE_BIND,
        scope: "[server]",
        default_hint: DEFAULT_BIND,
        sensitive: false,
        description: "TCP socket address to bind",
    },
    EnvVarSpec {
        name: OMACHINE_ADVERTISED_ENDPOINTS,
        scope: "[server]",
        default_hint: "http://<bound-addr>",
        sensitive: false,
        description: "Comma-separated public/LAN HTTP(S) endpoints advertised in QR tickets",
    },
    EnvVarSpec {
        name: OMACHINE_STORAGE_BACKEND,
        scope: "[storage]",
        default_hint: "in_memory",
        sensitive: false,
        description: "Persistence backend selector (currently: in_memory)",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_DIR,
        scope: "[workspace]",
        default_hint: WORKSPACE_DIR_NAME,
        sensitive: false,
        description: "Isolated cloud agent workspace directory (relative to data-dir or absolute)",
    },
    EnvVarSpec {
        name: OMACHINE_LOG,
        scope: "[logging]",
        default_hint: DEFAULT_LOG_LEVEL,
        sensitive: false,
        description: "Tracing EnvFilter directive (overridden by RUST_LOG when set)",
    },
    EnvVarSpec {
        name: RUST_LOG,
        scope: "[logging]",
        default_hint: "<OMACHINE_LOG>",
        sensitive: false,
        description: "Standard Rust tracing filter directive (highest-priority log filter)",
    },
    EnvVarSpec {
        name: OMACHINE_LOG_FORMAT,
        scope: "[logging]",
        default_hint: "pretty",
        sensitive: false,
        description: "Diagnostic log output format (pretty | compact | json)",
    },
    EnvVarSpec {
        name: OMACHINE_LOG_FILE_ENABLED,
        scope: "[logging.file]",
        default_hint: "false",
        sensitive: false,
        description: "Enable non-blocking rolling log files under logs/ (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_DEFAULT_MODEL,
        scope: "[kernel]",
        default_hint: DEFAULT_MODEL,
        sensitive: false,
        description: "Primary model route/ID for Foreground inference & compaction",
    },
    EnvVarSpec {
        name: OMACHINE_BOT_MODEL,
        scope: "[kernel]",
        default_hint: "<default_model>",
        sensitive: false,
        description: "Dedicated model route/ID for specialist Bots (empty clears override)",
    },
    EnvVarSpec {
        name: OMACHINE_UTILITY_MODEL,
        scope: "[kernel]",
        default_hint: "<default_model>",
        sensitive: false,
        description: "Lightweight utility model route/ID (empty clears override)",
    },
    EnvVarSpec {
        name: OMACHINE_DISCOVER_FROM_ENV,
        scope: "[oracle]",
        default_hint: "true",
        sensitive: false,
        description: "Auto-discover LLM providers from vendor API key env vars (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_RECOVERY_KEY,
        scope: "identity",
        default_hint: "<unset>",
        sensitive: true,
        description: "Offline cold Recovery Key (om-rec-...) used exclusively by identity rotate-key",
    },
    EnvVarSpec {
        name: NO_COLOR,
        scope: "terminal",
        default_hint: "<unset>",
        sensitive: false,
        description: "Disables ANSI colors and rounded styling when set (https://no-color.org)",
    },
];

/// Reads a UTF-8 environment variable from the live process environment.
#[must_use]
pub fn process_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Returns `true` when `NO_COLOR` is present in the process environment.
#[must_use]
pub fn is_no_color_set() -> bool {
    std::env::var_os(NO_COLOR).is_some()
}

/// Returns `true` when `RUST_LOG` is explicitly set in the process environment.
#[must_use]
pub fn has_rust_log() -> bool {
    std::env::var_os(RUST_LOG).is_some()
}

/// Resolves the default host data directory (`$HOME/.o-machine`, `$USERPROFILE/.o-machine`, or `.o-machine`).
#[must_use]
pub fn default_data_dir() -> PathBuf {
    std::env::var_os(ENV_HOME)
        .or_else(|| std::env::var_os(ENV_USERPROFILE))
        .map_or_else(
            || PathBuf::from(".o-machine"),
            |home| PathBuf::from(home).join(".o-machine"),
        )
}

/// Captures live status for every entry in [`ENV_SPECS`] (masking sensitive values).
#[must_use]
pub fn env_status_snapshot() -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    env_status_snapshot_from(process_var)
}

/// Pure testable variant of [`env_status_snapshot`] using an injectable lookup closure.
#[must_use]
pub fn env_status_snapshot_from(
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    ENV_SPECS
        .iter()
        .map(|spec| {
            let status = match lookup(spec.name) {
                None => EnvVarStatus::Unset,
                Some(_) if spec.sensitive => EnvVarStatus::SetRedacted,
                Some(val) => EnvVarStatus::Set(val),
            };
            (spec, status)
        })
        .collect()
}

/// Applies all config-level environment overrides (`OMACHINE_*` and `RUST_LOG`) from the live process.
pub fn apply_process_env_overrides(cfg: &mut DaemonConfig) -> Result<()> {
    apply_env_overrides_from(cfg, process_var)
}

/// Applies config-level environment overrides using an injectable `lookup` closure.
///
/// For log filtering, `RUST_LOG` overrides `OMACHINE_LOG` so `config validate`, `config show`,
/// and `logging::init_daemon_logging` always agree on the exact effective `logging.level`.
pub fn apply_env_overrides_from(
    cfg: &mut DaemonConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if let Some(bind) = lookup(OMACHINE_BIND) {
        bind.trim().clone_into(&mut cfg.server.bind);
    }
    if let Some(endpoints) = lookup(OMACHINE_ADVERTISED_ENDPOINTS) {
        cfg.server.advertised_endpoints = endpoints
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(backend) = lookup(OMACHINE_STORAGE_BACKEND) {
        cfg.storage = StorageSection::from_backend_name(&backend)
            .map_err(|msg| ServerError::Config(format!("{OMACHINE_STORAGE_BACKEND}: {msg}")))?;
    }
    if let Some(ws_dir) = lookup(OMACHINE_WORKSPACE_DIR) {
        cfg.workspace.dir = PathBuf::from(ws_dir.trim());
    }
    if let Some(level) = lookup(OMACHINE_LOG) {
        level.trim().clone_into(&mut cfg.logging.level);
    }
    if let Some(rust_log) = lookup(RUST_LOG) {
        let trimmed = rust_log.trim();
        if !trimmed.is_empty() {
            trimmed.clone_into(&mut cfg.logging.level);
        }
    }
    if let Some(fmt) = lookup(OMACHINE_LOG_FORMAT) {
        cfg.logging.format = LogFormat::parse(&fmt)
            .map_err(|msg| ServerError::Config(format!("{OMACHINE_LOG_FORMAT}: {msg}")))?;
    }
    if let Some(enabled) = lookup(OMACHINE_LOG_FILE_ENABLED) {
        cfg.logging.file.enabled = parse_env_bool(OMACHINE_LOG_FILE_ENABLED, &enabled)?;
    }
    if let Some(model) = lookup(OMACHINE_DEFAULT_MODEL) {
        model.trim().clone_into(&mut cfg.kernel.default_model);
    }
    if let Some(bot_model) = lookup(OMACHINE_BOT_MODEL) {
        let trimmed = bot_model.trim();
        cfg.kernel.bot_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(utility_model) = lookup(OMACHINE_UTILITY_MODEL) {
        let trimmed = utility_model.trim();
        cfg.kernel.utility_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(raw_bool) = lookup(OMACHINE_DISCOVER_FROM_ENV) {
        cfg.oracle.discover_from_env = parse_env_bool(OMACHINE_DISCOVER_FROM_ENV, &raw_bool)?;
    }
    Ok(())
}

/// Expands a `"${ENV_VAR}"` placeholder against the live process environment.
pub fn expand_env_placeholder(raw: &str) -> Result<String> {
    expand_env_placeholder_with(raw, process_var)
}

/// Expands a `"${ENV_VAR}"` placeholder using an injectable `lookup` closure.
pub fn expand_env_placeholder_with(
    raw: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    {
        let var = inner.trim();
        if var.is_empty() {
            return Err(ServerError::Config(
                "empty environment variable placeholder '${}'".to_owned(),
            ));
        }
        return lookup(var).ok_or_else(|| {
            ServerError::Config(format!(
                "referenced environment variable '{var}' is not set"
            ))
        });
    }
    Ok(trimmed.to_owned())
}

fn parse_env_bool(key: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(ServerError::Config(format!(
            "invalid boolean '{other}' for {key} (expected true/false/1/0)"
        ))),
    }
}
