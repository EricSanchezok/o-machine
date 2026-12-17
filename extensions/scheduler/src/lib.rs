// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable persistent scheduler, adaptive Bot sleep/wake, and proactive
//! Heartbeat extension for O-Machine (`om-ext-scheduler`), built exclusively on [`sdk`], [`host`],
//! and [`proto`] with zero direct production dependency on `kernel` or `gateway`.
//!
//! Delivered as two decoupled out-of-process binaries:
//! - `oms-ext-scheduler` (`host` feature): supervised extension daemon serving durable WAL SQLite
//!   schedules (`scheduler.db`), DST-safe `jiff` cron evaluation, default-ON proactive Heartbeat,
//!   exposure-split `ext_scheduler_jobs__*` / `ext_scheduler_wake__*` tools, `<1 ms` in-memory
//!   `BeforeInfer` awareness, and 15 `scheduler.*` Control Plane RPCs.
//! - `om-scheduler` (`client` feature): companion CLI automatically dispatched by `om scheduler ...`.

pub mod config;
pub mod contract;
pub mod env;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
pub(crate) mod engine;
#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
pub mod store;
#[cfg(feature = "host")]
pub mod time;

#[cfg(feature = "client")]
pub use client::SchedulerControlClient;
pub use config::{
    DEFAULT_CIRCUIT_BREAKER_THRESHOLD, DEFAULT_HEARTBEAT_CRON, DEFAULT_HEARTBEAT_PROMPT,
    DEFAULT_HEARTBEAT_SKIP_IF_IDLE_DAYS, DEFAULT_MIN_INTERVAL_SECS, DEFAULT_MISFIRE_GRACE_SECS,
    DEFAULT_QUIET_HOURS_END, DEFAULT_QUIET_HOURS_START, MAX_HEARTBEAT_PROMPT_BYTES,
    SchedulerRuntimeConfig, parse_hh_mm,
};
pub use contract::{
    AT_PAST_TOLERANCE_MS, CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD,
    CONFIG_KEY_DEFAULT_MISFIRE_GRACE_SECS, CONFIG_KEY_DEFAULT_TIMEZONE, CONFIG_KEY_HEARTBEAT_CRON,
    CONFIG_KEY_HEARTBEAT_ENABLED, CONFIG_KEY_HEARTBEAT_PROMPT,
    CONFIG_KEY_HEARTBEAT_SKIP_IF_IDLE_DAYS, CONFIG_KEY_MIN_INTERVAL_SECS,
    CONFIG_KEY_QUIET_HOURS_ENABLED, CONFIG_KEY_QUIET_HOURS_END, CONFIG_KEY_QUIET_HOURS_START,
    CONTROL_CALENDAR, CONTROL_EXPORT, CONTROL_JOB_CANCEL, CONTROL_JOB_CANCEL_BATCH,
    CONTROL_JOB_CREATE, CONTROL_JOB_GET, CONTROL_JOB_LIST, CONTROL_JOB_PREVIEW,
    CONTROL_JOB_TRIGGER, CONTROL_JOB_UPDATE, CONTROL_RUN_GET, CONTROL_RUN_LIST, CONTROL_STATS,
    CONTROL_STATUS, CONTROL_TEST_CONFIG, CalendarOccurrence, CalendarRequest, CalendarResponse,
    DEFAULT_IDLE_COOLDOWN_SECS, DEFAULT_PREVIEW_COUNT, DEFAULT_SIGNAL_COOLDOWN_SECS,
    DEFAULT_WAKE_KEY, ExportFormat, FOREGROUND_IN_FLIGHT_TTL_MS, FiredReason, HEARTBEAT_JOB_KEY,
    HEARTBEAT_MANAGED_BY, HOOK_SCHEDULER_AWARENESS, HeartbeatStatusView, JobCancelBatchRequest,
    JobCancelBatchResponse, JobCancelRequest, JobCancelResponse, JobCreateRequest,
    JobCreateResponse, JobGetRequest, JobGetResponse, JobListRequest, JobListResponse,
    JobPreviewRequest, JobPreviewResponse, JobRecord, JobRunRecord, JobStatus, JobStatusCounts,
    JobStatusFilter, JobTriggerRequest, JobTriggerResponse, JobUpdateRequest, JobUpdateResponse,
    MAX_ACTIVE_JOBS_PER_BOT, MAX_ACTIVE_JOBS_PER_EXTENSION, MAX_ACTIVE_JOBS_USER,
    MAX_AWARENESS_BYTES, MAX_CALENDAR_SPAN_DAYS, MAX_KEY_LEN, MAX_METADATA_BYTES,
    MAX_PREVIEW_COUNT, MAX_PROMPT_BYTES, MAX_TAG_BYTES, MAX_TAGS_PER_JOB, MAX_TITLE_CHARS,
    MAX_TRIGGER_SIGNAL_PAYLOAD_BYTES, MisfirePolicy, NextJobBrief, OWNER_SCOPE_SYSTEM,
    OWNER_SCOPE_USER, OnBotClose, OverlapPolicy, PendingDeliveryContext, PreviewFire, QuietPolicy,
    RESERVED_SYSTEM_KEY_PREFIX, RETENTION_DAYS, Result, RunGetRequest, RunGetResponse,
    RunListRequest, RunListResponse, RunOutcome, RunOutcomeCounts, SCHEDULER_CONTROL_NAMESPACE,
    SCHEDULER_EXTENSION_ID, SCHEDULER_JOBS_GROUP, SCHEDULER_WAKE_GROUP, SIGNAL_JOB_CHANGED,
    SIGNAL_RUN_FAILED, SIGNAL_RUN_FIRED, SIGNAL_RUN_SKIPPED, SIGNAL_TICK_PREFIX,
    SchedulerConfigTestReport, SchedulerError, SchedulerExportRequest, SchedulerExportResponse,
    SchedulerStatsReport, SchedulerStatsRequest, SchedulerStatusReport, TOOL_JOBS_CANCEL,
    TOOL_JOBS_CREATE, TOOL_JOBS_LIST, TOOL_JOBS_UPDATE, TOOL_WAKE_CANCEL, TOOL_WAKE_LIST,
    TOOL_WAKE_SET, TargetSpec, TriggerInput, TriggerSpec, actor_owner_scope,
    format_duration_compact, format_relative_secs, format_unconfigured_utc_notice, is_admin_actor,
    is_utc_timezone, parse_duration_secs, payload_matches, validate_key, validate_metadata,
    validate_prompt, validate_signal_trigger_pattern, validate_tags, validate_tick_slug,
    validate_title,
};
#[cfg(feature = "host")]
pub use handler::SchedulerManager;
#[cfg(feature = "host")]
pub use store::{
    BatchCancelFilter, JobPage, RunPage, SchedulerStore, SqliteSchedulerStore, StoreDiagnostics,
    UpsertJobOutcome,
};
#[cfg(feature = "host")]
pub use time::{
    CronExpr, CronOccurrence, QuietWindow, apply_quiet_deferral, compute_next_fire_ms,
    defer_out_of_quiet_hours, describe_trigger, format_compact_local, format_human_local,
    format_rfc3339_in_tz, is_in_quiet_hours, next_quiet_boundary_ms, normalize_trigger, now_ms,
    parse_rfc3339_ms, parse_timezone, resolve_effective_timezone,
};
