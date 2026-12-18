// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical constants, typed errors, domain enums, validation helpers, and wire/CLI DTOs for
//! `om-ext-scheduler`.

use std::fmt;

use proto::actor::Actor;
use proto::event::Priority;
use proto::permissions::{is_valid_signal_name, is_valid_signal_pattern};
use proto::{BotId, Map, Value};
#[cfg(feature = "host")]
use sdk::ExtensionHandlerError;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical extension identifier declared in `extension.toml`.
pub const SCHEDULER_EXTENSION_ID: &str = "scheduler";
/// Control Plane namespace registered by this extension (`scheduler.*`).
pub const SCHEDULER_CONTROL_NAMESPACE: &str = "scheduler";
/// Raw Foreground capability group name (`ext_scheduler_jobs__*`).
pub const SCHEDULER_JOBS_GROUP: &str = "jobs";
/// Raw Bot capability group name (`ext_scheduler_wake__*`).
pub const SCHEDULER_WAKE_GROUP: &str = "wake";

/// Foreground tool creating or upserting a persistent job (`ext_scheduler_jobs__create`).
pub const TOOL_JOBS_CREATE: &str = "create";
/// Foreground tool listing jobs (`ext_scheduler_jobs__list`).
pub const TOOL_JOBS_LIST: &str = "list";
/// Foreground tool updating or pausing/resuming a job (`ext_scheduler_jobs__update`).
pub const TOOL_JOBS_UPDATE: &str = "update";
/// Foreground tool cancelling a job (`ext_scheduler_jobs__cancel`).
pub const TOOL_JOBS_CANCEL: &str = "cancel";

/// Bot tool setting or replacing a self-wakeup timer/signal watch (`ext_scheduler_wake__set`).
pub const TOOL_WAKE_SET: &str = "set";
/// Bot tool listing active self-wakeups (`ext_scheduler_wake__list`).
pub const TOOL_WAKE_LIST: &str = "list";
/// Bot tool cancelling a self-wakeup (`ext_scheduler_wake__cancel`).
pub const TOOL_WAKE_CANCEL: &str = "cancel";

/// Named `BeforeInfer` hook injecting local wall-clock time and read-only pending summaries into `Zone 3A`.
pub const HOOK_SCHEDULER_AWARENESS: &str = "scheduler_awareness";

/// Control action returning live engine health, timezone, quiet hours, Heartbeat, and counts.
pub const CONTROL_STATUS: &str = "status";
/// Control action returning windowed aggregate run statistics.
pub const CONTROL_STATS: &str = "stats";
/// Control action backing `ext.config.test` (`scheduler.test_config`).
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// Control action expanding upcoming scheduled occurrences over a date range.
pub const CONTROL_CALENDAR: &str = "calendar";
/// Control action exporting scheduled jobs as JSON or Markdown.
pub const CONTROL_EXPORT: &str = "export";
/// Control action listing jobs with filters and cursor pagination.
pub const CONTROL_JOB_LIST: &str = "job.list";
/// Control action inspecting one job with predicted fires and recent runs.
pub const CONTROL_JOB_GET: &str = "job.get";
/// Control action creating or upserting a job.
pub const CONTROL_JOB_CREATE: &str = "job.create";
/// Control action updating or pausing/resuming a job.
pub const CONTROL_JOB_UPDATE: &str = "job.update";
/// Control action cancelling one job.
pub const CONTROL_JOB_CANCEL: &str = "job.cancel";
/// Control action atomically cancelling matching jobs.
pub const CONTROL_JOB_CANCEL_BATCH: &str = "job.cancel_batch";
/// Control action dry-run validating a trigger and previewing future local fire timestamps.
pub const CONTROL_JOB_PREVIEW: &str = "job.preview";
/// Control action firing (or dry-run rendering) a job immediately.
pub const CONTROL_JOB_TRIGGER: &str = "job.trigger";
/// Control action listing immutable job run audit logs.
pub const CONTROL_RUN_LIST: &str = "run.list";
/// Control action inspecting one run audit record in full.
pub const CONTROL_RUN_GET: &str = "run.get";

/// Declared custom signal emitted when a job is created, updated, paused, resumed, completed, or cancelled.
pub const SIGNAL_JOB_CHANGED: &str = "scheduler.job.changed";
/// Declared custom signal emitted when a scheduled run is dispatched.
pub const SIGNAL_RUN_FIRED: &str = "scheduler.run.fired";
/// Declared custom signal emitted when a scheduled run is skipped or quiet-deferred.
pub const SIGNAL_RUN_SKIPPED: &str = "scheduler.run.skipped";
/// Declared custom signal emitted when a scheduled dispatch fails (including circuit-breaker trips).
pub const SIGNAL_RUN_FAILED: &str = "scheduler.run.failed";
/// Signal name prefix emitted by zero-LLM `TargetSpec::Signal` jobs (`scheduler.tick.<slug>`).
pub const SIGNAL_TICK_PREFIX: &str = "scheduler.tick.";

/// Declarative config field keys (`extension.toml` `[config]`).
pub const CONFIG_KEY_DEFAULT_TIMEZONE: &str = "default_timezone";
pub const CONFIG_KEY_QUIET_HOURS_ENABLED: &str = "quiet_hours_enabled";
pub const CONFIG_KEY_QUIET_HOURS_START: &str = "quiet_hours_start";
pub const CONFIG_KEY_QUIET_HOURS_END: &str = "quiet_hours_end";
pub const CONFIG_KEY_HEARTBEAT_ENABLED: &str = "heartbeat_enabled";
pub const CONFIG_KEY_HEARTBEAT_CRON: &str = "heartbeat_cron";
pub const CONFIG_KEY_HEARTBEAT_SKIP_IF_IDLE_DAYS: &str = "heartbeat_skip_if_idle_days";
pub const CONFIG_KEY_HEARTBEAT_PROMPT: &str = "heartbeat_prompt";
pub const CONFIG_KEY_MIN_INTERVAL_SECS: &str = "min_interval_secs";
pub const CONFIG_KEY_DEFAULT_MISFIRE_GRACE_SECS: &str = "default_misfire_grace_secs";
pub const CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD: &str = "circuit_breaker_threshold";

/// Canonical `owner_scope` shared by `Actor::Foreground` and `Actor::Control`.
pub const OWNER_SCOPE_USER: &str = "user";
/// Canonical `owner_scope` reserved for host/config-managed system jobs.
pub const OWNER_SCOPE_SYSTEM: &str = "system";
/// Stable upsert key for the config-managed proactive Heartbeat job.
pub const HEARTBEAT_JOB_KEY: &str = "system:heartbeat";
/// Stable `managed_by` sentinel for the config-managed proactive Heartbeat job.
pub const HEARTBEAT_MANAGED_BY: &str = "config:heartbeat";
/// Default upsert key for Bot self-wakeups (`ext_scheduler_wake__set`).
pub const DEFAULT_WAKE_KEY: &str = "default";
/// Reserved `key` prefix forbidden for non-managed callers.
pub const RESERVED_SYSTEM_KEY_PREFIX: &str = "system:";

/// Hard safety ceiling on active/paused jobs in `owner_scope = "user"`.
pub const MAX_ACTIVE_JOBS_USER: usize = 100;
/// Hard safety ceiling on active/paused wakes owned by a single specialist Bot.
pub const MAX_ACTIVE_JOBS_PER_BOT: usize = 8;
/// Hard safety ceiling on active/paused jobs owned by a single sibling extension.
pub const MAX_ACTIVE_JOBS_PER_EXTENSION: usize = 32;
/// Maximum UTF-8 byte length of a job `title` (`120` chars/bytes).
pub const MAX_TITLE_CHARS: usize = 120;
/// Maximum length of a job `key` (`128` ASCII chars).
pub const MAX_KEY_LEN: usize = 128;
/// Maximum UTF-8 byte length of a job `prompt` (`16 KiB`).
pub const MAX_PROMPT_BYTES: usize = 16 * 1024;
/// Maximum number of tags attached to a job.
pub const MAX_TAGS_PER_JOB: usize = 8;
/// Maximum UTF-8 byte length of a single tag.
pub const MAX_TAG_BYTES: usize = 48;
/// Maximum serialized JSON byte length of `JobRecord.metadata` (`4 KiB`).
pub const MAX_METADATA_BYTES: usize = 4 * 1024;
/// Maximum UTF-8 byte budget injected into `Zone 3A` by `scheduler_awareness`.
pub const MAX_AWARENESS_BYTES: usize = 1_024;
/// Maximum serialized byte length of `<trigger_signal_payload>` embedded into a Bot wake message (`4 KiB`).
pub const MAX_TRIGGER_SIGNAL_PAYLOAD_BYTES: usize = 4 * 1024;
/// Retention horizon in days for `job_runs` and terminal (`completed`/`cancelled`) jobs.
pub const RETENTION_DAYS: i64 = 30;
/// Maximum date span in days accepted by `scheduler.calendar`.
pub const MAX_CALENDAR_SPAN_DAYS: i64 = 90;
/// Default number of preview occurrences returned by `scheduler.job.preview`.
pub const DEFAULT_PREVIEW_COUNT: usize = 5;
/// Maximum number of preview occurrences returned by `scheduler.job.preview`.
pub const MAX_PREVIEW_COUNT: usize = 20;
/// Maximum clock-skew tolerance for `at` timestamps in the immediate past (`5s`).
pub const AT_PAST_TOLERANCE_MS: i64 = 5_000;
/// Default cooldown in seconds for `idle` triggers (`1 hour`).
pub const DEFAULT_IDLE_COOLDOWN_SECS: u64 = 3_600;
/// Default cooldown in seconds for recurring (`one_shot = false`) `signal` triggers (`1 minute`).
pub const DEFAULT_SIGNAL_COOLDOWN_SECS: u64 = 60;
/// Safety TTL in ms for Foreground `in_flight` overlap tracking if a `TurnFinished` signal is missed (`15m`).
pub const FOREGROUND_IN_FLIGHT_TTL_MS: i64 = 15 * 60 * 1_000;

/// Typed errors produced by `om-ext-scheduler`.
#[derive(Debug, Error)]
pub enum SchedulerError {
    /// Invalid caller argument, cron syntax, timezone, policy combination, or quota violation.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Requested job or run was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Caller lacks permission for the target scope, managed job, or Bot/Extension target.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Active job quota exceeded for the caller's `owner_scope`.
    #[error("quota exceeded: {0}")]
    QuotaExceeded(String),
    /// SQLite persistence or migration failure.
    #[error("storage failed: {0}")]
    Storage(String),
    /// Network, SDK, or Control Plane transport failure.
    #[error("transport failed: {0}")]
    Transport(String),
    /// Local filesystem I/O failure.
    #[error("io failed: {0}")]
    Io(#[from] std::io::Error),
    /// Operation was cooperatively cancelled.
    #[error("cancelled")]
    Cancelled,
}

impl SchedulerError {
    /// Stable `snake_case` machine-readable error code for wire responses.
    #[inline]
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Unauthorized(_) => "unauthorized",
            Self::QuotaExceeded(_) => "quota_exceeded",
            Self::Storage(_) => "storage_failed",
            Self::Transport(_) => "transport_failed",
            Self::Io(_) => "io_failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Converts this error into an [`ExtensionHandlerError`] preserving stable machine codes.
    #[cfg(feature = "host")]
    #[must_use]
    pub fn into_handler_error(self) -> ExtensionHandlerError {
        ExtensionHandlerError::new(self.code(), self.to_string())
    }
}

/// Convenience result alias for `om-ext-scheduler`.
pub type Result<T> = std::result::Result<T, SchedulerError>;

/// Resolves the canonical `owner_scope` string for an authenticated [`Actor`].
///
/// Both `Actor::Foreground` and `Actor::Control` map to `"user"` so CLI/Desktop/Mobile clients and
/// Foreground seamlessly share and manage user-level job keys across devices.
#[must_use]
pub fn actor_owner_scope(actor: &Actor) -> String {
    match actor {
        Actor::Foreground | Actor::Control { .. } => OWNER_SCOPE_USER.to_owned(),
        Actor::Bot { id, .. } => format!("bot:{id}"),
        Actor::Extension { id } => format!("ext:{id}"),
    }
}

/// Returns `true` when `actor` has full administrative scope across all `owner_scope` values.
#[inline]
#[must_use]
pub const fn is_admin_actor(actor: &Actor) -> bool {
    matches!(actor, Actor::Foreground | Actor::Control { .. })
}

/// Lifecycle state of a persisted scheduled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Eligible to fire on its next scheduled instant, idle threshold, or matching signal.
    Active,
    /// Temporarily halted (manually, by circuit breaker, or because target Bot closed with `pause`).
    Paused,
    /// Reached a natural terminal completion (`at`, `one_shot` signal, `max_runs`, or `expires_at`).
    Completed,
    /// Explicitly cancelled by an operator, Foreground, owning Bot, or Bot-close reaping.
    Cancelled,
}

impl JobStatus {
    /// Stable lowercase database/wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses a stored database/wire status string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid job status '{other}'"
            ))),
        }
    }

    /// Returns `true` when this job counts against active/paused quotas and holds a unique `key`.
    #[inline]
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Active | Self::Paused)
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Status filter accepted by `scheduler.job.list` and `ext_scheduler_jobs__list`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatusFilter {
    /// Active jobs only.
    Active,
    /// Paused jobs only.
    Paused,
    /// Active and paused jobs (default).
    #[default]
    ActiveOrPaused,
    /// Naturally completed jobs only.
    Completed,
    /// Cancelled jobs only.
    Cancelled,
    /// All jobs regardless of status.
    All,
}

impl JobStatusFilter {
    /// Parses a CLI/RPC status filter string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "active_or_paused" | "live" => Ok(Self::ActiveOrPaused),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "all" => Ok(Self::All),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid status filter '{other}' (expected active, paused, active_or_paused, completed, cancelled, or all)"
            ))),
        }
    }
}

/// Quiet-hours disposition governing exclusively `TargetSpec::Foreground` jobs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuietPolicy {
    /// Delay execution until `quiet_hours_end` if a scheduled instant lands inside quiet hours.
    #[default]
    Defer,
    /// Execute during quiet hours tagged with explicit guidance not to `send()` non-urgent alerts.
    RunSilent,
    /// Execute during quiet hours tagged as an explicit user alarm overriding quiet hours.
    Bypass,
}

impl QuietPolicy {
    /// Stable lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Defer => "defer",
            Self::RunSilent => "run_silent",
            Self::Bypass => "bypass",
        }
    }

    /// Parses a CLI/wire quiet-policy string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "defer" => Ok(Self::Defer),
            "run_silent" => Ok(Self::RunSilent),
            "bypass" => Ok(Self::Bypass),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid quiet_policy '{other}' (expected defer, run_silent, or bypass)"
            ))),
        }
    }
}

impl fmt::Display for QuietPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Disposition when a new trigger fires while the job's previous dispatch is still running.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlapPolicy {
    /// Skip this fire and wait for the next regular schedule tick.
    #[default]
    Skip,
    /// Record at most one pending catch-up fire to execute immediately when the target becomes idle.
    Coalesce,
    /// Enqueue onto the target's `PriorityInbox` regardless of current run state.
    Queue,
}

impl OverlapPolicy {
    /// Stable lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Coalesce => "coalesce",
            Self::Queue => "queue",
        }
    }

    /// Parses a CLI/wire overlap-policy string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "skip" => Ok(Self::Skip),
            "coalesce" => Ok(Self::Coalesce),
            "queue" => Ok(Self::Queue),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid overlap_policy '{other}' (expected skip, coalesce, or queue)"
            ))),
        }
    }
}

impl fmt::Display for OverlapPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Disposition for scheduled occurrences missed while `oms-ext-scheduler` or `oms` was offline.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MisfirePolicy {
    /// Fire once if within `default_misfire_grace_secs`; otherwise skip stale slots to the next future tick.
    #[default]
    SkipStale,
    /// Coalesce all missed occurrences into exactly one delayed fire annotated with `delayed_by`.
    RunOnce,
    /// Skip every missed occurrence unconditionally and advance to the next future tick.
    SkipAll,
}

impl MisfirePolicy {
    /// Stable lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SkipStale => "skip_stale",
            Self::RunOnce => "run_once",
            Self::SkipAll => "skip_all",
        }
    }

    /// Parses a CLI/wire misfire-policy string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "skip_stale" => Ok(Self::SkipStale),
            "run_once" => Ok(Self::RunOnce),
            "skip_all" => Ok(Self::SkipAll),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid misfire_policy '{other}' (expected skip_stale, run_once, or skip_all)"
            ))),
        }
    }
}

impl fmt::Display for MisfirePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Action taken on a `TargetSpec::Bot` job when its target Bot transitions to `BotStatus::Closed`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnBotClose {
    /// Permanently cancel the job (default).
    #[default]
    Cancel,
    /// Pause the job with `pause_reason = "bot_closed"`.
    Pause,
}

/// Canonical trigger specification persisted in `jobs.trigger_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerSpec {
    /// One-shot absolute UTC timestamp in milliseconds.
    At {
        /// Target Unix epoch timestamp in milliseconds.
        at_ms: i64,
    },
    /// Standard 5-field calendar cron evaluated in an IANA timezone.
    Cron {
        /// 5-field cron expression (`min hour dom month dow`).
        expr: String,
        /// Canonical IANA timezone identifier (e.g. `"Asia/Shanghai"`, `"UTC"`).
        tz: String,
    },
    /// Fixed relative recurring interval.
    Every {
        /// Base recurrence period in seconds (`>= config.min_interval_secs`).
        interval_secs: u64,
        /// Optional upper bound in seconds for deterministic-per-fire jitter (`<= interval_secs / 2`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jitter_secs: Option<u64>,
    },
    /// Fires at most once per real external `Foreground` activity window after quiet idle duration.
    Idle {
        /// Required continuous idle duration in seconds (`>= config.min_interval_secs`).
        idle_secs: u64,
        /// Minimum cooldown in seconds between successive idle fires.
        #[serde(default = "default_idle_cooldown_secs")]
        cooldown_secs: u64,
    },
    /// Event-driven trigger matching `Signal::Custom` on `SignalBus`, optionally raced with a timeout.
    Signal {
        /// Signal pattern validated via `proto::permissions::is_valid_signal_pattern` (forbids `scheduler.*`).
        pattern: String,
        /// Optional shallow dot-path equality filters applied to `CustomSignal.payload`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload_match: Option<Map<String, Value>>,
        /// When `true`, completes after first match or `timeout_at_ms`; when `false`, stays active with `cooldown_secs`.
        #[serde(default = "default_true")]
        one_shot: bool,
        /// Optional absolute UTC timeout deadline in ms (strictly permitted only when `one_shot == true`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_at_ms: Option<i64>,
        /// Optional cooldown in seconds between successive fires (strictly permitted only when `one_shot == false`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cooldown_secs: Option<u64>,
    },
}

const fn default_idle_cooldown_secs() -> u64 {
    DEFAULT_IDLE_COOLDOWN_SECS
}

const fn default_true() -> bool {
    true
}

impl TriggerSpec {
    /// Stable lowercase discriminator matching JSON `kind`.
    #[inline]
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::At { .. } => "at",
            Self::Cron { .. } => "cron",
            Self::Every { .. } => "every",
            Self::Idle { .. } => "idle",
            Self::Signal { .. } => "signal",
        }
    }

    /// Returns `true` when this trigger naturally terminates after a single dispatch.
    #[inline]
    #[must_use]
    pub const fn is_one_shot(&self) -> bool {
        matches!(self, Self::At { .. } | Self::Signal { one_shot: true, .. })
    }
}

/// Flexible trigger input DTO accepted by `create` / `update` / `preview` before normalization into
/// [`TriggerSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerInput {
    /// One-shot trigger specifying either `at` (RFC 3339) or `after_secs` (mutually exclusive).
    At {
        /// RFC 3339 timestamp string (e.g. `"2026-12-16T09:00:00+08:00"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
        /// Relative delay in seconds from creation time (`>= 1`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_secs: Option<u64>,
    },
    /// Standard 5-field cron expression in optional IANA `tz` (defaults to effective config timezone).
    Cron {
        /// 5-field cron expression.
        expr: String,
        /// Optional IANA timezone override.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    /// Fixed recurring interval.
    Every {
        /// Interval in seconds (`>= config.min_interval_secs`).
        interval_secs: u64,
        /// Optional jitter bound in seconds (`<= interval_secs / 2`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jitter_secs: Option<u64>,
    },
    /// Idle trigger firing once per real external Foreground activity window.
    Idle {
        /// Idle duration in seconds (`>= config.min_interval_secs`).
        idle_secs: u64,
        /// Optional minimum cooldown in seconds (default `3600`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cooldown_secs: Option<u64>,
    },
    /// Signal trigger matching `Signal::Custom`, optionally raced with `timeout_secs` / `timeout_at`.
    Signal {
        /// Custom signal pattern (`"*"` or `"<ns>.*"` or `"<ns>.<event>"`; forbids `"scheduler.*"`).
        pattern: String,
        /// Optional flat dot-path payload equality filter.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload_match: Option<Map<String, Value>>,
        /// One-shot race mode (`true`, default) vs standing listener (`false`).
        #[serde(default = "default_true")]
        one_shot: bool,
        /// Optional relative fallback timeout in seconds (`one_shot == true` only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
        /// Optional absolute RFC 3339 fallback timeout (`one_shot == true` only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_at: Option<String>,
        /// Optional cooldown in seconds (`one_shot == false` only; defaults to `60`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cooldown_secs: Option<u64>,
    },
}

/// Canonical dispatch target persisted in `jobs.target_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TargetSpec {
    /// Wake `Foreground` via crash-safe idempotent `timeline.submit`.
    Foreground {
        /// Full instruction delivered inside `<scheduled_task>`.
        prompt: String,
    },
    /// Wake an existing persistent `Bot` directly via global idempotent `bot.talk`.
    Bot {
        /// Persistent target [`BotId`].
        bot_id: BotId,
        /// Full instruction delivered inside `<scheduled_task>`.
        prompt: String,
        /// Cleanup policy when `bot_id` closes (`cancel` default | `pause`).
        #[serde(default)]
        on_bot_close: OnBotClose,
    },
    /// Spawn a fresh isolated `in_roster = false` ephemeral `Bot` per fire and close it on completion.
    EphemeralBot {
        /// Short handle prefix for spawned Bot instances.
        name: String,
        /// One-sentence responsibility summary.
        role: String,
        /// Optional detailed domain system prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// Task prompt delivered to the spawned Bot.
        prompt: String,
        /// Optional namespaced capability groups mounted via `BotPolicy`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        groups: Option<Vec<String>>,
        /// Optional cloud skill names mounted via `BotPolicy`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skills: Option<Vec<String>>,
    },
    /// Emit a zero-LLM custom signal `"scheduler.tick.<slug>"` on `SignalBus`.
    Signal {
        /// Single-segment signal suffix (`scheduler.tick.<slug>`, no `.`).
        slug: String,
        /// Structured JSON data embedded in the emitted tick payload.
        #[serde(default)]
        data: Value,
    },
}

impl TargetSpec {
    /// Stable lowercase discriminator matching JSON `kind` and `jobs.target_kind`.
    #[inline]
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Foreground { .. } => "foreground",
            Self::Bot { .. } => "bot",
            Self::EphemeralBot { .. } => "ephemeral_bot",
            Self::Signal { .. } => "signal",
        }
    }

    /// Returns the targeted persistent [`BotId`] when `self` is [`TargetSpec::Bot`].
    #[inline]
    #[must_use]
    pub const fn target_bot_id(&self) -> Option<&BotId> {
        match self {
            Self::Bot { bot_id, .. } => Some(bot_id),
            _ => None,
        }
    }

    /// Validates target invariants (non-empty prompt, byte bounds, single-segment signal slug).
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Foreground { prompt } | Self::Bot { prompt, .. } => validate_prompt(prompt),
            Self::EphemeralBot {
                name,
                role,
                instructions,
                prompt,
                ..
            } => {
                if name.trim().is_empty() || name.len() > 64 {
                    return Err(SchedulerError::InvalidArgument(
                        "ephemeral_bot.name must be 1..=64 non-whitespace chars".to_owned(),
                    ));
                }
                if role.trim().is_empty() || role.len() > 256 {
                    return Err(SchedulerError::InvalidArgument(
                        "ephemeral_bot.role must be 1..=256 non-whitespace chars".to_owned(),
                    ));
                }
                if let Some(inst) = instructions
                    && inst.len() > MAX_PROMPT_BYTES
                {
                    return Err(SchedulerError::InvalidArgument(format!(
                        "ephemeral_bot.instructions exceeds {MAX_PROMPT_BYTES} bytes"
                    )));
                }
                validate_prompt(prompt)
            }
            Self::Signal { slug, data } => {
                validate_tick_slug(slug)?;
                let encoded = serde_json::to_vec(data).map_err(|err| {
                    SchedulerError::InvalidArgument(format!("invalid signal data JSON: {err}"))
                })?;
                if encoded.len() > 32 * 1024 {
                    return Err(SchedulerError::InvalidArgument(
                        "target.data exceeds 32 KiB limit for signal ticks".to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Outcome recorded for each execution attempt in `job_runs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// Trigger dispatched cleanly to kernel/SignalBus.
    Dispatched,
    /// Skipped because previous dispatch was still running (`overlap_policy = skip` or `coalesce`).
    SkippedOverlap,
    /// Delayed to `quiet_hours_end` (`quiet_policy = defer` on `Foreground`).
    DeferredQuiet,
    /// Skipped due to downtime exceeding grace window (`misfire_policy = skip_stale | skip_all`).
    SkippedMisfire,
    /// Heartbeat short-circuited because user inactivity exceeded `heartbeat_skip_if_idle_days`.
    SkippedIdleInactive,
    /// Dispatch failed with an error (incrementing `consecutive_failures`).
    Failed,
}

impl RunOutcome {
    /// Stable lowercase database/wire string.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dispatched => "dispatched",
            Self::SkippedOverlap => "skipped_overlap",
            Self::DeferredQuiet => "deferred_quiet",
            Self::SkippedMisfire => "skipped_misfire",
            Self::SkippedIdleInactive => "skipped_idle_inactive",
            Self::Failed => "failed",
        }
    }

    /// Parses a stored database/wire outcome string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "dispatched" => Ok(Self::Dispatched),
            "skipped_overlap" => Ok(Self::SkippedOverlap),
            "deferred_quiet" => Ok(Self::DeferredQuiet),
            "skipped_misfire" => Ok(Self::SkippedMisfire),
            "skipped_idle_inactive" => Ok(Self::SkippedIdleInactive),
            "failed" => Ok(Self::Failed),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid run outcome '{other}'"
            ))),
        }
    }
}

impl fmt::Display for RunOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cause recorded for a job fire attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiredReason {
    /// Scheduled wall-clock instant or interval arrived.
    TimerElapsed,
    /// Idle threshold elapsed after real external Foreground activity.
    IdleElapsed,
    /// Matching `Signal::Custom` arrived on `SignalBus`.
    SignalMatched,
    /// One-shot signal watch reached its fallback timeout deadline.
    SignalTimeout,
    /// Deferred coalesce fire executed once the receiver returned to `Idle`.
    CoalescedReady,
    /// Explicitly triggered by an operator via `scheduler.job.trigger`.
    ManualTrigger,
}

impl FiredReason {
    /// Stable lowercase database/wire string.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TimerElapsed => "timer_elapsed",
            Self::IdleElapsed => "idle_elapsed",
            Self::SignalMatched => "signal_matched",
            Self::SignalTimeout => "signal_timeout",
            Self::CoalescedReady => "coalesced_ready",
            Self::ManualTrigger => "manual_trigger",
        }
    }

    /// Parses a stored database/wire fired-reason string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "timer_elapsed" => Ok(Self::TimerElapsed),
            "idle_elapsed" => Ok(Self::IdleElapsed),
            "signal_matched" => Ok(Self::SignalMatched),
            "signal_timeout" => Ok(Self::SignalTimeout),
            "coalesced_ready" => Ok(Self::CoalescedReady),
            "manual_trigger" => Ok(Self::ManualTrigger),
            other => Err(SchedulerError::InvalidArgument(format!(
                "invalid fired_reason '{other}'"
            ))),
        }
    }
}

impl fmt::Display for FiredReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted delivery context retained across quiet-hours deferral, overlap coalescing, or
/// failure-retry backoff so deferred/coalesced/retrying triggers preserve their original planned
/// schedule time, trigger cause, and optional signal payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDeliveryContext {
    /// Original trigger cause (for example `FiredReason::TimerElapsed` or `FiredReason::SignalMatched`).
    pub fired_reason: FiredReason,
    /// Original planned UTC fire timestamp in ms before deferral, coalescing, or retry backoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_for_ms: Option<i64>,
    /// Optional truncated summary of the matching `CustomSignal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_summary: Option<Value>,
    /// Optional originating signal ID for `signal_max_hops` propagation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_signal_id: Option<String>,
}

/// Full persisted scheduled job record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    /// Globally unique immutable identifier (`"job_<12hex>"`).
    pub id: String,
    /// Canonical ownership namespace (`"user"`, `"bot:<id>"`, `"ext:<id>"`, `"system"`).
    pub owner_scope: String,
    /// Exact creating actor label (`"foreground"`, `"control:<src>"`, `"bot:<id>"`, `"ext:<id>"`).
    pub created_by_actor: String,
    /// Optional caller-scoped idempotent upsert key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Concise 1-line human-readable label surfaced in `Zone 3A` and UI lists.
    pub title: String,
    /// Current lifecycle state.
    pub status: JobStatus,
    /// Optional pause reason (`"manual"`, `"circuit_open"`, `"bot_closed"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// Optional config owner sentinel (`Some("config:heartbeat")`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_by: Option<String>,
    /// Normalized trigger specification.
    pub trigger: TriggerSpec,
    /// Target dispatch specification.
    pub target: TargetSpec,
    /// Scheduling priority delivered into `PriorityInbox`.
    pub priority: Priority,
    /// Quiet-hours disposition (`Some(...)` strictly for `TargetSpec::Foreground`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_policy: Option<QuietPolicy>,
    /// Overlap handling policy when target is busy.
    pub overlap_policy: OverlapPolicy,
    /// Misfire handling policy after downtime.
    pub misfire_policy: MisfirePolicy,
    /// Optional classification/linkage tags (`<= 8`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Optional structured pass-through metadata (`<= 4 KiB`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub metadata: Map<String, Value>,
    /// Optional maximum successful dispatch count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    /// Optional absolute expiry UTC timestamp in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// Next scheduled UTC fire timestamp in ms (`None` for pure un-timed signal or non-active jobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_at_ms: Option<i64>,
    /// Formatted next fire timestamp in the effective timezone (populated on API responses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_at: Option<String>,
    /// Seconds until `next_fire_at_ms` relative to response timestamp (populated on API responses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_in_secs: Option<i64>,
    /// `true` when a `coalesce` fire is queued awaiting target idle transition.
    #[serde(default)]
    pub pending_coalesce: bool,
    /// Optional persisted delivery context for quiet-deferred, coalesced, or retrying `Signal` fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_delivery: Option<PendingDeliveryContext>,
    /// Active spawned ephemeral Bot ID awaiting completion/reaping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_ephemeral_bot_id: Option<BotId>,
    /// Total successful dispatches.
    pub run_count: u64,
    /// Consecutive failed dispatches since last success or resume.
    pub consecutive_failures: u32,
    /// Timestamp of last dispatch attempt in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at_ms: Option<i64>,
    /// Creation timestamp in ms.
    pub created_at_ms: i64,
    /// Last modification timestamp in ms.
    pub updated_at_ms: i64,
}

/// Immutable audit record for one scheduled trigger evaluation/dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRunRecord {
    /// Unique run identifier (`"run_<12hex>"`).
    pub run_id: String,
    /// Owning job identifier.
    pub job_id: String,
    /// Planned UTC timestamp in ms (or trigger timestamp for signal/manual runs).
    pub scheduled_for_ms: i64,
    /// Actual evaluation/dispatch UTC timestamp in ms.
    pub fired_at_ms: i64,
    /// Outcome classification.
    pub outcome: RunOutcome,
    /// Trigger cause.
    pub fired_reason: FiredReason,
    /// Deterministic idempotency key passed to kernel syscalls.
    pub idempotency_key: String,
    /// Optional kernel dispatch receipt (`TimelineSubmitReceipt`, `BotTalkReceipt`, or spawned `bot_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<Value>,
    /// Optional truncated summary of the matching `CustomSignal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_summary: Option<Value>,
    /// Optional error message when `outcome == RunOutcome::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Dispatch wall-clock latency in milliseconds.
    pub duration_ms: u64,
}

// ---------------------------------------------------------------------------
// Control Plane & Client DTOs (15 symmetric scheduler.* RPCs)
// ---------------------------------------------------------------------------

/// Response for `scheduler.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerStatusReport {
    /// Effective IANA timezone currently active.
    pub timezone: String,
    /// `true` when `default_timezone` is explicitly configured (`false` on host OS / `UTC` fallback).
    #[serde(default)]
    pub timezone_configured: bool,
    /// Formatted current local wall-clock time.
    pub local_time: String,
    /// Current Unix epoch timestamp in ms.
    pub now_ms: i64,
    /// Whether quiet hours are enabled in config.
    pub quiet_hours_enabled: bool,
    /// Whether the current instant falls inside quiet hours.
    pub quiet_hours_active: bool,
    /// Configured quiet-hours window (`"23:00-08:00"`).
    pub quiet_hours_window: String,
    /// Next quiet-hours boundary transition formatted in local time (when enabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours_next_change: Option<String>,
    /// Live managed Heartbeat summary.
    pub heartbeat: HeartbeatStatusView,
    /// Counts of persisted jobs by status.
    pub counts: JobStatusCounts,
    /// Next earliest active scheduled occurrence across all jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_job: Option<NextJobBrief>,
    /// Last observed real external `Foreground` activity timestamp in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_external_fg_activity_ms: Option<i64>,
    /// Active SQLite schema version.
    pub schema_version: u32,
    /// On-disk size of `scheduler.db` in bytes.
    pub db_size_bytes: u64,
    /// Active config revision (`0` when running standalone fallback config).
    pub config_revision: u64,
}

/// Summary of the config-managed proactive Heartbeat job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatStatusView {
    /// Whether `heartbeat_enabled` is true.
    pub enabled: bool,
    /// Managed job ID when present in SQLite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Configured 5-field cron expression.
    pub cron: String,
    /// Configured idle-inactivity skip threshold in days (`0` = disabled).
    pub skip_if_idle_days: u32,
    /// Next scheduled Heartbeat timestamp formatted in local time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_at: Option<String>,
    /// Last Heartbeat execution timestamp in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at_ms: Option<i64>,
    /// Outcome of the most recent Heartbeat run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<RunOutcome>,
}

/// Job counters grouped by [`JobStatus`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatusCounts {
    /// Active jobs.
    pub active: u64,
    /// Paused jobs (`manual`, `circuit_open`, or `bot_closed`).
    pub paused: u64,
    /// Paused jobs specifically tripped by the circuit breaker.
    pub circuit_open: u64,
    /// Completed jobs retained in SQLite.
    pub completed: u64,
    /// Cancelled jobs retained in SQLite.
    pub cancelled: u64,
    /// Active jobs listening for `Signal::Custom`.
    pub signal_watches: u64,
}

/// Compact descriptor for the soonest upcoming scheduled job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextJobBrief {
    /// Job ID.
    pub job_id: String,
    /// Job short title.
    pub title: String,
    /// Target kind string.
    pub target_kind: String,
    /// Formatted next fire local timestamp.
    pub next_fire_at: String,
    /// Seconds remaining.
    pub next_fire_in_secs: i64,
}

/// Request for `scheduler.stats`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerStatsRequest {
    /// Aggregation window: `"24h"` (default), `"7d"`, or `"30d"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// Response for `scheduler.stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerStatsReport {
    /// Normalized window label (`"24h"`, `"7d"`, `"30d"`).
    pub window: String,
    /// Inclusive window start UTC ms.
    pub since_ms: i64,
    /// Window end UTC ms.
    pub until_ms: i64,
    /// Total run rows inside the window.
    pub total_runs: u64,
    /// Counts grouped by [`RunOutcome`].
    pub by_outcome: RunOutcomeCounts,
    /// Counts of live jobs grouped by `target_kind`.
    pub active_by_target: Map<String, Value>,
    /// Counts of live jobs grouped by `trigger_kind`.
    pub active_by_trigger: Map<String, Value>,
    /// Number of currently circuit-broken jobs.
    pub circuit_open_jobs: u64,
}

/// Windowed run counters grouped by [`RunOutcome`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOutcomeCounts {
    /// Dispatched runs.
    pub dispatched: u64,
    /// Overlap-skipped runs.
    pub skipped_overlap: u64,
    /// Quiet-deferred runs.
    pub deferred_quiet: u64,
    /// Misfire-skipped runs.
    pub skipped_misfire: u64,
    /// Idle-inactive Heartbeat skips.
    pub skipped_idle_inactive: u64,
    /// Failed dispatches.
    pub failed: u64,
}

/// Response for `scheduler.test_config` (`ext.config.test`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerConfigTestReport {
    /// `true` when configuration and SQLite storage pass all checks.
    pub ok: bool,
    /// Resolved effective IANA timezone.
    pub effective_timezone: String,
    /// `true` when `default_timezone` is explicitly configured (`false` on host OS / `UTC` fallback).
    #[serde(default)]
    pub timezone_configured: bool,
    /// Human-readable diagnostic summary.
    pub summary: String,
    /// Next predicted Heartbeat local timestamp when Heartbeat is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_heartbeat_at: Option<String>,
    /// SQLite read/write round-trip latency in ms.
    pub db_latency_ms: u64,
}

/// Request for `scheduler.calendar`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarRequest {
    /// Inclusive window start UTC ms (default `now_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_ms: Option<i64>,
    /// Exclusive window end UTC ms (default `from_ms + 7 days`, max span `90 days`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_ms: Option<i64>,
    /// Optional IANA timezone for formatting output timestamps (default effective config timezone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    /// Optional target kind filter (`foreground`, `bot`, `ephemeral_bot`, `signal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    /// Optional tag filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Whether to include config-managed jobs such as `system:heartbeat` (default `true`).
    #[serde(default = "default_true")]
    pub include_managed: bool,
    /// Maximum returned occurrences (`1..=500`, default `200`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl Default for CalendarRequest {
    fn default() -> Self {
        Self {
            from_ms: None,
            to_ms: None,
            tz: None,
            target_kind: None,
            tag: None,
            include_managed: true,
            limit: None,
        }
    }
}

/// Single projected occurrence in `scheduler.calendar`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarOccurrence {
    /// Owning job ID.
    pub job_id: String,
    /// Optional job key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Job short title.
    pub title: String,
    /// Job tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Target kind string.
    pub target_kind: String,
    /// Scheduling priority.
    pub priority: Priority,
    /// Optional `managed_by` sentinel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_by: Option<String>,
    /// Nominal scheduled UTC ms before quiet-hours deferral.
    pub scheduled_at_ms: i64,
    /// Formatted nominal local timestamp.
    pub scheduled_at: String,
    /// Effective fire UTC ms after quiet-hours `defer` shift (equals `scheduled_at_ms` when unaffected).
    pub effective_at_ms: i64,
    /// Formatted effective local timestamp.
    pub effective_at: String,
    /// `true` when `quiet_policy = defer` shifts this occurrence out of quiet hours.
    pub quiet_deferred: bool,
}

/// Response for `scheduler.calendar`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarResponse {
    /// Formatting timezone applied to timestamps.
    pub timezone: String,
    /// Window start UTC ms.
    pub from_ms: i64,
    /// Window end UTC ms.
    pub to_ms: i64,
    /// Chronologically sorted projected occurrences.
    pub occurrences: Vec<CalendarOccurrence>,
    /// `true` when additional occurrences were truncated by `limit`.
    pub truncated: bool,
}

/// Request for `scheduler.job.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobListRequest {
    /// Status filter (default `active_or_paused`).
    #[serde(default)]
    pub status: JobStatusFilter,
    /// Optional target kind filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    /// Optional trigger kind filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_kind: Option<String>,
    /// Optional target `BotId` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Optional `owner_scope` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
    /// Optional tag filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Optional case-insensitive substring match against `title` and `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// Include config-managed jobs such as `system:heartbeat` (default `true`).
    #[serde(default = "default_true")]
    pub include_managed: bool,
    /// Opaque keyset pagination offset/cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Page size (`1..=100`, default `20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl Default for JobListRequest {
    fn default() -> Self {
        Self {
            status: JobStatusFilter::default(),
            target_kind: None,
            trigger_kind: None,
            bot_id: None,
            owner_scope: None,
            tag: None,
            search: None,
            include_managed: true,
            cursor: None,
            limit: None,
        }
    }
}

/// Response for `scheduler.job.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobListResponse {
    /// Effective timezone used to format `next_fire_at`.
    pub timezone: String,
    /// Matching jobs in this page.
    pub jobs: Vec<JobRecord>,
    /// `true` when more jobs follow `next_cursor`.
    pub has_more: bool,
    /// Cursor for fetching the next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Request for `scheduler.job.get`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobGetRequest {
    /// Locate by immutable `job_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Or locate live job by `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional `owner_scope` for `key` lookup (defaults to caller's scope; admin callers may override).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
}

/// Response for `scheduler.job.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobGetResponse {
    /// Effective timezone used for formatted previews.
    pub timezone: String,
    /// Full persisted job definition.
    pub job: JobRecord,
    /// Next up to 3 predicted local fire timestamps.
    pub upcoming_fires: Vec<PreviewFire>,
    /// Last up to 5 execution audit rows newest-first.
    pub recent_runs: Vec<JobRunRecord>,
}

/// Request for `scheduler.job.create` (Control Plane & engine request; also constructed from flat `ext_scheduler_jobs__create` args).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobCreateRequest {
    /// Short 1-line label (`1..=120` chars).
    pub title: String,
    /// Trigger definition (normalized on save).
    pub trigger: TriggerInput,
    /// Target dispatch definition (`kind` may default to `"foreground"` in tool normalization).
    pub target: TargetSpec,
    /// Optional caller-scoped idempotent upsert key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional scheduling priority (default `Priority::Normal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// Optional quiet-hours policy (valid strictly when `target` is `Foreground`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_policy: Option<QuietPolicy>,
    /// Optional overlap policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_policy: Option<OverlapPolicy>,
    /// Optional misfire policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misfire_policy: Option<MisfirePolicy>,
    /// Optional tags (`<= 8`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Optional structured pass-through metadata (`<= 4 KiB`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub metadata: Map<String, Value>,
    /// Optional max successful dispatch count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    /// Optional RFC 3339 expiry timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// Response for `scheduler.job.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCreateResponse {
    /// `"created"` or `"replaced"` (when upserting an existing live key).
    pub action: String,
    /// Persisted job summary.
    pub job: JobRecord,
}

/// Request for `scheduler.job.update` (Control Plane & engine request; also constructed from flat `ext_scheduler_jobs__update` args).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobUpdateRequest {
    /// Locate by `job_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Or locate by `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional `owner_scope` override for admin `key` lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
    /// Optional updated title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional updated trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TriggerInput>,
    /// Optional updated prompt for `foreground`/`bot`/`ephemeral_bot` targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional updated JSON `data` for `TargetSpec::Signal` targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Optional updated priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// Optional updated quiet-hours policy (`Foreground` targets only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_policy: Option<QuietPolicy>,
    /// Optional updated overlap policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_policy: Option<OverlapPolicy>,
    /// Optional updated misfire policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misfire_policy: Option<MisfirePolicy>,
    /// Optional replacement tag list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Optional replacement metadata object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Optional pause (`true`) or resume (`false`, clearing `consecutive_failures`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    /// Optional update (`Some(Some(n))`) or clear (`Some(None)`) for `max_runs`.
    #[serde(
        default,
        deserialize_with = "deserialize_nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_runs: Option<Option<u32>>,
    /// Optional update (`Some(Some(iso))`) or clear (`Some(None)`) for `expires_at`.
    #[serde(
        default,
        deserialize_with = "deserialize_nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<Option<String>>,
}

/// Deserializes a nullable patch field where omitted -> `None`, explicit JSON `null` ->
/// `Some(None)`, and a concrete value -> `Some(Some(val))`.
#[allow(clippy::option_option)]
pub(crate) fn deserialize_nullable_patch<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Response for `scheduler.job.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobUpdateResponse {
    /// Updated persisted job.
    pub job: JobRecord,
}

/// Request for `scheduler.job.cancel`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobCancelRequest {
    /// Locate by `job_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Or locate by `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional `owner_scope` override for admin `key` lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
}

/// Response for `scheduler.job.cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCancelResponse {
    /// Cancelled job ID.
    pub job_id: String,
    /// Optional job key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Resulting status (`JobStatus::Cancelled`).
    pub status: JobStatus,
}

/// Request for `scheduler.job.cancel_batch`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobCancelBatchRequest {
    /// Cancel live jobs targeting this `BotId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Cancel live jobs carrying this exact tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Cancel live jobs whose `key` starts with this prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    /// Cancel live jobs belonging to this `owner_scope` (sibling extensions are pinned to their own scope).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
}

/// Response for `scheduler.job.cancel_batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCancelBatchResponse {
    /// Number of jobs cancelled.
    pub cancelled: usize,
    /// IDs of cancelled jobs.
    pub job_ids: Vec<String>,
}

/// Request for `scheduler.job.preview` (pure read-only validation & future schedule preview).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobPreviewRequest {
    /// Candidate trigger specification to validate and project.
    pub trigger: TriggerInput,
    /// Optional target kind (`"foreground"` default) determining whether quiet hours apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    /// Optional quiet-hours policy (`Foreground` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_policy: Option<QuietPolicy>,
    /// Number of future occurrences to preview (`1..=20`, default `5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

/// Single projected occurrence in `scheduler.job.preview` or `scheduler.job.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewFire {
    /// Nominal scheduled UTC ms.
    pub scheduled_at_ms: i64,
    /// Formatted nominal local timestamp.
    pub scheduled_at: String,
    /// Effective fire UTC ms after quiet-hours deferral.
    pub effective_at_ms: i64,
    /// Formatted effective local timestamp.
    pub effective_at: String,
    /// `true` when shifted out of quiet hours by `quiet_policy = defer`.
    pub quiet_deferred: bool,
    /// Optional DST transition notice (e.g. `"dst_gap_shifted"` or `"dst_fold_first"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst_note: Option<String>,
}

/// Response for `scheduler.job.preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPreviewResponse {
    /// `true` when the candidate trigger is valid.
    pub valid: bool,
    /// Normalized [`TriggerSpec`].
    pub normalized_trigger: TriggerSpec,
    /// Effective timezone used to evaluate/format occurrences.
    pub timezone: String,
    /// Concise human-readable description of the trigger.
    pub description: String,
    /// Projected upcoming fire timestamps.
    pub upcoming_fires: Vec<PreviewFire>,
}

/// Request for `scheduler.job.trigger`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobTriggerRequest {
    /// Locate by `job_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Or locate by `key` (supports `"system:heartbeat"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional `owner_scope` override for admin `key` lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
    /// Ignore quiet hours during this manual fire (default `true` for manual trigger).
    #[serde(default = "default_true")]
    pub bypass_quiet: bool,
    /// When `true`, renders the exact message/signal payload without dispatching or mutating state.
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for JobTriggerRequest {
    fn default() -> Self {
        Self {
            job_id: None,
            key: None,
            owner_scope: None,
            bypass_quiet: true,
            dry_run: false,
        }
    }
}

/// Response for `scheduler.job.trigger`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobTriggerResponse {
    /// Job ID.
    pub job_id: String,
    /// `true` when run in dry-run preview mode.
    pub dry_run: bool,
    /// Recorded run outcome when `dry_run == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<JobRunRecord>,
    /// Rendered message text or signal payload preview.
    pub rendered_payload: String,
}

/// Request for `scheduler.run.list`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunListRequest {
    /// Optional filter to one `job_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Optional filter by [`RunOutcome`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RunOutcome>,
    /// Optional inclusive lower bound on `fired_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Optional exclusive upper bound on `fired_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// Opaque pagination cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Page size (`1..=100`, default `20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Response for `scheduler.run.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunListResponse {
    /// Audit rows newest-first.
    pub runs: Vec<JobRunRecord>,
    /// `true` when additional rows exist.
    pub has_more: bool,
    /// Pagination cursor for the next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Request for `scheduler.run.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunGetRequest {
    /// Target run ID.
    pub run_id: String,
}

/// Response for `scheduler.run.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunGetResponse {
    /// Full audit record.
    pub run: JobRunRecord,
}

/// Output format for `scheduler.export`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Structured JSON snapshot.
    #[default]
    Json,
    /// Human-readable Markdown schedule table.
    Markdown,
}

/// Request for `scheduler.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerExportRequest {
    /// Output format (`"json"` default or `"markdown"`).
    #[serde(default)]
    pub format: ExportFormat,
    /// Include config-managed jobs such as `system:heartbeat` (default `true`).
    #[serde(default = "default_true")]
    pub include_managed: bool,
    /// Include terminal (`completed`/`cancelled`) jobs (default `false`).
    #[serde(default)]
    pub include_terminal: bool,
}

impl Default for SchedulerExportRequest {
    fn default() -> Self {
        Self {
            format: ExportFormat::default(),
            include_managed: true,
            include_terminal: false,
        }
    }
}

/// Response for `scheduler.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerExportResponse {
    /// Output format produced.
    pub format: ExportFormat,
    /// Effective timezone.
    pub timezone: String,
    /// Export timestamp in UTC ms.
    pub exported_at_ms: i64,
    /// Number of exported jobs.
    pub job_count: usize,
    /// Exported job records (populated for both JSON and Markdown callers).
    pub jobs: Vec<JobRecord>,
    /// Rendered Markdown document when `format == ExportFormat::Markdown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
}

// ---------------------------------------------------------------------------
// Shared Pure Validators
// ---------------------------------------------------------------------------

/// Validates a job `title` (`1..=120` non-whitespace chars, normalized single-line).
pub fn validate_title(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SchedulerError::InvalidArgument(
            "title must not be empty".to_owned(),
        ));
    }
    let single_line: String = trimmed
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if single_line.chars().count() > MAX_TITLE_CHARS {
        return Err(SchedulerError::InvalidArgument(format!(
            "title exceeds {MAX_TITLE_CHARS} characters"
        )));
    }
    Ok(single_line)
}

/// Validates a job `key` (`1..=128` ASCII `[a-zA-Z0-9:._-]`, rejecting `"system:"` unless `allow_system`).
pub fn validate_key(raw: &str, allow_system: bool) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_KEY_LEN {
        return Err(SchedulerError::InvalidArgument(format!(
            "key must be 1..={MAX_KEY_LEN} ASCII characters"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
    {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid key '{trimmed}' (allowed ASCII [a-zA-Z0-9:._-])"
        )));
    }
    if !allow_system && trimmed.starts_with(RESERVED_SYSTEM_KEY_PREFIX) {
        return Err(SchedulerError::Unauthorized(format!(
            "key prefix '{RESERVED_SYSTEM_KEY_PREFIX}' is reserved for host-managed jobs"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Validates a non-empty agent prompt bounded to `MAX_PROMPT_BYTES`.
pub fn validate_prompt(raw: &str) -> Result<()> {
    if raw.trim().is_empty() {
        return Err(SchedulerError::InvalidArgument(
            "prompt must not be empty".to_owned(),
        ));
    }
    if raw.len() > MAX_PROMPT_BYTES {
        return Err(SchedulerError::InvalidArgument(format!(
            "prompt exceeds {MAX_PROMPT_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Validates and deduplicates job `tags` (`<= 8` entries, `1..=48` bytes each).
pub fn validate_tags(raw: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(raw.len());
    for tag in raw {
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_TAG_BYTES {
            return Err(SchedulerError::InvalidArgument(format!(
                "tag must be 1..={MAX_TAG_BYTES} bytes"
            )));
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    if out.len() > MAX_TAGS_PER_JOB {
        return Err(SchedulerError::InvalidArgument(format!(
            "tags exceed maximum of {MAX_TAGS_PER_JOB} entries"
        )));
    }
    Ok(out)
}

/// Validates serialized `metadata` size (`<= 4 KiB`).
pub fn validate_metadata(meta: &Map<String, Value>) -> Result<()> {
    if meta.is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec(meta)
        .map_err(|err| SchedulerError::InvalidArgument(format!("invalid metadata JSON: {err}")))?;
    if bytes.len() > MAX_METADATA_BYTES {
        return Err(SchedulerError::InvalidArgument(format!(
            "metadata exceeds {MAX_METADATA_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Validates a single-segment `TargetSpec::Signal` slug so `"scheduler.tick.<slug>"` satisfies
/// kernel `is_valid_signal_name` without embedded dots.
pub fn validate_tick_slug(slug: &str) -> Result<()> {
    let trimmed = slug.trim();
    if trimmed.is_empty() || trimmed.contains('.') {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid signal tick slug '{slug}' (must be a single lowercase segment without '.')"
        )));
    }
    let full = format!("{SIGNAL_TICK_PREFIX}{trimmed}");
    if !is_valid_signal_name(&full) {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid signal tick name '{full}'"
        )));
    }
    Ok(())
}

/// Validates a `TriggerSpec::Signal` pattern (must satisfy `is_valid_signal_pattern` and must not
/// target `scheduler.*` to prevent self-echo loops).
pub fn validate_signal_trigger_pattern(pattern: &str) -> Result<String> {
    let trimmed = pattern.trim();
    if !is_valid_signal_pattern(trimmed) {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid custom signal pattern '{trimmed}'"
        )));
    }
    if trimmed == SCHEDULER_CONTROL_NAMESPACE
        || trimmed.starts_with(&format!("{SCHEDULER_CONTROL_NAMESPACE}."))
    {
        return Err(SchedulerError::InvalidArgument(format!(
            "signal trigger pattern '{trimmed}' cannot match scheduler's own namespace"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Evaluates shallow dot-path JSON equality filters (`payload_match`) against a `CustomSignal.payload`.
#[must_use]
pub fn payload_matches(payload: &Value, filter: Option<&Map<String, Value>>) -> bool {
    let Some(map) = filter else {
        return true;
    };
    for (dot_path, expected) in map {
        let mut current = payload;
        for segment in dot_path.split('.') {
            match current {
                Value::Object(obj) => {
                    let Some(next) = obj.get(segment) else {
                        return false;
                    };
                    current = next;
                }
                _ => return false,
            }
        }
        if current != expected {
            return false;
        }
    }
    true
}

/// Parses human duration strings (`30s`, `5m`, `2h30m`, `1d`, `1w`, or raw integer seconds).
pub fn parse_duration_secs(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SchedulerError::InvalidArgument(
            "duration must not be empty".to_owned(),
        ));
    }
    if let Ok(plain) = trimmed.parse::<u64>() {
        return Ok(plain);
    }

    let mut total: u64 = 0;
    let mut num_buf = String::new();
    let mut saw_unit = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
            continue;
        }
        if ch.is_ascii_whitespace() {
            continue;
        }
        let val = num_buf
            .parse::<u64>()
            .map_err(|_| SchedulerError::InvalidArgument(format!("invalid duration '{raw}'")))?;
        num_buf.clear();
        let mult: u64 = match ch.to_ascii_lowercase() {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            'w' => 604_800,
            _ => {
                return Err(SchedulerError::InvalidArgument(format!(
                    "unsupported duration unit '{ch}' in '{raw}' (use s, m, h, d, w)"
                )));
            }
        };
        total = total
            .checked_add(val.saturating_mul(mult))
            .ok_or_else(|| SchedulerError::InvalidArgument(format!("duration overflow '{raw}'")))?;
        saw_unit = true;
    }
    if !num_buf.is_empty() || !saw_unit {
        return Err(SchedulerError::InvalidArgument(format!(
            "invalid duration '{raw}' (expected e.g. '5m', '2h30m', '1d', or integer seconds)"
        )));
    }
    Ok(total)
}

/// Formats an unsigned second duration compactly (`45s`, `5m`, `2h 15m`, `3d 4h`).
#[must_use]
pub fn format_duration_compact(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_secs = secs % 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else if mins > 0 {
        if rem_secs > 0 && mins < 5 {
            format!("{mins}m {rem_secs}s")
        } else {
            format!("{mins}m")
        }
    } else {
        format!("{rem_secs}s")
    }
}

/// Returns `true` when `timezone` is a `UTC` fallback identifier (`"UTC"` or `"Etc/UTC"`).
#[inline]
#[must_use]
pub fn is_utc_timezone(timezone: &str) -> bool {
    let trimmed = timezone.trim();
    trimmed.eq_ignore_ascii_case("UTC") || trimmed.eq_ignore_ascii_case("Etc/UTC")
}

/// Returns a concise model-facing timezone fallback note for `<scheduler_context>` when
/// `default_timezone` is unset and the effective timezone fell back to `UTC` / `Etc/UTC`.
#[must_use]
pub fn format_unconfigured_utc_notice(timezone: &str, timezone_configured: bool) -> Option<String> {
    if !timezone_configured && is_utc_timezone(timezone) {
        Some(format!(
            "timezone={timezone} (unconfigured host fallback — confirm the user's local timezone before scheduling local wall-clock times)"
        ))
    } else {
        None
    }
}

/// Formats a relative duration in seconds into concise human text (`"in 5m"`, `"in 2d 22h"`, `"now"`).
#[must_use]
pub fn format_relative_secs(delta_secs: i64) -> String {
    if delta_secs.abs() < 30 {
        return "now".to_owned();
    }
    let past = delta_secs < 0;
    let abs = delta_secs.unsigned_abs();
    let body = format_duration_compact(abs);
    if past {
        format!("{body} ago")
    } else {
        format!("in {body}")
    }
}
