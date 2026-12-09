// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed hot-reloadable runtime configuration for `om-ext-realtime`.
//!
//! Single-track precedence:
//! 1. Host-managed declarative `[config]` snapshot ([`ExtensionConfigSnapshot`]) whenever
//!    `!snapshot.extension_id.is_empty()` (authoritative in `oms`-supervised mode, with `api_secret`
//!    decrypted strictly from `oms` AEAD `ext.vault`).
//! 2. Standalone/sidecar fallback (`RealtimeRuntimeConfig` parsed by [`crate::env`]) when running
//!    unmanaged without an `ExtensionHost` config snapshot.

use std::fmt;

use proto::ExtensionConfigSnapshot;
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use crate::contract::{
    CONFIG_KEY_API_KEY, CONFIG_KEY_API_SECRET, CONFIG_KEY_API_URL,
    CONFIG_KEY_DEFAULT_DEPARTURE_TIMEOUT_SECS, CONFIG_KEY_DEFAULT_EMPTY_TIMEOUT_SECS,
    CONFIG_KEY_DEFAULT_FLOOR_LEASE_SECS, CONFIG_KEY_DEFAULT_SESSION_MAX_SECS, CONFIG_KEY_PROVIDER,
    CONFIG_KEY_RECONCILE_INTERVAL_SECS, CONFIG_KEY_SERVER_URL, CONFIG_KEY_TOKEN_TTL_SECS,
    RealtimeError, RealtimeProviderKind, Result,
};

/// Default `JoinOffer` token TTL (`120` seconds).
pub const DEFAULT_TOKEN_TTL_SECS: u64 = 120;
/// Minimum permitted token TTL (`30` seconds).
pub const MIN_TOKEN_TTL_SECS: u64 = 30;
/// Maximum permitted token TTL (`600` seconds).
pub const MAX_TOKEN_TTL_SECS: u64 = 600;

/// Default SFU `empty_timeout` (`60` seconds).
pub const DEFAULT_EMPTY_TIMEOUT_SECS: u32 = 60;
/// Minimum SFU `empty_timeout` (`10` seconds).
pub const MIN_EMPTY_TIMEOUT_SECS: u32 = 10;
/// Maximum SFU `empty_timeout` (`3_600` seconds).
pub const MAX_EMPTY_TIMEOUT_SECS: u32 = 3_600;

/// Default SFU `departure_timeout` (`15` seconds).
pub const DEFAULT_DEPARTURE_TIMEOUT_SECS: u32 = 15;
/// Minimum SFU `departure_timeout` (`5` seconds).
pub const MIN_DEPARTURE_TIMEOUT_SECS: u32 = 5;
/// Maximum SFU `departure_timeout` (`600` seconds).
pub const MAX_DEPARTURE_TIMEOUT_SECS: u32 = 600;

/// Default hard server-side maximum session duration (`3_600` seconds).
pub const DEFAULT_SESSION_MAX_SECS: u64 = 3_600;
/// Minimum hard maximum session duration (`60` seconds).
pub const MIN_SESSION_MAX_SECS: u64 = 60;
/// Maximum hard maximum session duration (`86_400` seconds).
pub const MAX_SESSION_MAX_SECS: u64 = 86_400;

/// Default Floor Control lease duration (`120` seconds).
pub const DEFAULT_FLOOR_LEASE_SECS: u64 = 120;
/// Minimum Floor Control lease duration (`10` seconds).
pub const MIN_FLOOR_LEASE_SECS: u64 = 10;
/// Maximum Floor Control lease duration (`3_600` seconds).
pub const MAX_FLOOR_LEASE_SECS: u64 = 3_600;

/// Default periodic `ListRooms` reconciliation cadence (`30` seconds).
pub const DEFAULT_RECONCILE_INTERVAL_SECS: u64 = 30;
/// Minimum reconciliation cadence (`10` seconds).
pub const MIN_RECONCILE_INTERVAL_SECS: u64 = 10;
/// Maximum reconciliation cadence (`600` seconds).
pub const MAX_RECONCILE_INTERVAL_SECS: u64 = 600;

/// Validated runtime configuration governing `oms-ext-realtime`.
///
/// Implements manual redacted [`fmt::Debug`] and zeroizes `api_secret` on drop.
#[derive(Clone)]
pub struct RealtimeRuntimeConfig {
    /// SFU provider kind (default `Livekit`).
    pub provider: RealtimeProviderKind,
    /// Public `wss://` (or loopback `ws://`) URL advertised to clients in `JoinOffer`.
    pub server_url: Option<String>,
    /// Optional internal `http(s)://` `RoomService` URL override for server-to-server Twirp calls.
    pub api_url: Option<String>,
    /// `LiveKit` API key.
    pub api_key: Option<String>,
    /// `LiveKit` API secret (redacted in `Debug`, zeroized on drop).
    pub api_secret: Option<Zeroizing<String>>,
    /// Default `JoinOffer` JWT TTL (`30..=600` seconds).
    pub token_ttl_secs: u64,
    /// Default SFU `empty_timeout` (`10..=3600` seconds).
    pub default_empty_timeout_secs: u32,
    /// Default SFU `departure_timeout` (`5..=600` seconds).
    pub default_departure_timeout_secs: u32,
    /// Default hard maximum session duration (`60..=86400` seconds).
    pub default_session_max_secs: u64,
    /// Default Floor Control lease TTL (`10..=3600` seconds).
    pub default_floor_lease_secs: u64,
    /// Periodic `ListRooms` reconciler interval (`10..=600` seconds).
    pub reconcile_interval_secs: u64,
}

impl fmt::Debug for RealtimeRuntimeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealtimeRuntimeConfig")
            .field("provider", &self.provider)
            .field("server_url", &self.server_url)
            .field("api_url", &self.api_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "api_secret",
                &self.api_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("token_ttl_secs", &self.token_ttl_secs)
            .field(
                "default_empty_timeout_secs",
                &self.default_empty_timeout_secs,
            )
            .field(
                "default_departure_timeout_secs",
                &self.default_departure_timeout_secs,
            )
            .field("default_session_max_secs", &self.default_session_max_secs)
            .field("default_floor_lease_secs", &self.default_floor_lease_secs)
            .field("reconcile_interval_secs", &self.reconcile_interval_secs)
            .finish()
    }
}

impl Default for RealtimeRuntimeConfig {
    fn default() -> Self {
        Self {
            provider: RealtimeProviderKind::Livekit,
            server_url: None,
            api_url: None,
            api_key: None,
            api_secret: None,
            token_ttl_secs: DEFAULT_TOKEN_TTL_SECS,
            default_empty_timeout_secs: DEFAULT_EMPTY_TIMEOUT_SECS,
            default_departure_timeout_secs: DEFAULT_DEPARTURE_TIMEOUT_SECS,
            default_session_max_secs: DEFAULT_SESSION_MAX_SECS,
            default_floor_lease_secs: DEFAULT_FLOOR_LEASE_SECS,
            reconcile_interval_secs: DEFAULT_RECONCILE_INTERVAL_SECS,
        }
    }
}

impl RealtimeRuntimeConfig {
    /// Returns `true` when all required `LiveKit` connection fields are populated.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.server_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && self
                .api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && self
                .api_secret
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    /// Returns the effective `RoomService` HTTP(S) base URL (`api_url` when set, else normalized
    /// `server_url` converting `wss://` -> `https://` and `ws://` -> `http://`).
    #[must_use]
    pub fn effective_api_url(&self) -> Option<String> {
        if let Some(ref custom) = self.api_url {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.trim_end_matches('/').to_owned());
            }
        }
        self.server_url.as_deref().map(normalize_ws_to_http)
    }

    /// Computes a deterministic, non-secret fingerprint of `(provider, server_url, effective_api_url,
    /// api_key)` used to detect cluster/account swaps across `ConfigChanged` hot reloads.
    #[must_use]
    pub fn cluster_fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.provider.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(self.server_url.as_deref().unwrap_or("").trim().as_bytes());
        hasher.update(b"\0");
        hasher.update(
            self.effective_api_url()
                .as_deref()
                .unwrap_or("")
                .trim()
                .as_bytes(),
        );
        hasher.update(b"\0");
        hasher.update(self.api_key.as_deref().unwrap_or("").trim().as_bytes());
        let digest = hasher.finalize();
        format!(
            "lk_{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
        )
    }

    /// Validates numeric bounds and URL schemes for any populated fields.
    pub fn validate(&self) -> Result<()> {
        if let Some(ref url_raw) = self.server_url {
            let trimmed = url_raw.trim();
            if !trimmed.is_empty() {
                validate_server_url(trimmed)?;
            }
        }
        if let Some(ref url_raw) = self.api_url {
            let trimmed = url_raw.trim();
            if !trimmed.is_empty() {
                validate_api_url(trimmed)?;
            }
        }
        if !(MIN_TOKEN_TTL_SECS..=MAX_TOKEN_TTL_SECS).contains(&self.token_ttl_secs) {
            return Err(RealtimeError::InvalidArgument(format!(
                "{CONFIG_KEY_TOKEN_TTL_SECS} {} out of bounds ({MIN_TOKEN_TTL_SECS}..={MAX_TOKEN_TTL_SECS})",
                self.token_ttl_secs
            )));
        }
        if !(MIN_EMPTY_TIMEOUT_SECS..=MAX_EMPTY_TIMEOUT_SECS)
            .contains(&self.default_empty_timeout_secs)
        {
            return Err(RealtimeError::InvalidArgument(format!(
                "{CONFIG_KEY_DEFAULT_EMPTY_TIMEOUT_SECS} {} out of bounds ({MIN_EMPTY_TIMEOUT_SECS}..={MAX_EMPTY_TIMEOUT_SECS})",
                self.default_empty_timeout_secs
            )));
        }
        if !(MIN_DEPARTURE_TIMEOUT_SECS..=MAX_DEPARTURE_TIMEOUT_SECS)
            .contains(&self.default_departure_timeout_secs)
        {
            return Err(RealtimeError::InvalidArgument(format!(
                "{CONFIG_KEY_DEFAULT_DEPARTURE_TIMEOUT_SECS} {} out of bounds ({MIN_DEPARTURE_TIMEOUT_SECS}..={MAX_DEPARTURE_TIMEOUT_SECS})",
                self.default_departure_timeout_secs
            )));
        }
        if !(MIN_SESSION_MAX_SECS..=MAX_SESSION_MAX_SECS).contains(&self.default_session_max_secs) {
            return Err(RealtimeError::InvalidArgument(format!(
                "{CONFIG_KEY_DEFAULT_SESSION_MAX_SECS} {} out of bounds ({MIN_SESSION_MAX_SECS}..={MAX_SESSION_MAX_SECS})",
                self.default_session_max_secs
            )));
        }
        if !(MIN_FLOOR_LEASE_SECS..=MAX_FLOOR_LEASE_SECS).contains(&self.default_floor_lease_secs) {
            return Err(RealtimeError::InvalidArgument(format!(
                "{CONFIG_KEY_DEFAULT_FLOOR_LEASE_SECS} {} out of bounds ({MIN_FLOOR_LEASE_SECS}..={MAX_FLOOR_LEASE_SECS})",
                self.default_floor_lease_secs
            )));
        }
        if !(MIN_RECONCILE_INTERVAL_SECS..=MAX_RECONCILE_INTERVAL_SECS)
            .contains(&self.reconcile_interval_secs)
        {
            return Err(RealtimeError::InvalidArgument(format!(
                "{CONFIG_KEY_RECONCILE_INTERVAL_SECS} {} out of bounds ({MIN_RECONCILE_INTERVAL_SECS}..={MAX_RECONCILE_INTERVAL_SECS})",
                self.reconcile_interval_secs
            )));
        }
        Ok(())
    }

    /// Resolves effective configuration from a host [`ExtensionConfigSnapshot`] and standalone
    /// `fallback` (single-track: non-empty `snapshot.extension_id` is authoritative).
    #[must_use]
    pub fn resolve(snapshot: &ExtensionConfigSnapshot, fallback: &Self) -> Self {
        if snapshot.extension_id.is_empty() {
            return fallback.clone();
        }
        let defaults = Self::default();

        let provider = snapshot
            .str(CONFIG_KEY_PROVIDER)
            .and_then(|v| RealtimeProviderKind::parse(v).ok())
            .unwrap_or(defaults.provider);
        let server_url = snapshot
            .str(CONFIG_KEY_SERVER_URL)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.trim_end_matches('/').to_owned());
        let api_url = snapshot
            .str(CONFIG_KEY_API_URL)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.trim_end_matches('/').to_owned());
        let api_key = snapshot
            .str(CONFIG_KEY_API_KEY)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let api_secret = snapshot
            .secret(CONFIG_KEY_API_SECRET)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| Zeroizing::new(v.to_owned()));

        let token_ttl_secs = snapshot
            .i64(CONFIG_KEY_TOKEN_TTL_SECS)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(defaults.token_ttl_secs, |v| {
                v.clamp(MIN_TOKEN_TTL_SECS, MAX_TOKEN_TTL_SECS)
            });
        let default_empty_timeout_secs = snapshot
            .i64(CONFIG_KEY_DEFAULT_EMPTY_TIMEOUT_SECS)
            .and_then(|v| u32::try_from(v).ok())
            .map_or(defaults.default_empty_timeout_secs, |v| {
                v.clamp(MIN_EMPTY_TIMEOUT_SECS, MAX_EMPTY_TIMEOUT_SECS)
            });
        let default_departure_timeout_secs = snapshot
            .i64(CONFIG_KEY_DEFAULT_DEPARTURE_TIMEOUT_SECS)
            .and_then(|v| u32::try_from(v).ok())
            .map_or(defaults.default_departure_timeout_secs, |v| {
                v.clamp(MIN_DEPARTURE_TIMEOUT_SECS, MAX_DEPARTURE_TIMEOUT_SECS)
            });
        let default_session_max_secs = snapshot
            .i64(CONFIG_KEY_DEFAULT_SESSION_MAX_SECS)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(defaults.default_session_max_secs, |v| {
                v.clamp(MIN_SESSION_MAX_SECS, MAX_SESSION_MAX_SECS)
            });
        let default_floor_lease_secs = snapshot
            .i64(CONFIG_KEY_DEFAULT_FLOOR_LEASE_SECS)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(defaults.default_floor_lease_secs, |v| {
                v.clamp(MIN_FLOOR_LEASE_SECS, MAX_FLOOR_LEASE_SECS)
            });
        let reconcile_interval_secs = snapshot
            .i64(CONFIG_KEY_RECONCILE_INTERVAL_SECS)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(defaults.reconcile_interval_secs, |v| {
                v.clamp(MIN_RECONCILE_INTERVAL_SECS, MAX_RECONCILE_INTERVAL_SECS)
            });

        Self {
            provider,
            server_url,
            api_url,
            api_key,
            api_secret,
            token_ttl_secs,
            default_empty_timeout_secs,
            default_departure_timeout_secs,
            default_session_max_secs,
            default_floor_lease_secs,
            reconcile_interval_secs,
        }
    }
}

/// Normalizes a `LiveKit` `wss://`/`ws://` URL into its Twirp HTTP(S) base URL.
#[must_use]
pub fn normalize_ws_to_http(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        trimmed.to_owned()
    }
}

fn validate_server_url(raw: &str) -> Result<()> {
    let parsed = Url::parse(raw).map_err(|err| {
        RealtimeError::InvalidArgument(format!("invalid server_url '{raw}': {err}"))
    })?;
    match parsed.scheme() {
        "wss" | "ws" => {
            if parsed.host_str().is_none() {
                return Err(RealtimeError::InvalidArgument(format!(
                    "server_url '{raw}' is missing a host"
                )));
            }
            Ok(())
        }
        other => Err(RealtimeError::InvalidArgument(format!(
            "server_url must use ws:// or wss:// scheme (got '{other}')"
        ))),
    }
}

fn validate_api_url(raw: &str) -> Result<()> {
    let parsed = Url::parse(raw)
        .map_err(|err| RealtimeError::InvalidArgument(format!("invalid api_url '{raw}': {err}")))?;
    match parsed.scheme() {
        "https" | "http" => {
            if parsed.host_str().is_none() {
                return Err(RealtimeError::InvalidArgument(format!(
                    "api_url '{raw}' is missing a host"
                )));
            }
            Ok(())
        }
        other => Err(RealtimeError::InvalidArgument(format!(
            "api_url must use http:// or https:// scheme (got '{other}')"
        ))),
    }
}
