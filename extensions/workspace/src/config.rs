// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validated hot-reloadable configuration for `om-ext-workspace`, resolved either from host-managed
//! declarative `[config]` snapshots (`LiveExtensionConfig`) or standalone CLI/env fallbacks.

use proto::ExtensionConfigSnapshot;
use serde::{Deserialize, Serialize};

use crate::contract::{
    CONFIG_KEY_ALLOW_SKILL_WRITE, CONFIG_KEY_DEFAULT_YIELD_MS, CONFIG_KEY_EXITED_TTL_SECS,
    CONFIG_KEY_MAX_CONCURRENT_PROCS, CONFIG_KEY_MAX_EXITED_RETAINED,
    CONFIG_KEY_MAX_PROC_LIFETIME_SECS, CONFIG_KEY_MIRROR_MODE, CONFIG_KEY_REAP_ON_BOT_CLOSE,
    CONFIG_KEY_SANDBOX_MODE, DEFAULT_EXITED_TTL_SECS, DEFAULT_MAX_EXITED_RETAINED,
    DEFAULT_YIELD_MS, MirrorMode, Result, SandboxMode, WorkspaceError, WorkspaceLimits,
};

/// Minimum allowed `default_yield_ms` in declarative config (`100` ms).
pub const MIN_DEFAULT_YIELD_MS: u64 = 100;
/// Maximum allowed `default_yield_ms` in declarative config (`1` hour).
pub const MAX_DEFAULT_YIELD_MS: u64 = 3_600_000;
/// Maximum allowed `max_concurrent_procs` in declarative config (`0` = unlimited).
pub const MAX_CONFIG_CONCURRENT_PROCS: usize = 1_024;
/// Maximum allowed `max_proc_lifetime_secs` / `exited_ttl_secs` in declarative config (`7` days).
pub const MAX_CONFIG_TTL_SECS: u64 = 604_800;
/// Maximum allowed `max_exited_retained` in declarative config (`0` = unlimited).
pub const MAX_CONFIG_EXITED_RETAINED: usize = 10_000;

/// Validated hot-reloadable runtime policy governing `oms-ext-workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRuntimeConfig {
    /// Package-registry mirror policy (`auto`, `global`, `cn`).
    pub mirror_mode: MirrorMode,
    /// OS-level sandbox enforcement posture (`auto`, `strict`, `none`).
    pub sandbox_mode: SandboxMode,
    /// Expose `install_skill` and `delete_skill` workspace tools.
    pub allow_skill_write: bool,
    /// Reap running processes owned by a Bot on `BotStatus::Closed`.
    pub reap_on_bot_close: bool,
    /// Default synchronous wait window (`ms`) when `exec` omits `yield_ms`.
    pub default_yield_ms: u64,
    /// Maximum concurrent running processes per workspace (`0` = unlimited).
    pub max_concurrent_procs: usize,
    /// Optional wall-clock lifetime ceiling per background process (`None` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_proc_lifetime_secs: Option<u64>,
    /// Maximum exited process entries retained per workspace (`0` = unlimited).
    pub max_exited_retained: usize,
    /// Optional retention TTL for exited process entries and spool logs (`None` = until shutdown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited_ttl_secs: Option<u64>,
}

impl Default for WorkspaceRuntimeConfig {
    fn default() -> Self {
        Self {
            mirror_mode: MirrorMode::Auto,
            sandbox_mode: SandboxMode::Auto,
            allow_skill_write: true,
            reap_on_bot_close: true,
            default_yield_ms: DEFAULT_YIELD_MS,
            max_concurrent_procs: 0,
            max_proc_lifetime_secs: None,
            max_exited_retained: DEFAULT_MAX_EXITED_RETAINED,
            exited_ttl_secs: Some(DEFAULT_EXITED_TTL_SECS),
        }
    }
}

impl WorkspaceRuntimeConfig {
    /// Applies this policy onto an existing [`WorkspaceLimits`] value while preserving non-config
    /// ring/spool/grace parameters.
    #[must_use]
    pub fn apply_to_limits(&self, base: &WorkspaceLimits) -> WorkspaceLimits {
        let mut next = base.clone();
        next.default_yield_ms = self.default_yield_ms;
        next.max_concurrent_procs = self.max_concurrent_procs;
        next.max_proc_lifetime_secs = self.max_proc_lifetime_secs;
        next.max_exited_retained = self.max_exited_retained;
        next.exited_ttl_secs = self.exited_ttl_secs;
        next
    }

    /// Validates all range invariants against `extension.toml` `[config]` bounds.
    pub fn validate(&self) -> Result<()> {
        if !(MIN_DEFAULT_YIELD_MS..=MAX_DEFAULT_YIELD_MS).contains(&self.default_yield_ms) {
            return Err(WorkspaceError::InvalidArgument(format!(
                "{CONFIG_KEY_DEFAULT_YIELD_MS} must be within {MIN_DEFAULT_YIELD_MS}..={MAX_DEFAULT_YIELD_MS}, got {}",
                self.default_yield_ms
            )));
        }
        if self.max_concurrent_procs > MAX_CONFIG_CONCURRENT_PROCS {
            return Err(WorkspaceError::InvalidArgument(format!(
                "{CONFIG_KEY_MAX_CONCURRENT_PROCS} must be <= {MAX_CONFIG_CONCURRENT_PROCS}, got {}",
                self.max_concurrent_procs
            )));
        }
        if let Some(secs) = self.max_proc_lifetime_secs
            && (secs == 0 || secs > MAX_CONFIG_TTL_SECS)
        {
            return Err(WorkspaceError::InvalidArgument(format!(
                "{CONFIG_KEY_MAX_PROC_LIFETIME_SECS} must be 0 or 1..={MAX_CONFIG_TTL_SECS}, got {secs}"
            )));
        }
        if self.max_exited_retained > MAX_CONFIG_EXITED_RETAINED {
            return Err(WorkspaceError::InvalidArgument(format!(
                "{CONFIG_KEY_MAX_EXITED_RETAINED} must be <= {MAX_CONFIG_EXITED_RETAINED}, got {}",
                self.max_exited_retained
            )));
        }
        if let Some(secs) = self.exited_ttl_secs
            && (secs == 0 || secs > MAX_CONFIG_TTL_SECS)
        {
            return Err(WorkspaceError::InvalidArgument(format!(
                "{CONFIG_KEY_EXITED_TTL_SECS} must be 0 or 1..={MAX_CONFIG_TTL_SECS}, got {secs}"
            )));
        }
        Ok(())
    }

    /// Parses a host-managed [`ExtensionConfigSnapshot`] into a validated [`WorkspaceRuntimeConfig`],
    /// falling back to `fallback` for any omitted keys (e.g. revision `0` on unmanaged sidecars).
    pub fn from_snapshot(snapshot: &ExtensionConfigSnapshot, fallback: &Self) -> Result<Self> {
        if snapshot.revision == 0 && snapshot.values.is_empty() {
            return Ok(fallback.clone());
        }
        let mut cfg = fallback.clone();
        if let Some(raw) = snapshot
            .values
            .get(CONFIG_KEY_MIRROR_MODE)
            .and_then(serde_json::Value::as_str)
        {
            cfg.mirror_mode = parse_mirror_mode(raw)?;
        }
        if let Some(raw) = snapshot
            .values
            .get(CONFIG_KEY_SANDBOX_MODE)
            .and_then(serde_json::Value::as_str)
        {
            cfg.sandbox_mode = parse_sandbox_mode(raw)?;
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_ALLOW_SKILL_WRITE)
            .and_then(serde_json::Value::as_bool)
        {
            cfg.allow_skill_write = val;
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_REAP_ON_BOT_CLOSE)
            .and_then(serde_json::Value::as_bool)
        {
            cfg.reap_on_bot_close = val;
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_YIELD_MS)
            .and_then(serde_json::Value::as_i64)
        {
            cfg.default_yield_ms = u64::try_from(val).map_err(|_| {
                WorkspaceError::InvalidArgument(format!(
                    "{CONFIG_KEY_DEFAULT_YIELD_MS} must be non-negative, got {val}"
                ))
            })?;
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_MAX_CONCURRENT_PROCS)
            .and_then(serde_json::Value::as_i64)
        {
            cfg.max_concurrent_procs = usize::try_from(val).map_err(|_| {
                WorkspaceError::InvalidArgument(format!(
                    "{CONFIG_KEY_MAX_CONCURRENT_PROCS} must be non-negative, got {val}"
                ))
            })?;
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_MAX_PROC_LIFETIME_SECS)
            .and_then(serde_json::Value::as_i64)
        {
            let secs = u64::try_from(val).map_err(|_| {
                WorkspaceError::InvalidArgument(format!(
                    "{CONFIG_KEY_MAX_PROC_LIFETIME_SECS} must be non-negative, got {val}"
                ))
            })?;
            cfg.max_proc_lifetime_secs = (secs > 0).then_some(secs);
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_MAX_EXITED_RETAINED)
            .and_then(serde_json::Value::as_i64)
        {
            cfg.max_exited_retained = usize::try_from(val).map_err(|_| {
                WorkspaceError::InvalidArgument(format!(
                    "{CONFIG_KEY_MAX_EXITED_RETAINED} must be non-negative, got {val}"
                ))
            })?;
        }
        if let Some(val) = snapshot
            .values
            .get(CONFIG_KEY_EXITED_TTL_SECS)
            .and_then(serde_json::Value::as_i64)
        {
            let secs = u64::try_from(val).map_err(|_| {
                WorkspaceError::InvalidArgument(format!(
                    "{CONFIG_KEY_EXITED_TTL_SECS} must be non-negative, got {val}"
                ))
            })?;
            cfg.exited_ttl_secs = (secs > 0).then_some(secs);
        }
        cfg.validate()?;
        Ok(cfg)
    }
}

fn parse_mirror_mode(raw: &str) -> Result<MirrorMode> {
    match raw.trim() {
        "auto" => Ok(MirrorMode::Auto),
        "global" => Ok(MirrorMode::Global),
        "cn" => Ok(MirrorMode::Cn),
        other => Err(WorkspaceError::InvalidArgument(format!(
            "invalid {CONFIG_KEY_MIRROR_MODE} '{other}' (expected 'auto', 'global', or 'cn')"
        ))),
    }
}

fn parse_sandbox_mode(raw: &str) -> Result<SandboxMode> {
    match raw.trim() {
        "auto" => Ok(SandboxMode::Auto),
        "strict" => Ok(SandboxMode::Strict),
        "none" => Ok(SandboxMode::None),
        other => Err(WorkspaceError::InvalidArgument(format!(
            "invalid {CONFIG_KEY_SANDBOX_MODE} '{other}' (expected 'auto', 'strict', or 'none')"
        ))),
    }
}
