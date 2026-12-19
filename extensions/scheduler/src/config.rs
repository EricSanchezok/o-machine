// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validated runtime configuration for `om-ext-scheduler`, resolved either from host-managed
//! declarative `[config]` snapshots (`LiveExtensionConfig`) or standalone fallback env vars.

use proto::ExtensionConfigSnapshot;
use serde::{Deserialize, Serialize};

use crate::contract::{
    CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD, CONFIG_KEY_DEFAULT_MISFIRE_GRACE_SECS,
    CONFIG_KEY_DEFAULT_TIMEZONE, CONFIG_KEY_HEARTBEAT_CRON, CONFIG_KEY_HEARTBEAT_ENABLED,
    CONFIG_KEY_HEARTBEAT_PROMPT, CONFIG_KEY_HEARTBEAT_SKIP_IF_IDLE_DAYS,
    CONFIG_KEY_MIN_INTERVAL_SECS, CONFIG_KEY_QUIET_HOURS_ENABLED, CONFIG_KEY_QUIET_HOURS_END,
    CONFIG_KEY_QUIET_HOURS_START, Result, SchedulerError,
};

/// Default quiet-hours start wall-clock label (`HH:MM`).
pub const DEFAULT_QUIET_HOURS_START: &str = "23:00";
/// Default quiet-hours end wall-clock label (`HH:MM`).
pub const DEFAULT_QUIET_HOURS_END: &str = "08:00";
/// Default 5-field cron schedule for the managed proactive Heartbeat (09:00, 14:00, 20:00 local).
pub const DEFAULT_HEARTBEAT_CRON: &str = "0 9,14,20 * * *";
/// Default inactivity cutoff in days after which Heartbeat auto-skips at zero LLM cost.
pub const DEFAULT_HEARTBEAT_SKIP_IF_IDLE_DAYS: u32 = 7;
/// Default minimum interval floor in seconds.
pub const DEFAULT_MIN_INTERVAL_SECS: u64 = 60;
/// Default misfire grace window in seconds (`5m`).
pub const DEFAULT_MISFIRE_GRACE_SECS: u64 = 300;
/// Default consecutive failure threshold before tripping the circuit breaker.
pub const DEFAULT_CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
/// Maximum allowed UTF-8 length of `heartbeat_prompt`.
pub const MAX_HEARTBEAT_PROMPT_BYTES: usize = 4_096;

/// Curated five-step proactive triage protocol delivered on default managed Heartbeat ticks.
///
/// Source: ADR 0020 (`docs/decisions/0020-scheduler-extension-architecture.md`) — synthesizes
/// open-loop follow-ups (Dot / `OpenAI` Dots), Chief-of-Staff specialist Bot delegation (Grok Bot),
/// proactive preparation (Meta Muse), hard-stop anti-spam briefings (`ChatGPT` Pulse), and
/// mixed-initiative interruption economics (Horvitz CHI 1999) on top of O-Machine's explicit
/// `send()`.
pub const DEFAULT_HEARTBEAT_PROMPT: &str = "\
Routine proactive Heartbeat check-in. Follow this five-step triage discipline:\n\
1. Open Loops & Near-Term Anchors: Inspect any mounted memory context or capabilities and `<scheduler_context>`. Check for upcoming trips, deadlines, or events within 24-72 hours (check logistics or create a precise `at` job via `{{tool:create}}` if none exists), or recently completed milestones worth a brief natural follow-up.\n\
2. Chief-of-Staff Bot & Schedule Health: Check live `bots` and any `paused(circuit_open)` schedule alerts. Coordinate stalled Bots, retire finished Bots, or escalate real blockers.\n\
3. Sustained Focus Research: If memory shows a sustained topic or decision the user has been actively exploring and you have not already prepared a brief, call `{{builtin:spawn}}` to launch a specialist research Bot (selecting exact group names from `# Delegatable Bot Capability Groups` as appropriate) to investigate silently in the background.\n\
4. Worth-Interruption Gate (Strict Anti-Spam): NEVER send empty greetings ('Good morning! How can I help?'). NEVER repeat already-delivered reminders with no material update. If nothing is high-signal and concretely actionable right now, DO NOT call `{{builtin:send}}` and DO NOT write a routine 'nothing happened' memory entry—simply finish silently. During active quiet hours, run background prep/scheduling only and never call `{{builtin:send}}` for non-urgent alerts.\n\
5. Prospective Materialization: For valid future items that are too early to act on now, materialize them into explicit keyed `at` jobs via `{{tool:create}}` rather than guessing on future ticks.";

/// Validated hot-reloadable configuration governing `oms-ext-scheduler`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerRuntimeConfig {
    /// Explicit IANA timezone override; `None` auto-detects host OS local timezone (fallback UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_timezone: Option<String>,
    /// Enable quiet-hours governance for `TargetSpec::Foreground` jobs (default `true`).
    pub quiet_hours_enabled: bool,
    /// Local quiet-hours start wall-clock (`HH:MM`, default `"23:00"`).
    pub quiet_hours_start: String,
    /// Local quiet-hours end wall-clock (`HH:MM`, default `"08:00"`).
    pub quiet_hours_end: String,
    /// Enable config-managed proactive Heartbeat job (`system:heartbeat`, default `true`).
    pub heartbeat_enabled: bool,
    /// Standard 5-field cron expression for managed Heartbeat.
    pub heartbeat_cron: String,
    /// Skip Heartbeat at zero LLM cost after N days without external user activity (`0` disables).
    pub heartbeat_skip_if_idle_days: u32,
    /// Optional custom Heartbeat prompt override (`None` uses [`DEFAULT_HEARTBEAT_PROMPT`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_prompt: Option<String>,
    /// Hard minimum interval floor in seconds (`10..=3600`, default `60`).
    pub min_interval_secs: u64,
    /// Default misfire grace window in seconds (`0..=86400`, default `300`).
    pub default_misfire_grace_secs: u64,
    /// Consecutive dispatch failures before auto-pausing a job (`1..=50`, default `5`).
    pub circuit_breaker_threshold: u32,
}

impl Default for SchedulerRuntimeConfig {
    fn default() -> Self {
        Self {
            default_timezone: None,
            quiet_hours_enabled: true,
            quiet_hours_start: DEFAULT_QUIET_HOURS_START.to_owned(),
            quiet_hours_end: DEFAULT_QUIET_HOURS_END.to_owned(),
            heartbeat_enabled: true,
            heartbeat_cron: DEFAULT_HEARTBEAT_CRON.to_owned(),
            heartbeat_skip_if_idle_days: DEFAULT_HEARTBEAT_SKIP_IF_IDLE_DAYS,
            heartbeat_prompt: None,
            min_interval_secs: DEFAULT_MIN_INTERVAL_SECS,
            default_misfire_grace_secs: DEFAULT_MISFIRE_GRACE_SECS,
            circuit_breaker_threshold: DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
        }
    }
}

impl SchedulerRuntimeConfig {
    /// Returns the effective Heartbeat prompt (custom override or [`DEFAULT_HEARTBEAT_PROMPT`]).
    #[inline]
    #[must_use]
    pub fn effective_heartbeat_prompt(&self) -> &str {
        self.heartbeat_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_HEARTBEAT_PROMPT)
    }

    /// Formats the configured quiet-hours window label (`"23:00-08:00"`).
    #[must_use]
    pub fn quiet_hours_window_label(&self) -> String {
        format!("{}-{}", self.quiet_hours_start, self.quiet_hours_end)
    }

    /// Validates all fields, range invariants, `HH:MM` wall-clock labels, IANA timezone, and cron
    /// syntax.
    pub fn validate(&self) -> Result<()> {
        if !(10..=3_600).contains(&self.min_interval_secs) {
            return Err(SchedulerError::InvalidArgument(format!(
                "min_interval_secs must be within 10..=3600 (got {})",
                self.min_interval_secs
            )));
        }
        if self.default_misfire_grace_secs > 86_400 {
            return Err(SchedulerError::InvalidArgument(format!(
                "default_misfire_grace_secs must be within 0..=86400 (got {})",
                self.default_misfire_grace_secs
            )));
        }
        if !(1..=50).contains(&self.circuit_breaker_threshold) {
            return Err(SchedulerError::InvalidArgument(format!(
                "circuit_breaker_threshold must be within 1..=50 (got {})",
                self.circuit_breaker_threshold
            )));
        }
        if self.heartbeat_skip_if_idle_days > 365 {
            return Err(SchedulerError::InvalidArgument(format!(
                "heartbeat_skip_if_idle_days must be within 0..=365 (got {})",
                self.heartbeat_skip_if_idle_days
            )));
        }
        if let Some(ref prompt) = self.heartbeat_prompt
            && prompt.len() > MAX_HEARTBEAT_PROMPT_BYTES
        {
            return Err(SchedulerError::InvalidArgument(format!(
                "heartbeat_prompt exceeds {MAX_HEARTBEAT_PROMPT_BYTES} bytes"
            )));
        }

        parse_hh_mm(&self.quiet_hours_start)?;
        parse_hh_mm(&self.quiet_hours_end)?;
        if self.quiet_hours_enabled && self.quiet_hours_start == self.quiet_hours_end {
            return Err(SchedulerError::InvalidArgument(
                "quiet_hours_start and quiet_hours_end cannot be identical when quiet hours are enabled"
                    .to_owned(),
            ));
        }

        #[cfg(feature = "host")]
        {
            if let Some(ref tz) = self.default_timezone {
                crate::time::parse_timezone(tz)?;
            }
            if self.heartbeat_enabled {
                crate::time::CronExpr::parse(&self.heartbeat_cron)?;
            }
        }

        Ok(())
    }

    /// Resolves a validated [`SchedulerRuntimeConfig`] from a host-managed
    /// [`ExtensionConfigSnapshot`] (`revision > 0`), falling back cleanly to `defaults` on bare
    /// kernels (`revision == 0`).
    pub fn from_snapshot(snapshot: &ExtensionConfigSnapshot, defaults: &Self) -> Result<Self> {
        if snapshot.revision == 0 && snapshot.values.is_empty() {
            return Ok(defaults.clone());
        }

        let default_timezone = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_TIMEZONE)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let quiet_hours_enabled = snapshot
            .values
            .get(CONFIG_KEY_QUIET_HOURS_ENABLED)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(defaults.quiet_hours_enabled);

        let quiet_hours_start = snapshot
            .values
            .get(CONFIG_KEY_QUIET_HOURS_START)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| defaults.quiet_hours_start.clone(), str::to_owned);

        let quiet_hours_end = snapshot
            .values
            .get(CONFIG_KEY_QUIET_HOURS_END)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| defaults.quiet_hours_end.clone(), str::to_owned);

        let heartbeat_enabled = snapshot
            .values
            .get(CONFIG_KEY_HEARTBEAT_ENABLED)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(defaults.heartbeat_enabled);

        let heartbeat_cron = snapshot
            .values
            .get(CONFIG_KEY_HEARTBEAT_CRON)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| defaults.heartbeat_cron.clone(), str::to_owned);

        let heartbeat_skip_if_idle_days = snapshot
            .values
            .get(CONFIG_KEY_HEARTBEAT_SKIP_IF_IDLE_DAYS)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(defaults.heartbeat_skip_if_idle_days);

        let heartbeat_prompt = snapshot
            .values
            .get(CONFIG_KEY_HEARTBEAT_PROMPT)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let min_interval_secs = snapshot
            .values
            .get(CONFIG_KEY_MIN_INTERVAL_SECS)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.min_interval_secs);

        let default_misfire_grace_secs = snapshot
            .values
            .get(CONFIG_KEY_DEFAULT_MISFIRE_GRACE_SECS)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.default_misfire_grace_secs);

        let circuit_breaker_threshold = snapshot
            .values
            .get(CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(defaults.circuit_breaker_threshold);

        let cfg = Self {
            default_timezone,
            quiet_hours_enabled,
            quiet_hours_start,
            quiet_hours_end,
            heartbeat_enabled,
            heartbeat_cron,
            heartbeat_skip_if_idle_days,
            heartbeat_prompt,
            min_interval_secs,
            default_misfire_grace_secs,
            circuit_breaker_threshold,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}

/// Parses an exact 24-hour `"HH:MM"` wall-clock string into `(hour, minute)`.
pub fn parse_hh_mm(raw: &str) -> Result<(u8, u8)> {
    let trimmed = raw.trim();
    let Some((hh, mm)) = trimmed.split_once(':') else {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid HH:MM wall-clock '{raw}' (expected HH:MM)"
        )));
    };
    if hh.len() != 2 || mm.len() != 2 {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid HH:MM wall-clock '{raw}' (expected 2-digit HH:MM)"
        )));
    }
    let hour = hh
        .parse::<u8>()
        .map_err(|_| SchedulerError::InvalidArgument(format!("invalid hour in '{raw}'")))?;
    let minute = mm
        .parse::<u8>()
        .map_err(|_| SchedulerError::InvalidArgument(format!("invalid minute in '{raw}'")))?;
    if hour > 23 || minute > 59 {
        return Err(SchedulerError::InvalidArgument(format!(
            "HH:MM out of range in '{raw}' (expected 00:00..=23:59)"
        )));
    }
    Ok((hour, minute))
}
