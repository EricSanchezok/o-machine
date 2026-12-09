// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-realtime` (`oms-ext-realtime`
//! and `om-realtime`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/realtime/src/` permitted to access
//!   `std::env` (enforced deterministically by `scripts/verify-rust-hygiene.mjs`).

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
#[cfg(feature = "host")]
use zeroize::Zeroizing;

#[cfg(feature = "host")]
use crate::config::{
    MAX_DEPARTURE_TIMEOUT_SECS, MAX_EMPTY_TIMEOUT_SECS, MAX_FLOOR_LEASE_SECS,
    MAX_RECONCILE_INTERVAL_SECS, MAX_SESSION_MAX_SECS, MAX_TOKEN_TTL_SECS,
    MIN_DEPARTURE_TIMEOUT_SECS, MIN_EMPTY_TIMEOUT_SECS, MIN_FLOOR_LEASE_SECS,
    MIN_RECONCILE_INTERVAL_SECS, MIN_SESSION_MAX_SECS, MIN_TOKEN_TTL_SECS, RealtimeRuntimeConfig,
};
#[cfg(feature = "host")]
use crate::contract::{RealtimeError, RealtimeProviderKind, Result};

/// Standalone / Sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_REALTIME_ENDPOINT: &str = "OMACHINE_REALTIME_ENDPOINT";
/// Standalone / Sidecar bearer token with Extension Plane access (`planes.extension = true`).
pub const OMACHINE_REALTIME_TOKEN: &str = "OMACHINE_REALTIME_TOKEN";
/// Standalone / Sidecar path to a non-world-readable bearer token file (Docker/K8s/systemd).
pub const OMACHINE_REALTIME_TOKEN_FILE: &str = "OMACHINE_REALTIME_TOKEN_FILE";
/// Explicitly permit plaintext `http://`/`ws://` connections to non-loopback O-Machine endpoints.
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / Sidecar authoritative `SourceId` bound to the bearer token (default `"ext:realtime"`).
pub const OMACHINE_REALTIME_SOURCE_ID: &str = "OMACHINE_REALTIME_SOURCE_ID";
/// Standalone fallback SFU provider kind (`"livekit"`).
pub const OMACHINE_REALTIME_PROVIDER: &str = "OMACHINE_REALTIME_PROVIDER";
/// Standalone fallback public SFU WebSocket URL (`wss://...` or `ws://...`).
pub const OMACHINE_REALTIME_SERVER_URL: &str = "OMACHINE_REALTIME_SERVER_URL";
/// Standalone fallback internal `RoomService` HTTP(S) URL override.
pub const OMACHINE_REALTIME_API_URL: &str = "OMACHINE_REALTIME_API_URL";
/// Standalone fallback `LiveKit` API key.
pub const OMACHINE_REALTIME_API_KEY: &str = "OMACHINE_REALTIME_API_KEY";
/// Standalone fallback `LiveKit` API secret.
pub const OMACHINE_REALTIME_API_SECRET: &str = "OMACHINE_REALTIME_API_SECRET";
/// Standalone fallback `JoinOffer` token TTL in seconds (`30..=600`).
pub const OMACHINE_REALTIME_TOKEN_TTL_SECS: &str = "OMACHINE_REALTIME_TOKEN_TTL_SECS";
/// Standalone fallback SFU `empty_timeout` in seconds (`10..=3600`).
pub const OMACHINE_REALTIME_EMPTY_TIMEOUT_SECS: &str = "OMACHINE_REALTIME_EMPTY_TIMEOUT_SECS";
/// Standalone fallback SFU `departure_timeout` in seconds (`5..=600`).
pub const OMACHINE_REALTIME_DEPARTURE_TIMEOUT_SECS: &str =
    "OMACHINE_REALTIME_DEPARTURE_TIMEOUT_SECS";
/// Standalone fallback hard maximum session duration in seconds (`60..=86400`).
pub const OMACHINE_REALTIME_SESSION_MAX_SECS: &str = "OMACHINE_REALTIME_SESSION_MAX_SECS";
/// Standalone fallback Floor Control lease TTL in seconds (`10..=3600`).
pub const OMACHINE_REALTIME_FLOOR_LEASE_SECS: &str = "OMACHINE_REALTIME_FLOOR_LEASE_SECS";
/// Standalone fallback periodic `ListRooms` reconciliation interval in seconds (`10..=600`).
pub const OMACHINE_REALTIME_RECONCILE_INTERVAL_SECS: &str =
    "OMACHINE_REALTIME_RECONCILE_INTERVAL_SECS";

/// Authoritative environment variable descriptors for `om-ext-realtime`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_REALTIME_ENDPOINT,
        scope: "realtime.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone realtime sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_TOKEN,
        scope: "realtime.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Bearer token with Extension Plane access for standalone realtime sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_TOKEN_FILE,
        scope: "realtime.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to non-world-readable bearer token file (e.g. /run/secrets/realtime_token)",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "realtime.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// to non-loopback O-Machine endpoints",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_SOURCE_ID,
        scope: "realtime.sidecar",
        default_hint: "ext:realtime",
        sensitive: false,
        description: "Authoritative SourceId bound to the realtime extension token",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_PROVIDER,
        scope: "realtime.config",
        default_hint: "livekit",
        sensitive: false,
        description: "Standalone fallback SFU provider kind (overridden by declarative [config])",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_SERVER_URL,
        scope: "realtime.config",
        default_hint: "<unset>",
        sensitive: false,
        description: "Standalone fallback public SFU WebSocket URL (wss://... or ws://...)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_API_URL,
        scope: "realtime.config",
        default_hint: "<derived from server_url>",
        sensitive: false,
        description: "Standalone fallback internal RoomService HTTP(S) base URL",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_API_KEY,
        scope: "realtime.config",
        default_hint: "<unset>",
        sensitive: true,
        description: "Standalone fallback LiveKit API key",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_API_SECRET,
        scope: "realtime.config",
        default_hint: "<unset>",
        sensitive: true,
        description: "Standalone fallback LiveKit API secret (prefer host ext.vault in supervised mode)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_TOKEN_TTL_SECS,
        scope: "realtime.config",
        default_hint: "120",
        sensitive: false,
        description: "Standalone fallback JoinOffer JWT TTL in seconds (30..=600)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_EMPTY_TIMEOUT_SECS,
        scope: "realtime.config",
        default_hint: "60",
        sensitive: false,
        description: "Standalone fallback SFU empty room timeout in seconds (10..=3600)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_DEPARTURE_TIMEOUT_SECS,
        scope: "realtime.config",
        default_hint: "15",
        sensitive: false,
        description: "Standalone fallback SFU departure timeout in seconds (5..=600)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_SESSION_MAX_SECS,
        scope: "realtime.config",
        default_hint: "3600",
        sensitive: false,
        description: "Standalone fallback hard maximum session duration in seconds (60..=86400)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_FLOOR_LEASE_SECS,
        scope: "realtime.config",
        default_hint: "120",
        sensitive: false,
        description: "Standalone fallback Floor Control lease TTL in seconds (10..=3600)",
    },
    EnvVarSpec {
        name: OMACHINE_REALTIME_RECONCILE_INTERVAL_SECS,
        scope: "realtime.config",
        default_hint: "30",
        sensitive: false,
        description: "Standalone fallback periodic ListRooms reconciliation interval in seconds (10..=600)",
    },
];

/// Returns `true` when `oms ExtensionHost` injected `OMACHINE_EXT_*` runtime variables.
#[cfg(feature = "host")]
#[must_use]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
}

/// Loads `oms ExtensionHost`-injected `OMACHINE_EXT_*` runtime variables when present.
#[cfg(feature = "host")]
pub fn try_load_supervised_env() -> std::result::Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

/// Initializes structured daemon tracing for `oms-ext-realtime`.
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

/// Loads standalone fallback configuration from `OMACHINE_REALTIME_*` environment variables.
#[cfg(feature = "host")]
pub fn load_fallback_config() -> Result<RealtimeRuntimeConfig> {
    load_fallback_config_from(|key| std::env::var(key).ok())
}

/// Pure testable parser loading [`RealtimeRuntimeConfig`] from a caller-provided env lookup.
#[cfg(feature = "host")]
pub fn load_fallback_config_from<F>(lookup: F) -> Result<RealtimeRuntimeConfig>
where
    F: Fn(&str) -> Option<String>,
{
    let mut cfg = RealtimeRuntimeConfig::default();

    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_PROVIDER) {
        cfg.provider = RealtimeProviderKind::parse(&raw)?;
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_SERVER_URL) {
        cfg.server_url = Some(raw.trim_end_matches('/').to_owned());
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_API_URL) {
        cfg.api_url = Some(raw.trim_end_matches('/').to_owned());
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_API_KEY) {
        cfg.api_key = Some(raw);
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_API_SECRET) {
        cfg.api_secret = Some(Zeroizing::new(raw));
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_TOKEN_TTL_SECS) {
        cfg.token_ttl_secs = parse_u64_bounded(
            OMACHINE_REALTIME_TOKEN_TTL_SECS,
            &raw,
            MIN_TOKEN_TTL_SECS,
            MAX_TOKEN_TTL_SECS,
        )?;
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_EMPTY_TIMEOUT_SECS) {
        cfg.default_empty_timeout_secs = parse_u32_bounded(
            OMACHINE_REALTIME_EMPTY_TIMEOUT_SECS,
            &raw,
            MIN_EMPTY_TIMEOUT_SECS,
            MAX_EMPTY_TIMEOUT_SECS,
        )?;
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_DEPARTURE_TIMEOUT_SECS) {
        cfg.default_departure_timeout_secs = parse_u32_bounded(
            OMACHINE_REALTIME_DEPARTURE_TIMEOUT_SECS,
            &raw,
            MIN_DEPARTURE_TIMEOUT_SECS,
            MAX_DEPARTURE_TIMEOUT_SECS,
        )?;
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_SESSION_MAX_SECS) {
        cfg.default_session_max_secs = parse_u64_bounded(
            OMACHINE_REALTIME_SESSION_MAX_SECS,
            &raw,
            MIN_SESSION_MAX_SECS,
            MAX_SESSION_MAX_SECS,
        )?;
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_FLOOR_LEASE_SECS) {
        cfg.default_floor_lease_secs = parse_u64_bounded(
            OMACHINE_REALTIME_FLOOR_LEASE_SECS,
            &raw,
            MIN_FLOOR_LEASE_SECS,
            MAX_FLOOR_LEASE_SECS,
        )?;
    }
    if let Some(raw) = non_empty(&lookup, OMACHINE_REALTIME_RECONCILE_INTERVAL_SECS) {
        cfg.reconcile_interval_secs = parse_u64_bounded(
            OMACHINE_REALTIME_RECONCILE_INTERVAL_SECS,
            &raw,
            MIN_RECONCILE_INTERVAL_SECS,
            MAX_RECONCILE_INTERVAL_SECS,
        )?;
    }

    cfg.validate()?;
    Ok(cfg)
}

#[cfg(feature = "host")]
fn non_empty<F: Fn(&str) -> Option<String>>(lookup: &F, key: &str) -> Option<String> {
    lookup(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[cfg(feature = "host")]
fn parse_u64_bounded(name: &str, raw: &str, min: u64, max: u64) -> Result<u64> {
    let val: u64 = raw.parse().map_err(|_| {
        RealtimeError::InvalidArgument(format!("invalid integer for {name}: '{raw}'"))
    })?;
    if !(min..=max).contains(&val) {
        return Err(RealtimeError::InvalidArgument(format!(
            "{name} value {val} out of bounds ({min}..={max})"
        )));
    }
    Ok(val)
}

#[cfg(feature = "host")]
fn parse_u32_bounded(name: &str, raw: &str, min: u32, max: u32) -> Result<u32> {
    let val: u32 = raw.parse().map_err(|_| {
        RealtimeError::InvalidArgument(format!("invalid integer for {name}: '{raw}'"))
    })?;
    if !(min..=max).contains(&val) {
        return Err(RealtimeError::InvalidArgument(format!(
            "{name} value {val} out of bounds ({min}..={max})"
        )));
    }
    Ok(val)
}

/// Returns `true` when the O-Machine CLI JSON output environment variable is active.
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    std::env::var(OMACHINE_CLI_ENV_JSON)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Detects terminal color preference for `om-realtime` CLI output.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_cli_color_mode() -> ColorMode {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    detect_color_mode_from(no_color)
}
