// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validated hot-reloadable runtime configuration (`EmbodiedRuntimeConfig`) for `oms-ext-embodied`.

use std::net::SocketAddr;

use proto::ExtensionConfigSnapshot;
use serde::{Deserialize, Serialize};

use crate::contract::{
    CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD, CONFIG_KEY_DEFAULT_CEREBELLUM_TIMEOUT_MS,
    CONFIG_KEY_DEFAULT_MAX_RATE_HZ, CONFIG_KEY_DEFAULT_MIN_COMMIT_MS,
    CONFIG_KEY_DEFAULT_SWITCH_MARGIN, CONFIG_KEY_DISCONNECT_GRACE_SECS,
    CONFIG_KEY_ESCALATION_CONFIRM_TICKS, CONFIG_KEY_ESCALATION_COOLDOWN_SECS,
    CONFIG_KEY_ESCALATION_MAX_ENTROPY, CONFIG_KEY_ESCALATION_MIN_CONFIDENCE,
    CONFIG_KEY_FORCE_REQUIRE_SAFETY_UNLOCK, CONFIG_KEY_MAX_TOOLS_PER_BODY,
    CONFIG_KEY_TRACE_RING_CAPACITY, CONFIG_KEY_WS_LISTEN_ADDR, EmbodiedError, Result,
};

/// Default reverse WebSocket listener bind address.
pub const DEFAULT_WS_LISTEN_ADDR: &str = "127.0.0.1:9470";
/// Default disconnect grace window retaining dynamic per-Body `CapabilityGroup`s (`300s`).
pub const DEFAULT_DISCONNECT_GRACE_SECS: u64 = 300;
/// Default upper bound on negotiated Body perception / control frequency (Hz).
pub const DEFAULT_MAX_RATE_HZ: u32 = 10;
/// Default remote Cerebellum HTTP request timeout (ms).
pub const DEFAULT_CEREBELLUM_TIMEOUT_MS: u64 = 400;
/// Default hysteresis probability advantage required to switch interruptible actions.
pub const DEFAULT_SWITCH_MARGIN: f32 = 0.15;
/// Default hysteresis commitment window (ms).
pub const DEFAULT_MIN_COMMIT_MS: u64 = 500;
/// Default consecutive confirmation ticks for non-urgent escalations.
pub const DEFAULT_ESCALATION_CONFIRM_TICKS: u32 = 2;
/// Default escalation cooldown per `(body_id, code)` (seconds).
pub const DEFAULT_ESCALATION_COOLDOWN_SECS: u64 = 15;
/// Default Gate-2 top-1 probability floor (`0.0` disables).
pub const DEFAULT_ESCALATION_MIN_CONFIDENCE: f32 = 0.35;
/// Default Gate-2 normalized Shannon entropy ceiling (`1.0` disables).
pub const DEFAULT_ESCALATION_MAX_ENTROPY: f32 = 0.88;
/// Default consecutive Cerebellum failure count before circuit breaker trips.
pub const DEFAULT_CIRCUIT_BREAKER_THRESHOLD: u32 = 3;
/// Default cap on dynamic `domain_tools` mounted per Body.
pub const DEFAULT_MAX_TOOLS_PER_BODY: usize = 32;
/// Default `SessionRecorder` ring buffer capacity per Body.
pub const DEFAULT_TRACE_RING_CAPACITY: usize = 512;

/// Validated hot-reloadable configuration governing `oms-ext-embodied`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbodiedRuntimeConfig {
    /// Optional reverse WebSocket listener bind address (`None` or empty disables listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_listen_addr: Option<String>,
    /// Disconnect grace window (seconds) before unregistering a Body's dynamic `CapabilityGroup`.
    pub disconnect_grace_secs: u64,
    /// Upper bound on negotiated Body perception/control frequency (`1..=60` Hz).
    pub default_max_rate_hz: u32,
    /// Default remote Cerebellum HTTP timeout (`50..=30000` ms).
    pub default_cerebellum_timeout_ms: u64,
    /// Default hysteresis switch margin (`0.0..=1.0`; `0.0` disables).
    pub default_switch_margin: f32,
    /// Default hysteresis min commit window (`0..=60000` ms; `0` disables).
    pub default_min_commit_ms: u64,
    /// Consecutive ticks required to confirm non-urgent Cerebellum escalation (`1..=20`).
    pub escalation_confirm_ticks: u32,
    /// Minimum cooldown seconds between repeated escalations for the same `(body_id, code)`.
    pub escalation_cooldown_secs: u64,
    /// Top-1 probability floor triggering Gate-2 escalation (`0.0..=1.0`; `0.0` disables).
    pub escalation_min_confidence: f32,
    /// Normalized Shannon entropy ceiling triggering Gate-2 escalation (`0.0..=1.0`; `1.0` disables).
    pub escalation_max_entropy: f32,
    /// Consecutive Cerebellum failures before circuit-breaker failover (`1..=50`).
    pub circuit_breaker_threshold: u32,
    /// Upper cap on `domain_tools` mounted per Body (`0..=64`).
    pub max_tools_per_body: usize,
    /// Bounded ring buffer capacity per Body session (`16..=4096`).
    pub trace_ring_capacity: usize,
    /// Operator override forcing `require_safety_unlock = true` for all Bodies.
    pub force_require_safety_unlock: bool,
}

impl Default for EmbodiedRuntimeConfig {
    fn default() -> Self {
        Self {
            ws_listen_addr: Some(DEFAULT_WS_LISTEN_ADDR.to_owned()),
            disconnect_grace_secs: DEFAULT_DISCONNECT_GRACE_SECS,
            default_max_rate_hz: DEFAULT_MAX_RATE_HZ,
            default_cerebellum_timeout_ms: DEFAULT_CEREBELLUM_TIMEOUT_MS,
            default_switch_margin: DEFAULT_SWITCH_MARGIN,
            default_min_commit_ms: DEFAULT_MIN_COMMIT_MS,
            escalation_confirm_ticks: DEFAULT_ESCALATION_CONFIRM_TICKS,
            escalation_cooldown_secs: DEFAULT_ESCALATION_COOLDOWN_SECS,
            escalation_min_confidence: DEFAULT_ESCALATION_MIN_CONFIDENCE,
            escalation_max_entropy: DEFAULT_ESCALATION_MAX_ENTROPY,
            circuit_breaker_threshold: DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
            max_tools_per_body: DEFAULT_MAX_TOOLS_PER_BODY,
            trace_ring_capacity: DEFAULT_TRACE_RING_CAPACITY,
            force_require_safety_unlock: false,
        }
    }
}

impl EmbodiedRuntimeConfig {
    /// Validates every field and range invariant.
    pub fn validate(&self) -> Result<()> {
        if let Some(ref addr) = self.ws_listen_addr {
            let trimmed = addr.trim();
            if !trimmed.is_empty() && trimmed.parse::<SocketAddr>().is_err() {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "ws_listen_addr '{addr}' must be a valid host:port socket address (e.g. 127.0.0.1:9470)"
                )));
            }
        }
        if self.disconnect_grace_secs > 86_400 {
            return Err(EmbodiedError::InvalidArgument(format!(
                "disconnect_grace_secs must be within 0..=86400 (got {})",
                self.disconnect_grace_secs
            )));
        }
        if !(1..=60).contains(&self.default_max_rate_hz) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "default_max_rate_hz must be within 1..=60 (got {})",
                self.default_max_rate_hz
            )));
        }
        if !(50..=30_000).contains(&self.default_cerebellum_timeout_ms) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "default_cerebellum_timeout_ms must be within 50..=30000 (got {})",
                self.default_cerebellum_timeout_ms
            )));
        }
        if !(0.0..=1.0).contains(&self.default_switch_margin) || self.default_switch_margin.is_nan()
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "default_switch_margin must be within 0.0..=1.0 (got {})",
                self.default_switch_margin
            )));
        }
        if self.default_min_commit_ms > 60_000 {
            return Err(EmbodiedError::InvalidArgument(format!(
                "default_min_commit_ms must be within 0..=60000 (got {})",
                self.default_min_commit_ms
            )));
        }
        if !(1..=20).contains(&self.escalation_confirm_ticks) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "escalation_confirm_ticks must be within 1..=20 (got {})",
                self.escalation_confirm_ticks
            )));
        }
        if self.escalation_cooldown_secs > 3_600 {
            return Err(EmbodiedError::InvalidArgument(format!(
                "escalation_cooldown_secs must be within 0..=3600 (got {})",
                self.escalation_cooldown_secs
            )));
        }
        if !(0.0..=1.0).contains(&self.escalation_min_confidence)
            || self.escalation_min_confidence.is_nan()
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "escalation_min_confidence must be within 0.0..=1.0 (got {})",
                self.escalation_min_confidence
            )));
        }
        if !(0.0..=1.0).contains(&self.escalation_max_entropy)
            || self.escalation_max_entropy.is_nan()
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "escalation_max_entropy must be within 0.0..=1.0 (got {})",
                self.escalation_max_entropy
            )));
        }
        if !(1..=50).contains(&self.circuit_breaker_threshold) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "circuit_breaker_threshold must be within 1..=50 (got {})",
                self.circuit_breaker_threshold
            )));
        }
        if self.max_tools_per_body > 64 {
            return Err(EmbodiedError::InvalidArgument(format!(
                "max_tools_per_body must be within 0..=64 (got {})",
                self.max_tools_per_body
            )));
        }
        if !(16..=4_096).contains(&self.trace_ring_capacity) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "trace_ring_capacity must be within 16..=4096 (got {})",
                self.trace_ring_capacity
            )));
        }
        Ok(())
    }

    /// Resolves a validated [`EmbodiedRuntimeConfig`] from a host-managed
    /// [`ExtensionConfigSnapshot`] (`revision > 0`), falling back cleanly to `defaults` on bare
    /// kernels (`revision == 0`).
    #[allow(clippy::too_many_lines)]
    pub fn from_snapshot(snapshot: &ExtensionConfigSnapshot, defaults: &Self) -> Result<Self> {
        if snapshot.revision == 0 && snapshot.values.is_empty() {
            return Ok(defaults.clone());
        }

        let ws_listen_addr = match snapshot.values.get(CONFIG_KEY_WS_LISTEN_ADDR) {
            Some(v) => v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            None => defaults.ws_listen_addr.clone(),
        };

        let disconnect_grace_secs = snapshot
            .values
            .get(CONFIG_KEY_DISCONNECT_GRACE_SECS)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.disconnect_grace_secs);

        let default_max_rate_hz = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_MAX_RATE_HZ)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(defaults.default_max_rate_hz);

        let default_cerebellum_timeout_ms = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_CEREBELLUM_TIMEOUT_MS)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.default_cerebellum_timeout_ms);

        let default_switch_margin = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_SWITCH_MARGIN)
            .and_then(serde_json::Value::as_f64)
            .map_or(defaults.default_switch_margin, |v| {
                #[allow(clippy::cast_possible_truncation)]
                let f = v as f32;
                f
            });

        let default_min_commit_ms = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_MIN_COMMIT_MS)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.default_min_commit_ms);

        let escalation_confirm_ticks = snapshot
            .values
            .get(CONFIG_KEY_ESCALATION_CONFIRM_TICKS)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(defaults.escalation_confirm_ticks);

        let escalation_cooldown_secs = snapshot
            .values
            .get(CONFIG_KEY_ESCALATION_COOLDOWN_SECS)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.escalation_cooldown_secs);

        let escalation_min_confidence = snapshot
            .values
            .get(CONFIG_KEY_ESCALATION_MIN_CONFIDENCE)
            .and_then(serde_json::Value::as_f64)
            .map_or(defaults.escalation_min_confidence, |v| {
                #[allow(clippy::cast_possible_truncation)]
                let f = v as f32;
                f
            });

        let escalation_max_entropy = snapshot
            .values
            .get(CONFIG_KEY_ESCALATION_MAX_ENTROPY)
            .and_then(serde_json::Value::as_f64)
            .map_or(defaults.escalation_max_entropy, |v| {
                #[allow(clippy::cast_possible_truncation)]
                let f = v as f32;
                f
            });

        let circuit_breaker_threshold = snapshot
            .values
            .get(CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(defaults.circuit_breaker_threshold);

        let max_tools_per_body = snapshot
            .values
            .get(CONFIG_KEY_MAX_TOOLS_PER_BODY)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(defaults.max_tools_per_body);

        let trace_ring_capacity = snapshot
            .values
            .get(CONFIG_KEY_TRACE_RING_CAPACITY)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(defaults.trace_ring_capacity);

        let force_require_safety_unlock = snapshot
            .values
            .get(CONFIG_KEY_FORCE_REQUIRE_SAFETY_UNLOCK)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(defaults.force_require_safety_unlock);

        let cfg = Self {
            ws_listen_addr,
            disconnect_grace_secs,
            default_max_rate_hz,
            default_cerebellum_timeout_ms,
            default_switch_margin,
            default_min_commit_ms,
            escalation_confirm_ticks,
            escalation_cooldown_secs,
            escalation_min_confidence,
            escalation_max_entropy,
            circuit_breaker_threshold,
            max_tools_per_body,
            trace_ring_capacity,
            force_require_safety_unlock,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}
