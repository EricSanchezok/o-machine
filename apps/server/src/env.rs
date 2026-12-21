// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment & `0600 secrets.env` registry for `o-machine-server`.
//!
//! Architectural invariants:
//! - This module is the **only** place in `apps/server` that defines environment variable names,
//!   reads `std::env`, or loads/writes `<data-dir>/secrets.env`.
//! - Operational runtime flags (`OMACHINE_*`, `RUST_LOG`) follow `CLI > Process Env > config.toml`.
//! - Static provider credentials obey a single per-instance override track:
//!   **`secrets.env (0600) > ambient Process Env`** so interactive onboarding and future remote
//!   key updates survive restarts even when host shells export older shared keys.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

pub use host::env::{
    EnvSource, EnvVarSpec, EnvVarStatus, NO_COLOR, TerminalGraphics, detect_terminal_graphics_from,
};
use host::env::{
    env_status_snapshot_from as host_env_status_snapshot_from, resolve_home_subdir_from,
};
use host::extension::{OMACHINE_ENV_PREFIX, SAFE_CHILD_BASELINE_ENV_KEYS};
use host::fs::verify_secret_file_permissions;
use host::theme::{ColorMode, detect_color_mode_from};
use oracle::ModelCatalog;
use proto::ReasoningEffort;
use proto::extension::is_forbidden_pass_env_key;
use zeroize::Zeroize as _;

use crate::config::schema::{
    DEFAULT_BIND, DEFAULT_LOG_LEVEL, DEFAULT_MODEL, DaemonConfig, LogFormat, StorageSection,
};
use crate::error::{Result, ServerError};
use crate::layout::WORKSPACE_DIR_NAME;
use crate::secrets_env::parse_secrets_env_str;

pub use crate::secrets_env::{
    custom_provider_env_var, is_valid_env_key, upsert_secrets_env_atomic,
};

/// Default server home directory (`--data-dir`).
pub const OMACHINE_DATA_DIR: &str = "OMACHINE_DATA_DIR";
/// Explicit path to `config.toml` (`--config`).
pub const OMACHINE_CONFIG: &str = "OMACHINE_CONFIG";
/// Overrides `[server].bind`.
pub const OMACHINE_BIND: &str = "OMACHINE_BIND";
/// Overrides `[server].advertised_endpoints` (comma-separated HTTP(S) URLs).
pub const OMACHINE_ADVERTISED_ENDPOINTS: &str = "OMACHINE_ADVERTISED_ENDPOINTS";
/// Overrides `[server].trusted_proxies` (comma-separated IP addresses or CIDRs).
pub const OMACHINE_TRUSTED_PROXIES: &str = "OMACHINE_TRUSTED_PROXIES";
/// Overrides `[server.rate_limit].enabled` (`true`/`false`/`1`/`0`).
pub const OMACHINE_RATE_LIMIT_ENABLED: &str = "OMACHINE_RATE_LIMIT_ENABLED";
/// Overrides `[server.rate_limit].identity_per_min`.
pub const OMACHINE_RATE_LIMIT_IDENTITY_PER_MIN: &str = "OMACHINE_RATE_LIMIT_IDENTITY_PER_MIN";
/// Overrides `[server.rate_limit].pair_redeem_per_min`.
pub const OMACHINE_RATE_LIMIT_PAIR_REDEEM_PER_MIN: &str = "OMACHINE_RATE_LIMIT_PAIR_REDEEM_PER_MIN";
/// Overrides `[server.rate_limit].auth_failures_per_min`.
pub const OMACHINE_RATE_LIMIT_AUTH_FAILURES_PER_MIN: &str =
    "OMACHINE_RATE_LIMIT_AUTH_FAILURES_PER_MIN";
/// Overrides `[server.iroh].enabled` (`true`/`false`/`1`/`0`).
pub const OMACHINE_IROH_ENABLED: &str = "OMACHINE_IROH_ENABLED";
/// Overrides `[server.iroh].relay_mode` (`default`/`custom`/`disabled`).
pub const OMACHINE_IROH_RELAY_MODE: &str = "OMACHINE_IROH_RELAY_MODE";
/// Overrides `[server.iroh].relay_urls` (comma-separated relay URLs).
pub const OMACHINE_IROH_RELAY_URLS: &str = "OMACHINE_IROH_RELAY_URLS";
/// Overrides `[server.iroh].publish_discovery` (`true`/`false`/`1`/`0`).
pub const OMACHINE_IROH_PUBLISH_DISCOVERY: &str = "OMACHINE_IROH_PUBLISH_DISCOVERY";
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
/// Overrides `[kernel].arbiter_model` (empty string clears override).
pub const OMACHINE_ARBITER_MODEL: &str = "OMACHINE_ARBITER_MODEL";
/// Overrides `[kernel].default_reasoning_effort` (`off|low|medium|high|max`; empty clears override).
pub const OMACHINE_DEFAULT_REASONING_EFFORT: &str = "OMACHINE_DEFAULT_REASONING_EFFORT";
/// Overrides `[kernel].bot_reasoning_effort` (`off|low|medium|high|max`; empty clears override).
pub const OMACHINE_BOT_REASONING_EFFORT: &str = "OMACHINE_BOT_REASONING_EFFORT";
/// Overrides `[kernel].utility_reasoning_effort` (`off|low|medium|high|max`; empty clears override).
pub const OMACHINE_UTILITY_REASONING_EFFORT: &str = "OMACHINE_UTILITY_REASONING_EFFORT";
/// Overrides `[kernel].arbiter_reasoning_effort` (`off|low|medium|high|max`; empty clears override).
pub const OMACHINE_ARBITER_REASONING_EFFORT: &str = "OMACHINE_ARBITER_REASONING_EFFORT";
/// Overrides `[kernel].telemetry_retention_days` (`90` default; `0` disables pruning).
pub const OMACHINE_TELEMETRY_RETENTION_DAYS: &str = "OMACHINE_TELEMETRY_RETENTION_DAYS";
/// Overrides `[oracle].discover_from_env` (`true`/`false`/`1`/`0`).
pub const OMACHINE_DISCOVER_FROM_ENV: &str = "OMACHINE_DISCOVER_FROM_ENV";
/// Overrides `[extensions].allowed_install_hosts` (comma-separated lowercase hostnames).
pub const OMACHINE_EXT_ALLOWED_INSTALL_HOSTS: &str = "OMACHINE_EXT_ALLOWED_INSTALL_HOSTS";
/// Overrides `[extensions].trust_policy` (`strict` default | `enforced`).
pub const OMACHINE_EXT_TRUST_POLICY: &str = "OMACHINE_EXT_TRUST_POLICY";
/// Overrides `[extensions].max_snapshot_mb` (`1024` default; non-CoW `data/` snapshot ceiling in MiB).
pub const OMACHINE_EXT_MAX_SNAPSHOT_MB: &str = "OMACHINE_EXT_MAX_SNAPSHOT_MB";
/// Overrides `[self_ops].enabled` (`true` default; `false` disables host-supervised `oms-ext-ops`).
pub const OMACHINE_SELF_OPS: &str = "OMACHINE_SELF_OPS";
/// Overrides `[self_ops].ops_bin` (explicit path to `oms-ext-ops` executable; empty clears).
pub const OMACHINE_SELF_OPS_BIN: &str = "OMACHINE_SELF_OPS_BIN";
/// Overrides `[self_ops].om_bin` (explicit path to `om` executable; empty clears).
pub const OMACHINE_SELF_OPS_OM_BIN: &str = "OMACHINE_SELF_OPS_OM_BIN";
/// Offline `om-rec-...` Recovery Key consumed by `identity rotate-key`.
pub const OMACHINE_RECOVERY_KEY: &str = "OMACHINE_RECOVERY_KEY";
/// Optional `0600` file path where first-boot `oms init` / `oms serve` writes the one-time
/// Recovery Key instead of printing it to stdout (ideal for containerized deployments).
pub const OMACHINE_RECOVERY_KEY_FILE: &str = "OMACHINE_RECOVERY_KEY_FILE";
/// Optional external `om-vk-...` 256-bit master key for encrypting `FsSecretStore` vaults without
/// persisting `identity/vault.key` on disk.
pub const OMACHINE_SECRET_MASTER_KEY: &str = "OMACHINE_SECRET_MASTER_KEY";

/// Complete, self-documenting registry of every environment variable read by `o-machine-server`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_DATA_DIR,
        scope: "host",
        default_hint: "~/.o-machine-server",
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
        name: OMACHINE_TRUSTED_PROXIES,
        scope: "[server]",
        default_hint: "<empty>",
        sensitive: false,
        description: "Comma-separated trusted reverse-proxy IPs/CIDRs permitted to supply X-Forwarded-For",
    },
    EnvVarSpec {
        name: OMACHINE_RATE_LIMIT_ENABLED,
        scope: "[server.rate_limit]",
        default_hint: "true",
        sensitive: false,
        description: "Enable or disable gateway token-bucket rate limiting (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_RATE_LIMIT_IDENTITY_PER_MIN,
        scope: "[server.rate_limit]",
        default_hint: "30",
        sensitive: false,
        description: "Per-IP/subnet GET /v1/identity requests per minute (0 disables)",
    },
    EnvVarSpec {
        name: OMACHINE_RATE_LIMIT_PAIR_REDEEM_PER_MIN,
        scope: "[server.rate_limit]",
        default_hint: "10",
        sensitive: false,
        description: "Per-IP/subnet POST /v1/pair/redeem requests per minute (0 disables)",
    },
    EnvVarSpec {
        name: OMACHINE_RATE_LIMIT_AUTH_FAILURES_PER_MIN,
        scope: "[server.rate_limit]",
        default_hint: "20",
        sensitive: false,
        description: "Per-IP/subnet 401 failures per minute before early 429 shedding (0 disables)",
    },
    EnvVarSpec {
        name: OMACHINE_IROH_ENABLED,
        scope: "[server.iroh]",
        default_hint: "false",
        sensitive: false,
        description: "Enable optional Iroh QUIC NAT-traversal transport listener (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_IROH_RELAY_MODE,
        scope: "[server.iroh]",
        default_hint: "default",
        sensitive: false,
        description: "Iroh relay server mode (default | custom | disabled)",
    },
    EnvVarSpec {
        name: OMACHINE_IROH_RELAY_URLS,
        scope: "[server.iroh]",
        default_hint: "<empty>",
        sensitive: false,
        description: "Comma-separated custom Iroh relay HTTPS URLs (required when relay_mode=custom)",
    },
    EnvVarSpec {
        name: OMACHINE_IROH_PUBLISH_DISCOVERY,
        scope: "[server.iroh]",
        default_hint: "false",
        sensitive: false,
        description: "Publish server EndpointId to n0 public Pkarr/DNS discovery (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_STORAGE_BACKEND,
        scope: "[storage]",
        default_hint: "sqlite_fs",
        sensitive: false,
        description: "Persistence backend selector (sqlite_fs | in_memory)",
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
        name: OMACHINE_ARBITER_MODEL,
        scope: "[kernel]",
        default_hint: "<utility_model>",
        sensitive: false,
        description: "Lightweight Tier-2 Foreground commutativity arbiter model route/ID (empty clears override)",
    },
    EnvVarSpec {
        name: OMACHINE_DEFAULT_REASONING_EFFORT,
        scope: "[kernel]",
        default_hint: "<provider default>",
        sensitive: false,
        description: "Default reasoning effort for Foreground turns (off | low | medium | high | max; empty clears)",
    },
    EnvVarSpec {
        name: OMACHINE_BOT_REASONING_EFFORT,
        scope: "[kernel]",
        default_hint: "<provider default>",
        sensitive: false,
        description: "Default reasoning effort for specialist Bot turns (off | low | medium | high | max; empty clears)",
    },
    EnvVarSpec {
        name: OMACHINE_UTILITY_REASONING_EFFORT,
        scope: "[kernel]",
        default_hint: "<provider default>",
        sensitive: false,
        description: "Independent reasoning effort for utility_model chores and slot=utility calls (off | low | medium | high | max; empty clears)",
    },
    EnvVarSpec {
        name: OMACHINE_ARBITER_REASONING_EFFORT,
        scope: "[kernel]",
        default_hint: "<provider default>",
        sensitive: false,
        description: "Independent reasoning effort for Tier-2 Foreground commutativity arbitration (off | low | medium | high | max; empty clears)",
    },
    EnvVarSpec {
        name: OMACHINE_TELEMETRY_RETENTION_DAYS,
        scope: "[kernel]",
        default_hint: "90",
        sensitive: false,
        description: "Days to retain telemetry metrics, usage, and traces (0 disables pruning)",
    },
    EnvVarSpec {
        name: OMACHINE_SECRET_MASTER_KEY,
        scope: "host",
        default_hint: "<data-dir>/identity/vault.key",
        sensitive: true,
        description: "Optional om-vk-... 256-bit master key encrypting FsSecretStore vaults at rest",
    },
    EnvVarSpec {
        name: OMACHINE_DISCOVER_FROM_ENV,
        scope: "[oracle]",
        default_hint: "true",
        sensitive: false,
        description: "Auto-discover LLM providers from vendor API key env vars (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_ALLOWED_INSTALL_HOSTS,
        scope: "[extensions]",
        default_hint: "<any public HTTPS>",
        sensitive: false,
        description: "Comma-separated HTTPS host allowlist for remote ext.install(Url) downloads",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_TRUST_POLICY,
        scope: "[extensions]",
        default_hint: "strict",
        sensitive: false,
        description: "Extension signature policy: strict (default) or enforced (forbids --allow-unsigned)",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_MAX_SNAPSHOT_MB,
        scope: "[extensions]",
        default_hint: "1024",
        sensitive: false,
        description: "Maximum non-CoW extension data/ snapshot size in MiB before upgrade",
    },
    EnvVarSpec {
        name: OMACHINE_SELF_OPS,
        scope: "[self_ops]",
        default_hint: "true",
        sensitive: false,
        description: "Host-supervise sibling oms-ext-ops with ephemeral Control-Plane-only token (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_SELF_OPS_BIN,
        scope: "[self_ops]",
        default_hint: "<sibling oms-ext-ops>",
        sensitive: false,
        description: "Explicit path to oms-ext-ops executable for host self-ops supervision",
    },
    EnvVarSpec {
        name: OMACHINE_SELF_OPS_OM_BIN,
        scope: "[self_ops]",
        default_hint: "<sibling om>",
        sensitive: false,
        description: "Explicit path to om CLI executable used by host self-ops supervision",
    },
    EnvVarSpec {
        name: OMACHINE_RECOVERY_KEY,
        scope: "identity",
        default_hint: "<unset>",
        sensitive: true,
        description: "Offline cold Recovery Key (om-rec-...) used exclusively by identity rotate-key",
    },
    EnvVarSpec {
        name: OMACHINE_RECOVERY_KEY_FILE,
        scope: "identity",
        default_hint: "<unset>",
        sensitive: false,
        description: "Optional 0600 file path receiving the first-boot Recovery Key instead of stdout",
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

/// Returns the current process working directory, if resolvable.
#[must_use]
pub fn current_working_dir() -> Option<PathBuf> {
    std::env::current_dir().ok()
}

/// Returns `true` when `NO_COLOR` is present in the process environment.
#[must_use]
pub fn is_no_color_set() -> bool {
    std::env::var_os(NO_COLOR).is_some()
}

/// Auto-detects [`ColorMode`] from `stdout` TTY state and the process `NO_COLOR` flag.
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(is_no_color_set())
}

/// Detects inline terminal graphics capability for crisp 1:1 QR rendering.
#[must_use]
pub fn detect_terminal_graphics(is_tty: bool) -> TerminalGraphics {
    detect_terminal_graphics_from(is_tty, process_var)
}

/// Returns `true` when `RUST_LOG` is explicitly set in the process environment.
#[must_use]
pub fn has_rust_log() -> bool {
    std::env::var_os(RUST_LOG).is_some()
}

/// Resolves the default host data directory (`$HOME/.o-machine-server`, `$USERPROFILE/.o-machine-server`, or `.o-machine-server`).
#[must_use]
pub fn default_data_dir() -> PathBuf {
    resolve_home_subdir_from(".o-machine-server", |key| std::env::var_os(key))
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
    host_env_status_snapshot_from(ENV_SPECS, lookup)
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
    if let Some(proxies) = lookup(OMACHINE_TRUSTED_PROXIES) {
        cfg.server.trusted_proxies = proxies
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(raw_rl) = lookup(OMACHINE_RATE_LIMIT_ENABLED) {
        cfg.server.rate_limit.enabled = parse_env_bool(OMACHINE_RATE_LIMIT_ENABLED, &raw_rl)?;
    }
    if let Some(raw_id) = lookup(OMACHINE_RATE_LIMIT_IDENTITY_PER_MIN) {
        cfg.server.rate_limit.identity_per_min =
            parse_env_u32(OMACHINE_RATE_LIMIT_IDENTITY_PER_MIN, &raw_id)?;
    }
    if let Some(raw_pair) = lookup(OMACHINE_RATE_LIMIT_PAIR_REDEEM_PER_MIN) {
        cfg.server.rate_limit.pair_redeem_per_min =
            parse_env_u32(OMACHINE_RATE_LIMIT_PAIR_REDEEM_PER_MIN, &raw_pair)?;
    }
    if let Some(raw_auth) = lookup(OMACHINE_RATE_LIMIT_AUTH_FAILURES_PER_MIN) {
        cfg.server.rate_limit.auth_failures_per_min =
            parse_env_u32(OMACHINE_RATE_LIMIT_AUTH_FAILURES_PER_MIN, &raw_auth)?;
    }
    apply_iroh_env_overrides(&mut cfg.server.iroh, &lookup)?;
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
    if let Some(arbiter_model) = lookup(OMACHINE_ARBITER_MODEL) {
        let trimmed = arbiter_model.trim();
        cfg.kernel.arbiter_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(raw_effort) = lookup(OMACHINE_DEFAULT_REASONING_EFFORT) {
        cfg.kernel.default_reasoning_effort =
            parse_env_reasoning_effort(OMACHINE_DEFAULT_REASONING_EFFORT, &raw_effort)?;
    }
    if let Some(raw_effort) = lookup(OMACHINE_BOT_REASONING_EFFORT) {
        cfg.kernel.bot_reasoning_effort =
            parse_env_reasoning_effort(OMACHINE_BOT_REASONING_EFFORT, &raw_effort)?;
    }
    if let Some(raw_effort) = lookup(OMACHINE_UTILITY_REASONING_EFFORT) {
        cfg.kernel.utility_reasoning_effort =
            parse_env_reasoning_effort(OMACHINE_UTILITY_REASONING_EFFORT, &raw_effort)?;
    }
    if let Some(raw_effort) = lookup(OMACHINE_ARBITER_REASONING_EFFORT) {
        cfg.kernel.arbiter_reasoning_effort =
            parse_env_reasoning_effort(OMACHINE_ARBITER_REASONING_EFFORT, &raw_effort)?;
    }
    if let Some(raw_days) = lookup(OMACHINE_TELEMETRY_RETENTION_DAYS) {
        cfg.kernel.telemetry_retention_days =
            parse_env_u32(OMACHINE_TELEMETRY_RETENTION_DAYS, &raw_days)?;
    }
    if let Some(raw_bool) = lookup(OMACHINE_DISCOVER_FROM_ENV) {
        cfg.oracle.discover_from_env = parse_env_bool(OMACHINE_DISCOVER_FROM_ENV, &raw_bool)?;
    }
    apply_extension_env_overrides(&mut cfg.extensions, &lookup)?;
    apply_self_ops_env_overrides(&mut cfg.self_ops, &lookup)?;
    Ok(())
}

fn apply_iroh_env_overrides(
    iroh: &mut crate::config::IrohSection,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if let Some(raw_iroh) = lookup(OMACHINE_IROH_ENABLED) {
        iroh.enabled = parse_env_bool(OMACHINE_IROH_ENABLED, &raw_iroh)?;
    }
    if let Some(raw_mode) = lookup(OMACHINE_IROH_RELAY_MODE) {
        iroh.relay_mode = raw_mode
            .parse::<proto::IrohRelayMode>()
            .map_err(|err| ServerError::Config(format!("{OMACHINE_IROH_RELAY_MODE}: {err}")))?;
    }
    if let Some(raw_urls) = lookup(OMACHINE_IROH_RELAY_URLS) {
        iroh.relay_urls = raw_urls
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(raw_pub) = lookup(OMACHINE_IROH_PUBLISH_DISCOVERY) {
        iroh.publish_discovery = parse_env_bool(OMACHINE_IROH_PUBLISH_DISCOVERY, &raw_pub)?;
    }
    Ok(())
}

fn apply_self_ops_env_overrides(
    self_ops: &mut crate::config::SelfOpsSection,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if let Some(raw_bool) = lookup(OMACHINE_SELF_OPS) {
        self_ops.enabled = parse_env_bool(OMACHINE_SELF_OPS, &raw_bool)?;
    }
    if let Some(raw_path) = lookup(OMACHINE_SELF_OPS_BIN) {
        let trimmed = raw_path.trim();
        self_ops.ops_bin = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
    }
    if let Some(raw_path) = lookup(OMACHINE_SELF_OPS_OM_BIN) {
        let trimmed = raw_path.trim();
        self_ops.om_bin = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
    }
    Ok(())
}

fn apply_extension_env_overrides(
    ext: &mut crate::config::ExtensionsSection,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if let Some(raw_hosts) = lookup(OMACHINE_EXT_ALLOWED_INSTALL_HOSTS) {
        ext.allowed_install_hosts = raw_hosts
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
    }
    if let Some(raw_policy) = lookup(OMACHINE_EXT_TRUST_POLICY) {
        ext.trust_policy = proto::ExtensionTrustPolicy::parse(&raw_policy)
            .map_err(|err| ServerError::Config(format!("{OMACHINE_EXT_TRUST_POLICY}: {err}")))?;
    }
    if let Some(raw_mb) = lookup(OMACHINE_EXT_MAX_SNAPSHOT_MB) {
        let mb: usize = raw_mb.trim().parse().map_err(|_| {
            ServerError::Config(format!(
                "invalid integer for {OMACHINE_EXT_MAX_SNAPSHOT_MB}='{raw_mb}'"
            ))
        })?;
        ext.max_snapshot_mb = mb;
    }
    Ok(())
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

fn parse_env_u32(key: &str, raw: &str) -> Result<u32> {
    raw.trim().parse::<u32>().map_err(|err| {
        ServerError::Config(format!("invalid integer '{}' for {key}: {err}", raw.trim()))
    })
}

fn parse_env_reasoning_effort(key: &str, raw: &str) -> Result<Option<ReasoningEffort>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<ReasoningEffort>()
        .map(Some)
        .map_err(|msg| ServerError::Config(format!("invalid {key}: {msg}")))
}

/// Redacted live status of one detected LLM provider credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEnvStatus {
    /// Canonical catalog provider identifier (e.g. `"openai"`, `"anthropic"`).
    pub provider_id: String,
    /// Human-readable provider display name.
    pub provider_name: String,
    /// Matched environment variable name (e.g. `"OPENAI_API_KEY"`).
    pub env_var: String,
    /// Provenance (`secrets.env` vs `process`).
    pub source: EnvSource,
    /// `true` when an entry in `secrets.env` explicitly overrides a non-empty ambient process env var.
    pub shadows_process_env: bool,
}

/// Single-track static credential overlay (`0600 secrets.env > ambient Process Env`), zeroized on drop.
///
/// Optional `staged_vars` take top priority exclusively during pre-save onboarding connectivity probes
/// so newly entered keys are verified before anything is written to disk.
#[derive(Clone, Default)]
pub struct SecretEnvOverlay {
    file_vars: BTreeMap<String, String>,
    staged_vars: BTreeMap<String, String>,
}

impl SecretEnvOverlay {
    /// Creates an empty overlay that resolves strictly against the process environment.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            file_vars: BTreeMap::new(),
            staged_vars: BTreeMap::new(),
        }
    }

    /// Loads `<data-dir>/secrets.env` when present (returning [`SecretEnvOverlay::empty`] if absent).
    ///
    /// On Unix, fails fast if `secrets.env` has group or other permission bits set (`mode & 0o077 != 0`),
    /// matching the `0600` security invariant enforced for `identity/signing.key`.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::empty());
        }
        verify_secret_file_permissions(path)?;
        let mut raw = fs::read_to_string(path).map_err(|err| {
            ServerError::Config(format!("failed to read '{}': {err}", path.display()))
        })?;
        let label = path.display().to_string();
        let parsed = Self::from_dotenv_str(&raw, &label);
        raw.zeroize();
        parsed
    }

    /// Parses an in-memory `.env` document into a [`SecretEnvOverlay`] (pure testable helper).
    pub fn from_dotenv_str(raw: &str, source_label: &str) -> Result<Self> {
        Ok(Self {
            file_vars: parse_secrets_env_str(raw, source_label)?,
            staged_vars: BTreeMap::new(),
        })
    }

    /// Returns a cloned overlay with staged in-memory entries layered above process & file vars.
    #[must_use]
    pub fn with_staged(&self, staged: &BTreeMap<String, String>) -> Self {
        let mut copy = self.clone();
        for (k, v) in staged {
            copy.staged_vars.insert(k.clone(), v.clone());
        }
        copy
    }

    /// Resolves `key` against `<data-dir>/secrets.env` and the ambient process environment.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        self.lookup_with_source(key).map(|(val, _)| val)
    }

    /// Resolves `key` alongside its [`EnvSource`] (`Staged > SecretsFile > Process`).
    #[must_use]
    pub fn lookup_with_source(&self, key: &str) -> Option<(String, EnvSource)> {
        self.lookup_with_source_using(key, process_var)
    }

    /// Pure testable resolution accepting an injectable process-environment lookup closure
    /// (`Staged > SecretsFile > Process`).
    #[must_use]
    pub fn lookup_with_source_using(
        &self,
        key: &str,
        process_lookup: impl Fn(&str) -> Option<String>,
    ) -> Option<(String, EnvSource)> {
        if let Some(val) = self.staged_vars.get(key)
            && !val.trim().is_empty()
        {
            return Some((val.clone(), EnvSource::Staged));
        }
        if let Some(val) = self.file_vars.get(key)
            && !val.trim().is_empty()
        {
            return Some((val.clone(), EnvSource::SecretsFile));
        }
        if let Some(val) = process_lookup(key)
            && !val.trim().is_empty()
        {
            return Some((val, EnvSource::Process));
        }
        None
    }

    /// Returns every catalog provider currently satisfied by `secrets.env` or ambient `Process Env`.
    #[must_use]
    pub fn provider_statuses(&self, catalog: &ModelCatalog) -> Vec<ProviderEnvStatus> {
        self.provider_statuses_with(catalog, process_var)
    }

    /// Pure testable variant of [`SecretEnvOverlay::provider_statuses`].
    #[must_use]
    pub fn provider_statuses_with(
        &self,
        catalog: &ModelCatalog,
        process_lookup: impl Fn(&str) -> Option<String>,
    ) -> Vec<ProviderEnvStatus> {
        let mut statuses = Vec::new();
        for provider in catalog.providers() {
            if let Some((env_var, source)) = provider.env.iter().find_map(|var| {
                self.lookup_with_source_using(var, &process_lookup)
                    .map(|(_, src)| (var.clone(), src))
            }) {
                let shadows_process_env = source == EnvSource::SecretsFile
                    && process_lookup(&env_var).is_some_and(|val| !val.trim().is_empty());
                statuses.push(ProviderEnvStatus {
                    provider_id: provider.id.clone(),
                    provider_name: provider.name.clone(),
                    env_var,
                    source,
                    shadows_process_env,
                });
            }
        }
        statuses
    }

    /// Returns the sorted list of variable names currently present in `secrets.env`.
    #[must_use]
    pub fn file_keys(&self) -> Vec<&str> {
        self.file_vars.keys().map(String::as_str).collect()
    }
}

/// Sanitized environment snapshot injected into [`crate::extensions::ExtensionHost`].
///
/// Contains strictly allowlisted safe OS baseline variables plus a filtered ambient lookup table
/// exclusively for manifest-declared `runtime.pass_env` entries; NEVER reads `secrets.env` and
/// strips all `OMACHINE_*`, dynamic linker (`LD_*`/`DYLD_*`), and high-risk credential variables
/// at capture time, zeroizing all values on drop.
#[derive(Clone, Default)]
pub struct ExtensionHostEnv {
    baseline: BTreeMap<String, String>,
    pass_env_pool: BTreeMap<String, String>,
}

impl ExtensionHostEnv {
    /// Constructs an [`ExtensionHostEnv`] from explicit baseline and pass-through maps (testable).
    ///
    /// Forbidden keys (`OMACHINE_*`, `LD_*`/`DYLD_*`, `*_API_KEY`, `*_SECRET*`, `*_TOKEN`,
    /// `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, etc.) are stripped immediately so they are
    /// never retained in memory.
    #[must_use]
    pub fn new(
        baseline: BTreeMap<String, String>,
        pass_env_pool: BTreeMap<String, String>,
    ) -> Self {
        let filtered_pool = pass_env_pool
            .into_iter()
            .filter(|(k, _)| !k.starts_with(OMACHINE_ENV_PREFIX) && !is_forbidden_pass_env_key(k))
            .collect();
        Self {
            baseline,
            pass_env_pool: filtered_pool,
        }
    }

    /// Computes the exact clean environment map for a child extension declaring `pass_env`.
    #[must_use]
    pub fn env_for_extension(&self, pass_env: &[String]) -> BTreeMap<String, String> {
        let mut out = self.baseline.clone();
        for key in pass_env {
            if !key.starts_with(OMACHINE_ENV_PREFIX)
                && !is_forbidden_pass_env_key(key)
                && let Some(val) = self.pass_env_pool.get(key)
            {
                out.insert(key.clone(), val.clone());
            }
        }
        out
    }
}

impl Drop for ExtensionHostEnv {
    fn drop(&mut self) {
        for val in self.baseline.values_mut() {
            val.zeroize();
        }
        for val in self.pass_env_pool.values_mut() {
            val.zeroize();
        }
    }
}

impl fmt::Debug for ExtensionHostEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionHostEnv")
            .field(
                "baseline_keys",
                &self.baseline.keys().collect::<Vec<&String>>(),
            )
            .field("pass_env_pool_count", &self.pass_env_pool.len())
            .finish()
    }
}

/// Captures a sanitized [`ExtensionHostEnv`] strictly inside `apps/server/src/env.rs`.
///
/// Explicitly never reads `<data-dir>/secrets.env` and excludes all `OMACHINE_*`, dynamic linker,
/// and sensitive credential environment variables at collection time.
#[must_use]
pub fn build_extension_host_env() -> ExtensionHostEnv {
    build_extension_host_env_from(std::env::vars())
}

/// Returns the parent directory of the running `oms` executable when resolvable.
#[must_use]
pub fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
}

/// Pure testable builder for [`ExtensionHostEnv`] from an explicit `(key, value)` iterator.
#[must_use]
pub fn build_extension_host_env_from<I>(vars: I) -> ExtensionHostEnv
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut baseline = BTreeMap::new();
    let mut pass_env_pool = BTreeMap::new();
    for (k, v) in vars {
        if k.starts_with(OMACHINE_ENV_PREFIX) || is_forbidden_pass_env_key(&k) {
            continue;
        }
        if SAFE_CHILD_BASELINE_ENV_KEYS.contains(&k.as_str()) {
            baseline.insert(k.clone(), v.clone());
        }
        pass_env_pool.insert(k, v);
    }
    #[cfg(target_os = "linux")]
    {
        // Cap glibc per-thread arenas and lower the mmap threshold for supervised extensions so
        // freed >=128 KiB native buffers (e.g. ONNX inference tensors) return to the OS promptly.
        baseline
            .entry("MALLOC_ARENA_MAX".to_owned())
            .or_insert_with(|| "2".to_owned());
        baseline
            .entry("MALLOC_MMAP_THRESHOLD_".to_owned())
            .or_insert_with(|| "131072".to_owned());
    }
    ExtensionHostEnv::new(baseline, pass_env_pool)
}

impl Drop for SecretEnvOverlay {
    fn drop(&mut self) {
        for val in self.file_vars.values_mut() {
            val.zeroize();
        }
        for val in self.staged_vars.values_mut() {
            val.zeroize();
        }
    }
}

impl fmt::Debug for SecretEnvOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretEnvOverlay")
            .field("file_keys", &self.file_vars.keys().collect::<Vec<_>>())
            .field("staged_keys", &self.staged_vars.keys().collect::<Vec<_>>())
            .finish()
    }
}
