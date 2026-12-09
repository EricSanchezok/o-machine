// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validated hot-reloadable global runtime defaults for `om-ext-mcp` resolved from host-managed
//! declarative `[config]` snapshots (`ExtensionConfigSnapshot`).
//!
//! Per ADR 0007 and Spec 0015, individual MCP server definitions remain single-track in
//! `StateStore` (`mcp.*` Control Plane RPCs); declarative `[config]` governs global adapter
//! defaults and supervisor policy knobs only.

use std::time::Duration;

use proto::ExtensionConfigSnapshot;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contract::{
    CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD, CONFIG_KEY_DEFAULT_MOUNT_SKILLS,
    CONFIG_KEY_DEFAULT_PIN_POLICY, CONFIG_KEY_DEFAULT_REQUEST_TIMEOUT_SECS,
    CONFIG_KEY_HANDSHAKE_TIMEOUT_SECS, CONFIG_KEY_MAX_STDERR_LINES, MAX_REQUEST_TIMEOUT_SECS,
    McpError, McpPinPolicy, Result,
};

/// Default initial MCP `initialize` handshake timeout in seconds (`20s`).
pub const DEFAULT_HANDSHAKE_TIMEOUT_SECS: u64 = 20;
/// Minimum allowed handshake timeout in seconds (`5s`).
pub const MIN_HANDSHAKE_TIMEOUT_SECS: u64 = 5;
/// Maximum allowed handshake timeout in seconds (`300s`).
pub const MAX_HANDSHAKE_TIMEOUT_SECS: u64 = 300;
/// Default consecutive connection failure threshold before opening the circuit breaker.
pub const DEFAULT_CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
/// Minimum allowed circuit-breaker failure threshold.
pub const MIN_CIRCUIT_BREAKER_THRESHOLD: u32 = 1;
/// Maximum allowed circuit-breaker failure threshold.
pub const MAX_CIRCUIT_BREAKER_THRESHOLD: u32 = 50;
/// Default rolling `stdio` child `stderr` line retention limit per server.
pub const DEFAULT_MAX_STDERR_LINES: usize = 64;
/// Minimum allowed rolling `stdio` child `stderr` line retention limit.
pub const MIN_MAX_STDERR_LINES: usize = 16;
/// Maximum allowed rolling `stdio` child `stderr` line retention limit.
pub const MAX_MAX_STDERR_LINES: usize = 500;

/// Validated hot-reloadable global defaults governing `oms-ext-mcp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRuntimeConfig {
    /// Default anti-rug-pull manifest pinning policy applied when clients create servers without an explicit override.
    pub default_pin_policy: McpPinPolicy,
    /// Whether newly configured MCP servers automatically mount SEP-2640 remote skills by default.
    pub default_mount_skills: bool,
    /// Fallback hard ceiling for MCP tool invocations when a server spec omits `request_timeout_secs` (`None` = sliding heartbeats only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_request_timeout_secs: Option<u64>,
    /// Timeout in seconds for initial MCP `stdio` or Streamable HTTP `initialize` handshakes (`5..=300`).
    pub handshake_timeout_secs: u64,
    /// Consecutive failed connection attempts before opening the circuit breaker (`1..=50`).
    pub circuit_breaker_threshold: u32,
    /// Maximum rolling `stdio` child `stderr` lines retained per server (`16..=500`).
    pub max_stderr_lines: usize,
}

impl Default for McpRuntimeConfig {
    fn default() -> Self {
        Self {
            default_pin_policy: McpPinPolicy::Warn,
            default_mount_skills: true,
            default_request_timeout_secs: None,
            handshake_timeout_secs: DEFAULT_HANDSHAKE_TIMEOUT_SECS,
            circuit_breaker_threshold: DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
            max_stderr_lines: DEFAULT_MAX_STDERR_LINES,
        }
    }
}

impl McpRuntimeConfig {
    /// Returns the effective handshake timeout as a [`Duration`].
    #[inline]
    #[must_use]
    pub const fn handshake_timeout(&self) -> Duration {
        Duration::from_secs(self.handshake_timeout_secs)
    }

    /// Returns the fallback per-tool-call request timeout ceiling, if configured.
    #[inline]
    #[must_use]
    pub fn default_request_timeout(&self) -> Option<Duration> {
        self.default_request_timeout_secs.map(Duration::from_secs)
    }

    /// Validates all range invariants on [`McpRuntimeConfig`].
    pub fn validate(&self) -> Result<()> {
        if let Some(secs) = self.default_request_timeout_secs
            && (secs == 0 || secs > MAX_REQUEST_TIMEOUT_SECS)
        {
            return Err(McpError::InvalidArgument(format!(
                "default_request_timeout_secs must be within 1..={MAX_REQUEST_TIMEOUT_SECS} when set (got {secs})"
            )));
        }
        if !(MIN_HANDSHAKE_TIMEOUT_SECS..=MAX_HANDSHAKE_TIMEOUT_SECS)
            .contains(&self.handshake_timeout_secs)
        {
            return Err(McpError::InvalidArgument(format!(
                "handshake_timeout_secs must be within {MIN_HANDSHAKE_TIMEOUT_SECS}..={MAX_HANDSHAKE_TIMEOUT_SECS} (got {})",
                self.handshake_timeout_secs
            )));
        }
        if !(MIN_CIRCUIT_BREAKER_THRESHOLD..=MAX_CIRCUIT_BREAKER_THRESHOLD)
            .contains(&self.circuit_breaker_threshold)
        {
            return Err(McpError::InvalidArgument(format!(
                "circuit_breaker_threshold must be within {MIN_CIRCUIT_BREAKER_THRESHOLD}..={MAX_CIRCUIT_BREAKER_THRESHOLD} (got {})",
                self.circuit_breaker_threshold
            )));
        }
        if !(MIN_MAX_STDERR_LINES..=MAX_MAX_STDERR_LINES).contains(&self.max_stderr_lines) {
            return Err(McpError::InvalidArgument(format!(
                "max_stderr_lines must be within {MIN_MAX_STDERR_LINES}..={MAX_MAX_STDERR_LINES} (got {})",
                self.max_stderr_lines
            )));
        }
        Ok(())
    }

    /// Resolves a validated [`McpRuntimeConfig`] from a host-managed [`ExtensionConfigSnapshot`],
    /// falling back cleanly to `defaults` on bare kernels (`revision == 0` with empty values).
    pub fn from_snapshot(snapshot: &ExtensionConfigSnapshot, defaults: &Self) -> Result<Self> {
        if snapshot.revision == 0 && snapshot.values.is_empty() {
            return Ok(defaults.clone());
        }

        let default_pin_policy = match snapshot.values.get(CONFIG_KEY_DEFAULT_PIN_POLICY) {
            None | Some(Value::Null) => defaults.default_pin_policy,
            Some(Value::String(raw)) => parse_pin_policy(raw)?,
            Some(other) => {
                return Err(McpError::InvalidArgument(format!(
                    "{CONFIG_KEY_DEFAULT_PIN_POLICY} must be a string ('warn', 'strict', or 'off'), got {other}"
                )));
            }
        };

        let default_mount_skills = match snapshot.values.get(CONFIG_KEY_DEFAULT_MOUNT_SKILLS) {
            None | Some(Value::Null) => defaults.default_mount_skills,
            Some(Value::Bool(b)) => *b,
            Some(other) => {
                return Err(McpError::InvalidArgument(format!(
                    "{CONFIG_KEY_DEFAULT_MOUNT_SKILLS} must be a boolean, got {other}"
                )));
            }
        };

        let default_request_timeout_secs =
            match snapshot.values.get(CONFIG_KEY_DEFAULT_REQUEST_TIMEOUT_SECS) {
                None | Some(Value::Null) => defaults.default_request_timeout_secs,
                Some(val) => {
                    let secs = parse_u64_field(CONFIG_KEY_DEFAULT_REQUEST_TIMEOUT_SECS, val)?;
                    if secs == 0 { None } else { Some(secs) }
                }
            };

        let handshake_timeout_secs = match snapshot.values.get(CONFIG_KEY_HANDSHAKE_TIMEOUT_SECS) {
            None | Some(Value::Null) => defaults.handshake_timeout_secs,
            Some(val) => parse_u64_field(CONFIG_KEY_HANDSHAKE_TIMEOUT_SECS, val)?,
        };

        let circuit_breaker_threshold =
            match snapshot.values.get(CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD) {
                None | Some(Value::Null) => defaults.circuit_breaker_threshold,
                Some(val) => {
                    let raw = parse_u64_field(CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD, val)?;
                    u32::try_from(raw).map_err(|_| {
                        McpError::InvalidArgument(format!(
                            "{CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD} out of range: {raw}"
                        ))
                    })?
                }
            };

        let max_stderr_lines = match snapshot.values.get(CONFIG_KEY_MAX_STDERR_LINES) {
            None | Some(Value::Null) => defaults.max_stderr_lines,
            Some(val) => {
                let raw = parse_u64_field(CONFIG_KEY_MAX_STDERR_LINES, val)?;
                usize::try_from(raw).map_err(|_| {
                    McpError::InvalidArgument(format!(
                        "{CONFIG_KEY_MAX_STDERR_LINES} out of range: {raw}"
                    ))
                })?
            }
        };

        let cfg = Self {
            default_pin_policy,
            default_mount_skills,
            default_request_timeout_secs,
            handshake_timeout_secs,
            circuit_breaker_threshold,
            max_stderr_lines,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}

fn parse_pin_policy(raw: &str) -> Result<McpPinPolicy> {
    match raw.trim() {
        "warn" => Ok(McpPinPolicy::Warn),
        "strict" => Ok(McpPinPolicy::Strict),
        "off" => Ok(McpPinPolicy::Off),
        other => Err(McpError::InvalidArgument(format!(
            "invalid {CONFIG_KEY_DEFAULT_PIN_POLICY} '{other}' (expected 'warn', 'strict', or 'off')"
        ))),
    }
}

fn parse_u64_field(key: &str, value: &Value) -> Result<u64> {
    value.as_u64().ok_or_else(|| {
        McpError::InvalidArgument(format!("{key} must be a non-negative integer, got {value}"))
    })
}
