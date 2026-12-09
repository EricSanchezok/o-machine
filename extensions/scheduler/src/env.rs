// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-scheduler` (`oms-ext-scheduler`
//! and `om-scheduler`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/scheduler/src/` permitted to access `std::env`
//!   (enforced by `scripts/verify-rust-hygiene.mjs`).
//! - In `oms`-supervised mode, runtime knobs come from host-managed declarative `[config]`
//!   (`LiveExtensionConfig`). `OMACHINE_SCHEDULER_*` env vars apply strictly as standalone/sidecar
//!   fallbacks when no host config snapshot is present (`revision == 0`).

#[cfg(feature = "host")]
use std::path::PathBuf;

pub use host::env::EnvVarSpec;
#[cfg(feature = "client")]
pub use host::extension::{
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE,
    OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
};
#[cfg(feature = "client")]
use host::theme::{ColorMode, detect_color_mode_from};
#[cfg(feature = "client")]
pub use sdk::cli::CLI_ENV_SPECS;
#[cfg(feature = "host")]
pub use sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv};

use crate::config::SchedulerRuntimeConfig;
use crate::contract::{Result, SchedulerError};

/// Standalone / sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_SCHEDULER_ENDPOINT: &str = "OMACHINE_SCHEDULER_ENDPOINT";
/// Standalone / sidecar bearer token with `PlaneAccess::EXTENSION`.
pub const OMACHINE_SCHEDULER_TOKEN: &str = "OMACHINE_SCHEDULER_TOKEN";
/// Standalone / sidecar path to a non-world-readable bearer token file.
pub const OMACHINE_SCHEDULER_TOKEN_FILE: &str = "OMACHINE_SCHEDULER_TOKEN_FILE";
/// Explicitly permit connecting to non-loopback plaintext `http://`/`ws://`.
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / sidecar authoritative `SourceId` bound to the bearer token (default `"ext:scheduler"`).
pub const OMACHINE_SCHEDULER_SOURCE_ID: &str = "OMACHINE_SCHEDULER_SOURCE_ID";
/// Standalone / sidecar private data directory holding `scheduler.db`.
pub const OMACHINE_SCHEDULER_DATA_DIR: &str = "OMACHINE_SCHEDULER_DATA_DIR";
/// Fallback IANA timezone override (empty = auto-detect host system timezone).
pub const OMACHINE_SCHEDULER_DEFAULT_TIMEZONE: &str = "OMACHINE_SCHEDULER_DEFAULT_TIMEZONE";
/// Fallback quiet-hours enabled boolean (`true` / `false`).
pub const OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED: &str = "OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED";
/// Fallback quiet-hours start wall-clock (`HH:MM`).
pub const OMACHINE_SCHEDULER_QUIET_HOURS_START: &str = "OMACHINE_SCHEDULER_QUIET_HOURS_START";
/// Fallback quiet-hours end wall-clock (`HH:MM`).
pub const OMACHINE_SCHEDULER_QUIET_HOURS_END: &str = "OMACHINE_SCHEDULER_QUIET_HOURS_END";
/// Fallback proactive Heartbeat enabled boolean (`true` / `false`).
pub const OMACHINE_SCHEDULER_HEARTBEAT_ENABLED: &str = "OMACHINE_SCHEDULER_HEARTBEAT_ENABLED";
/// Fallback Heartbeat 5-field cron expression.
pub const OMACHINE_SCHEDULER_HEARTBEAT_CRON: &str = "OMACHINE_SCHEDULER_HEARTBEAT_CRON";
/// Fallback Heartbeat idle inactivity skip threshold in days (`0..=365`).
pub const OMACHINE_SCHEDULER_HEARTBEAT_SKIP_IF_IDLE_DAYS: &str =
    "OMACHINE_SCHEDULER_HEARTBEAT_SKIP_IF_IDLE_DAYS";
/// Fallback custom Heartbeat triage prompt override.
pub const OMACHINE_SCHEDULER_HEARTBEAT_PROMPT: &str = "OMACHINE_SCHEDULER_HEARTBEAT_PROMPT";
/// Fallback minimum interval floor in seconds (`10..=3600`).
pub const OMACHINE_SCHEDULER_MIN_INTERVAL_SECS: &str = "OMACHINE_SCHEDULER_MIN_INTERVAL_SECS";
/// Fallback misfire grace window in seconds (`0..=86400`).
pub const OMACHINE_SCHEDULER_DEFAULT_MISFIRE_GRACE_SECS: &str =
    "OMACHINE_SCHEDULER_DEFAULT_MISFIRE_GRACE_SECS";
/// Fallback circuit-breaker consecutive failure threshold (`1..=50`).
pub const OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD: &str =
    "OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD";

/// Standalone and fallback environment variable descriptors for `om-ext-scheduler`.
pub const SCHEDULER_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_ENDPOINT,
        scope: "scheduler.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_TOKEN,
        scope: "scheduler.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Bearer token with PlaneAccess::EXTENSION for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_TOKEN_FILE,
        scope: "scheduler.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to non-world-readable bearer token file for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "scheduler.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// to non-loopback endpoints",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_SOURCE_ID,
        scope: "scheduler.sidecar",
        default_hint: "ext:scheduler",
        sensitive: false,
        description: "Authoritative SourceId bound to the bearer token in standalone mode",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_DATA_DIR,
        scope: "scheduler.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_DATA_DIR>",
        sensitive: false,
        description: "Private data directory storing scheduler.db",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_DEFAULT_TIMEZONE,
        scope: "scheduler.fallback",
        default_hint: "<host system timezone>",
        sensitive: false,
        description: "Fallback default IANA timezone when host declarative config is unavailable",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED,
        scope: "scheduler.fallback",
        default_hint: "true",
        sensitive: false,
        description: "Fallback quiet-hours toggle for Foreground notifications",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_QUIET_HOURS_START,
        scope: "scheduler.fallback",
        default_hint: "23:00",
        sensitive: false,
        description: "Fallback quiet-hours start wall-clock (HH:MM)",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_QUIET_HOURS_END,
        scope: "scheduler.fallback",
        default_hint: "08:00",
        sensitive: false,
        description: "Fallback quiet-hours end wall-clock (HH:MM)",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_HEARTBEAT_ENABLED,
        scope: "scheduler.fallback",
        default_hint: "true",
        sensitive: false,
        description: "Fallback toggle for the managed proactive Heartbeat job",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_HEARTBEAT_CRON,
        scope: "scheduler.fallback",
        default_hint: "0 9,14,20 * * *",
        sensitive: false,
        description: "Fallback 5-field cron schedule for the managed proactive Heartbeat",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_HEARTBEAT_SKIP_IF_IDLE_DAYS,
        scope: "scheduler.fallback",
        default_hint: "7",
        sensitive: false,
        description: "Fallback inactivity cutoff in days for skipping Heartbeat (0 disables)",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_HEARTBEAT_PROMPT,
        scope: "scheduler.fallback",
        default_hint: "<built-in five-step proactive triage protocol>",
        sensitive: false,
        description: "Fallback custom prompt override for the managed proactive Heartbeat",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_MIN_INTERVAL_SECS,
        scope: "scheduler.fallback",
        default_hint: "60",
        sensitive: false,
        description: "Fallback hard minimum interval floor in seconds (10..=3600)",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_DEFAULT_MISFIRE_GRACE_SECS,
        scope: "scheduler.fallback",
        default_hint: "300",
        sensitive: false,
        description: "Fallback misfire grace window in seconds (0..=86400)",
    },
    EnvVarSpec {
        name: OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD,
        scope: "scheduler.fallback",
        default_hint: "5",
        sensitive: false,
        description: "Fallback consecutive failure threshold before auto-pausing (1..=50)",
    },
];

#[cfg(all(feature = "host", feature = "client"))]
const COMBINED_ENV_SPECS: [EnvVarSpec;
    DAEMON_ENV_SPECS.len() + SCHEDULER_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2] = {
    const fn str_eq(a: &str, b: &str) -> bool {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len() != bb.len() {
            return false;
        }
        let mut i = 0;
        while i < ab.len() {
            if ab[i] != bb[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let mut out = [EnvVarSpec {
        name: "",
        scope: "",
        default_hint: "",
        sensitive: false,
        description: "",
    };
        DAEMON_ENV_SPECS.len() + SCHEDULER_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2];
    let mut idx = 0;
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < SCHEDULER_ENV_SPECS.len() {
        out[idx] = SCHEDULER_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    let mut k = 0;
    while k < CLI_ENV_SPECS.len() {
        let name = CLI_ENV_SPECS[k].name;
        if !str_eq(name, OMACHINE_ALLOW_INSECURE_HTTP)
            && !str_eq(name, host::extension::OMACHINE_EXT_ID)
        {
            out[idx] = CLI_ENV_SPECS[k];
            idx += 1;
        }
        k += 1;
    }
    out
};

#[cfg(all(feature = "host", not(feature = "client")))]
const HOST_ONLY_ENV_SPECS: [EnvVarSpec; DAEMON_ENV_SPECS.len() + SCHEDULER_ENV_SPECS.len()] = {
    let mut out = [EnvVarSpec {
        name: "",
        scope: "",
        default_hint: "",
        sensitive: false,
        description: "",
    }; DAEMON_ENV_SPECS.len() + SCHEDULER_ENV_SPECS.len()];
    let mut idx = 0;
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < SCHEDULER_ENV_SPECS.len() {
        out[idx] = SCHEDULER_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    out
};

/// Authoritative registry of every environment variable read by `om-ext-scheduler`.
#[cfg(all(feature = "host", feature = "client"))]
pub const ENV_SPECS: &[EnvVarSpec] = &COMBINED_ENV_SPECS;
/// Authoritative registry of every environment variable read by `oms-ext-scheduler`.
#[cfg(all(feature = "host", not(feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &HOST_ONLY_ENV_SPECS;
/// Authoritative registry of every environment variable read by `om-scheduler`.
#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[EnvVarSpec] = CLI_ENV_SPECS;
/// Empty fallback registry when compiled without binary features.
#[cfg(not(any(feature = "host", feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &[];

/// Pure parser building a fallback [`SchedulerRuntimeConfig`] from an injectable lookup closure.
pub fn load_fallback_config_from<F>(mut lookup: F) -> Result<SchedulerRuntimeConfig>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut cfg = SchedulerRuntimeConfig::default();

    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_DEFAULT_TIMEZONE) {
        cfg.default_timezone = Some(raw);
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED) {
        cfg.quiet_hours_enabled = parse_bool(&raw, OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED)?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_QUIET_HOURS_START) {
        cfg.quiet_hours_start = raw;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_QUIET_HOURS_END) {
        cfg.quiet_hours_end = raw;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_HEARTBEAT_ENABLED) {
        cfg.heartbeat_enabled = parse_bool(&raw, OMACHINE_SCHEDULER_HEARTBEAT_ENABLED)?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_HEARTBEAT_CRON) {
        cfg.heartbeat_cron = raw;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_HEARTBEAT_SKIP_IF_IDLE_DAYS) {
        cfg.heartbeat_skip_if_idle_days = raw.parse::<u32>().map_err(|_| {
            SchedulerError::InvalidArgument(format!(
                "invalid {OMACHINE_SCHEDULER_HEARTBEAT_SKIP_IF_IDLE_DAYS}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_HEARTBEAT_PROMPT) {
        cfg.heartbeat_prompt = Some(raw);
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_MIN_INTERVAL_SECS) {
        cfg.min_interval_secs = raw.parse::<u64>().map_err(|_| {
            SchedulerError::InvalidArgument(format!(
                "invalid {OMACHINE_SCHEDULER_MIN_INTERVAL_SECS}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_DEFAULT_MISFIRE_GRACE_SECS) {
        cfg.default_misfire_grace_secs = raw.parse::<u64>().map_err(|_| {
            SchedulerError::InvalidArgument(format!(
                "invalid {OMACHINE_SCHEDULER_DEFAULT_MISFIRE_GRACE_SECS}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD) {
        cfg.circuit_breaker_threshold = raw.parse::<u32>().map_err(|_| {
            SchedulerError::InvalidArgument(format!(
                "invalid {OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD}: '{raw}'"
            ))
        })?;
    }

    cfg.validate()?;
    Ok(cfg)
}

/// Captures fallback [`SchedulerRuntimeConfig`] from the live OS process environment.
#[cfg(feature = "host")]
pub fn load_fallback_config() -> Result<SchedulerRuntimeConfig> {
    load_fallback_config_from(|key| std::env::var(key).ok())
}

/// Initializes `RUST_LOG`-aware stderr tracing for `oms-ext-scheduler` via [`sdk::daemon`].
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| (key == "RUST_LOG").then(|| "info".to_owned()))
    });
}

/// Loads `oms ExtensionHost`-injected `OMACHINE_EXT_*` variables when running in supervised mode.
#[cfg(feature = "host")]
pub fn try_load_supervised_env() -> std::result::Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

/// Returns `true` when `OMACHINE_EXT_ENDPOINT` is present in the process environment.
#[cfg(feature = "host")]
#[must_use]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
}

/// Resolves the default standalone data directory when `--data-dir` and `OMACHINE_SCHEDULER_DATA_DIR`
/// are omitted.
#[cfg(feature = "host")]
#[must_use]
pub fn default_data_dir() -> PathBuf {
    resolve_default_data_dir_from(|key| std::env::var(key).ok(), &std::env::temp_dir())
}

/// Pure resolver for the default standalone data directory outside `/tmp` when XDG/HOME is set.
#[cfg(feature = "host")]
#[must_use]
pub fn resolve_default_data_dir_from<F>(
    mut lookup: F,
    fallback_temp_dir: &std::path::Path,
) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    for var in ["XDG_DATA_HOME", "XDG_STATE_HOME"] {
        if let Some(dir) = non_empty(&mut lookup, var) {
            return PathBuf::from(dir).join("om-ext-scheduler");
        }
    }
    if let Some(home) = non_empty(&mut lookup, "HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("om-ext-scheduler");
    }
    fallback_temp_dir.join("om-ext-scheduler")
}

/// Auto-detects [`ColorMode`] for `om-scheduler` from `stdout` TTY state and `NO_COLOR`.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(std::env::var_os(host::env::NO_COLOR).is_some())
}

/// Returns `true` when `om` propagated `OMACHINE_JSON=1` (or `"true"` / `"yes"`).
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}

fn non_empty<F>(lookup: &mut F, key: &str) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    lookup(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_bool(raw: &str, name: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(SchedulerError::InvalidArgument(format!(
            "invalid boolean {name}: '{raw}'"
        ))),
    }
}
