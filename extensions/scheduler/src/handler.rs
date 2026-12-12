// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`SchedulerManager`] implementing [`sdk::ExtensionHandler`] across:
//! - Upcall #1 (`Capability`): exposure-split `jobs` (`ext_scheduler_jobs__*`, Foreground only) and
//!   `wake` (`ext_scheduler_wake__*`, Bot only)
//! - Upcall #3 (`Hook`): sub-millisecond in-memory `BeforeInfer` hook `scheduler_awareness`
//! - Upcall #4 (`Signal`): `Bots`, `Turns`, and `Custom` (`exclude_self = true`)
//! - Upcall #5 (`Control`): 15 client-ready & cross-extension `scheduler.*` RPCs
//! - Live hot configuration reconciliation via `on_config_changed`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use proto::actor::Actor;
use proto::capability::{
    AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec, InterruptPolicy,
    KERNEL_CAPABILITY_SEND, KERNEL_CAPABILITY_TALK, encode_remote_capability_name,
    namespace_remote_group,
};
use proto::event::{Priority, Source};
use proto::hook::{
    BeforeInferOutput, HookFailurePolicy, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::signal::{
    RuntimeChangeKind, Signal, SignalChannel, SignalFilter, SignalSpec, SignalTopic,
};
use proto::wire::ExtensionRegistration;
use proto::{
    CapabilityOutput, ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot, Map,
    SourceId, Value,
};
use sdk::{
    ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext,
    OMachineClient,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tracing::{debug, warn};

use crate::config::SchedulerRuntimeConfig;
use crate::contract::{
    CONTROL_CALENDAR, CONTROL_EXPORT, CONTROL_JOB_CANCEL, CONTROL_JOB_CANCEL_BATCH,
    CONTROL_JOB_CREATE, CONTROL_JOB_GET, CONTROL_JOB_LIST, CONTROL_JOB_PREVIEW,
    CONTROL_JOB_TRIGGER, CONTROL_JOB_UPDATE, CONTROL_RUN_GET, CONTROL_RUN_LIST, CONTROL_STATS,
    CONTROL_STATUS, CONTROL_TEST_CONFIG, CalendarRequest, DEFAULT_WAKE_KEY,
    HOOK_SCHEDULER_AWARENESS, JobCancelBatchRequest, JobCancelRequest, JobCreateRequest,
    JobGetRequest, JobListRequest, JobPreviewRequest, JobRecord, JobStatusFilter,
    JobTriggerRequest, JobUpdateRequest, MisfirePolicy, OnBotClose, OverlapPolicy, Result,
    RunGetRequest, RunListRequest, SCHEDULER_CONTROL_NAMESPACE, SCHEDULER_JOBS_GROUP,
    SCHEDULER_WAKE_GROUP, SIGNAL_JOB_CHANGED, SIGNAL_RUN_FAILED, SIGNAL_RUN_FIRED,
    SIGNAL_RUN_SKIPPED, SchedulerError, SchedulerExportRequest, SchedulerStatsRequest,
    TOOL_JOBS_CANCEL, TOOL_JOBS_CREATE, TOOL_JOBS_LIST, TOOL_JOBS_UPDATE, TOOL_WAKE_CANCEL,
    TOOL_WAKE_LIST, TOOL_WAKE_SET, TargetSpec, TriggerInput, TriggerSpec,
};
use crate::engine::SchedulerEngine;
use crate::store::SchedulerStore;

const BEFORE_INFER_HOOK_TIMEOUT_MS: u64 = 100;

/// Top-level persistent scheduler & proactive wake runtime implementing [`sdk::ExtensionHandler`].
pub struct SchedulerManager {
    engine: Arc<SchedulerEngine>,
    registered_epoch: AtomicU64,
}

impl std::fmt::Debug for SchedulerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchedulerManager")
            .field("engine", &self.engine)
            .field(
                "registered_epoch",
                &self.registered_epoch.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl SchedulerManager {
    /// Spawns a new [`SchedulerManager`] backed by `store` and connected via `omachine`.
    pub async fn spawn(
        store: Arc<dyn SchedulerStore>,
        omachine: OMachineClient,
        own_source_id: SourceId,
        fallback_config: SchedulerRuntimeConfig,
    ) -> Result<Self> {
        let engine =
            SchedulerEngine::spawn(store, omachine, own_source_id, fallback_config).await?;
        Ok(Self {
            engine,
            registered_epoch: AtomicU64::new(0),
        })
    }

    /// Gracefully stops the background wake loop before closing SQLite storage.
    pub async fn shutdown(&self) {
        self.engine.shutdown().await;
    }

    /// Returns the latest completed Extension Plane registration epoch (`0` before first handshake).
    #[inline]
    #[must_use]
    pub fn registered_epoch(&self) -> u64 {
        self.registered_epoch.load(Ordering::Acquire)
    }

    /// Builds the complete [`ExtensionRegistration`] handshake for `WS /v1/extension`.
    #[must_use]
    pub fn registration(source: Source) -> ExtensionRegistration {
        ExtensionRegistration::new(source)
            .with_name("Persistent Scheduler")
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_capability_groups(Self::capability_groups())
            .with_hooks(Self::hooks())
            .with_signal_filter(
                SignalFilter::topics([
                    SignalTopic::Bots,
                    SignalTopic::Turns,
                    SignalTopic::Runtime,
                    SignalTopic::Custom,
                ])
                .with_exclude_self(true),
            )
            .with_signal_specs(Self::signal_specs())
            .with_control_services(Self::control_services())
    }

    /// Declares the two exposure-split, stutter-free capability groups:
    /// - `jobs` (`AgentExposure::Foreground` -> `ext_scheduler_jobs__*`)
    /// - `wake` (`AgentExposure::Bot` -> `ext_scheduler_wake__*`)
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn capability_groups() -> Vec<CapabilityGroup> {
        let trigger_schema = json!({
            "type": "object",
            "description": "Trigger definition. Set kind to 'at', 'cron', 'every', 'idle', or 'signal'.",
            "properties": {
                "kind": { "type": "string", "enum": ["at", "cron", "every", "idle", "signal"], "description": "Trigger type: 'at' (one-shot), 'cron' (calendar), 'every' (interval), 'idle' (inactivity), or 'signal' (custom event)." },
                "at": { "type": "string", "description": "For kind='at': RFC 3339 timestamp (e.g. '2026-12-16T09:00:00+08:00'). Mutually exclusive with after_secs." },
                "after_secs": { "type": "integer", "minimum": 1, "description": "For kind='at': relative delay in seconds from now. Mutually exclusive with at." },
                "expr": { "type": "string", "description": "For kind='cron': standard 5-field cron ('min hour dom month dow') or @hourly/@daily/@weekly/@monthly." },
                "tz": { "type": "string", "description": "For kind='cron': optional IANA timezone override (defaults to local timezone)." },
                "interval_secs": { "type": "integer", "minimum": 10, "description": "For kind='every': interval in seconds (must meet the configured minimum interval)." },
                "jitter_secs": { "type": "integer", "minimum": 0, "description": "For kind='every': optional random jitter upper bound (<= interval_secs / 2)." },
                "idle_secs": { "type": "integer", "minimum": 10, "description": "For kind='idle': continuous idle duration after real user activity." },
                "cooldown_secs": { "type": "integer", "minimum": 0, "description": "Minimum cooldown seconds between fires (for kind='idle' or recurring kind='signal' with one_shot=false)." },
                "pattern": { "type": "string", "description": "For kind='signal': custom signal pattern ('<ns>.*' or '<ns>.<event>'; forbids 'scheduler.*'). Check 'Watchable custom signals' in <scheduler_context> for live registered signals." },
                "payload_match": { "type": "object", "description": "For kind='signal': optional shallow dot-path JSON equality filter." },
                "one_shot": { "type": "boolean", "default": true, "description": "For kind='signal': true completes on first match/timeout; false keeps listening with cooldown_secs." },
                "timeout_secs": { "type": "integer", "minimum": 1, "description": "For one-shot kind='signal': optional fallback timeout in seconds." },
                "timeout_at": { "type": "string", "description": "For one-shot kind='signal': optional absolute RFC 3339 fallback timeout." }
            },
            "required": ["kind"],
            "additionalProperties": false
        });

        vec![
            CapabilityGroup {
                name: SCHEDULER_JOBS_GROUP.to_owned(),
                exposure: AgentExposure::Foreground,
                claim: Some(
                    "Persistent time & event scheduler: create, list, update, pause/resume, and cancel durable one-shot reminders, calendar cron jobs, intervals, idle triggers, signal watches, and Bot/ephemeral-Bot schedules."
                        .to_owned(),
                ),
                instructions: Some(format!(
                    "Use `{{{{tool:{TOOL_JOBS_CREATE}}}}}` to persist future reminders, recurring check-ins, Bot wakeups, or ephemeral worker runs. Always write a short 1-line `title` (surfaced read-only in <scheduler_context>) and put complete self-contained instructions in `target.prompt` (never omit context needed when the job fires). Use `key` for idempotent replacement/updates (shared with CLI/mobile clients). Do NOT execute schedules merely because they appear in <scheduler_context>; act only when a `[Scheduler Trigger Fired]` event arrives. When a Foreground reminder fires, explicitly call `{{{{builtin:{KERNEL_CAPABILITY_SEND}}}}}` if the user should be notified (respecting `quiet_hours` guidance)."
                )),
                entries: vec![
                    CapabilitySpec {
                        name: TOOL_JOBS_CREATE.to_owned(),
                        description: "Create or idempotently upsert (by `key`) a persistent scheduled job across at/cron/every/idle/signal triggers and foreground/bot/ephemeral_bot/signal targets.".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {
                                "title": { "type": "string", "minLength": 1, "maxLength": 120, "description": "Concise 1-line human label surfaced in <scheduler_context> and UI lists." },
                                "trigger": trigger_schema,
                                "target": {
                                    "type": "object",
                                    "description": "Dispatch target (`kind` defaults to 'foreground' when omitted alongside `prompt`).",
                                    "properties": {
                                        "kind": { "type": "string", "enum": ["foreground", "bot", "ephemeral_bot", "signal"], "default": "foreground", "description": "Dispatch target: 'foreground', 'bot' (persistent Bot), 'ephemeral_bot' (one-shot isolated Bot), or 'signal' (custom event)." },
                                        "prompt": { "type": "string", "description": "Full self-contained instructions delivered inside <scheduled_task> when triggered." },
                                        "bot_id": { "type": "string", "description": "For kind='bot': target persistent Bot ID." },
                                        "on_bot_close": { "type": "string", "enum": ["cancel", "pause"], "default": "cancel", "description": "For kind='bot': whether closing the target Bot cancels or pauses this schedule (default 'cancel')." },
                                        "name": { "type": "string", "description": "For kind='ephemeral_bot': short handle prefix." },
                                        "role": { "type": "string", "description": "For kind='ephemeral_bot': one-sentence responsibility summary." },
                                        "instructions": { "type": "string", "description": "For kind='ephemeral_bot': optional domain system prompt." },
                                        "groups": { "type": "array", "items": { "type": "string" }, "description": "For kind='ephemeral_bot': optional mounted capability groups." },
                                        "skills": { "type": "array", "items": { "type": "string" }, "description": "For kind='ephemeral_bot': optional mounted cloud skill names." },
                                        "slug": { "type": "string", "description": "For kind='signal': single-segment suffix emitting 'scheduler.tick.<slug>'." },
                                        "data": { "description": "For kind='signal': arbitrary JSON payload embedded in the tick signal." }
                                    },
                                    "additionalProperties": false
                                },
                                "key": { "type": "string", "description": "Optional caller-scoped upsert key (1..=128 chars [a-zA-Z0-9:._-]; 'system:' reserved)." },
                                "priority": { "type": "string", "enum": ["low", "normal", "high", "urgent"], "default": "normal", "description": "Inbox priority when triggered ('urgent' preempts an active step—reserve for true alarms)." },
                                "quiet_policy": { "type": "string", "enum": ["defer", "run_silent", "bypass"], "description": "Quiet-hours disposition (valid strictly for target.kind='foreground'; default 'defer')." },
                                "overlap_policy": { "type": "string", "enum": ["skip", "coalesce", "queue"], "description": "Behavior if previous run is still active: 'skip' drops overlap, 'coalesce' runs once when idle, 'queue' delivers anyway." },
                                "misfire_policy": { "type": "string", "enum": ["skip_stale", "run_once", "skip_all"], "description": "Downtime recovery: 'skip_stale' skips past grace window, 'run_once' fires one catch-up, 'skip_all' drops missed runs." },
                                "tags": { "type": "array", "items": { "type": "string" }, "maxItems": 8, "description": "Optional short lowercase labels for filtering (up to 8)." },
                                "metadata": { "type": "object", "description": "Optional pass-through JSON metadata attached to the schedule." },
                                "max_runs": { "type": "integer", "minimum": 1, "description": "Optional maximum successful fires before auto-completing." },
                                "expires_at": { "type": "string", "description": "Optional RFC 3339 absolute expiration timestamp." }
                            },
                            "required": ["title", "trigger", "target"],
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Atomic,
                        effect: CapabilityEffect::deferrable(
                            Vec::new(),
                            vec!["job:{key}".to_owned()],
                        ),
                    },
                    CapabilitySpec {
                        name: TOOL_JOBS_LIST.to_owned(),
                        description: "List scheduled jobs as compact summaries with local-timezone next_fire_at timestamps and optional status/target/bot/tag filters.".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {
                                "status": { "type": "string", "enum": ["active", "paused", "active_or_paused", "completed", "cancelled", "all"], "default": "active_or_paused", "description": "Lifecycle status filter (default 'active_or_paused')." },
                                "target_kind": { "type": "string", "enum": ["foreground", "bot", "ephemeral_bot", "signal"], "description": "Optional filter by dispatch target kind." },
                                "bot_id": { "type": "string", "description": "Optional filter by target persistent Bot ID." },
                                "tag": { "type": "string", "description": "Optional exact tag filter." },
                                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20, "description": "Maximum jobs to return (default 20, max 100)." }
                            },
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Cancel,
                        effect: CapabilityEffect::read_only(vec!["job:*".to_owned()]),
                    },
                    CapabilitySpec {
                        name: TOOL_JOBS_UPDATE.to_owned(),
                        description: "Partially update a live scheduled job's title, trigger, prompt/data, policies, tags, metadata, or pause/resume state (setting paused=false also resets circuit-breaker failures).".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {
                                "job_id": { "type": "string", "description": "Exact job ID to update (specify either job_id or key)." },
                                "key": { "type": "string", "description": "Caller-scoped live job key to update (specify either job_id or key)." },
                                "title": { "type": "string", "minLength": 1, "maxLength": 120, "description": "Replacement 1-line human label." },
                                "trigger": trigger_schema,
                                "prompt": { "type": "string", "description": "Replacement self-contained task prompt (for foreground/bot/ephemeral_bot targets)." },
                                "data": { "description": "Replacement JSON payload (for signal targets only)." },
                                "priority": { "type": "string", "enum": ["low", "normal", "high", "urgent"], "description": "Replacement inbox dispatch priority." },
                                "quiet_policy": { "type": "string", "enum": ["defer", "run_silent", "bypass"], "description": "Replacement quiet-hours policy (Foreground targets only)." },
                                "overlap_policy": { "type": "string", "enum": ["skip", "coalesce", "queue"], "description": "Replacement overlap disposition ('skip', 'coalesce', or 'queue')." },
                                "misfire_policy": { "type": "string", "enum": ["skip_stale", "run_once", "skip_all"], "description": "Replacement downtime misfire policy." },
                                "tags": { "type": "array", "items": { "type": "string" }, "maxItems": 8, "description": "Replacement tag list (up to 8)." },
                                "metadata": { "type": "object", "description": "Replacement pass-through metadata object." },
                                "paused": { "type": "boolean", "description": "Set true to pause firing, or false to resume and clear circuit-breaker failures." },
                                "max_runs": { "type": ["integer", "null"], "minimum": 1, "description": "Replacement max fire count, or null to remove cap." },
                                "expires_at": { "type": ["string", "null"], "description": "Replacement RFC 3339 expiry timestamp, or null to remove expiry." }
                            },
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Atomic,
                        effect: CapabilityEffect::deferrable(
                            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
                            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
                        ),
                    },
                    CapabilitySpec {
                        name: TOOL_JOBS_CANCEL.to_owned(),
                        description: "Permanently cancel an active or paused scheduled job by job_id or key.".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {
                                "job_id": { "type": "string", "description": "Exact job ID to cancel (specify either job_id or key)." },
                                "key": { "type": "string", "description": "Caller-scoped live job key to cancel (specify either job_id or key)." }
                            },
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Atomic,
                        effect: CapabilityEffect::deferrable(
                            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
                            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
                        ),
                    },
                ],
            },
            CapabilityGroup {
                name: SCHEDULER_WAKE_GROUP.to_owned(),
                exposure: AgentExposure::Bot,
                claim: Some(
                    "Bot self-wakeup scheduler: schedule durable one-shot timer or signal-race wakeups (`after_secs`, `at`, `until_signal`) so long-running Bots can pause at zero cost and resume automatically."
                        .to_owned(),
                ),
                instructions: Some(format!(
                    "Use `{{{{tool:{TOOL_WAKE_SET}}}}}` whenever waiting on long-running work (builds, training, downloads, external events) instead of blocking or tight polling: set a one-shot wakeup (`after_secs`, `at`, and/or `until_signal` race) and end your turn to pause at zero token cost. Choose adaptive check intervals based on ETA, phase risk, and prompt-cache reuse (default `key = \"default\"` cleanly replaces your previous pending wake). IMPORTANT: automated scheduler alarms do NOT read or forward your final reply—whenever you have meaningful progress, findings, blockers, or final completion to report, explicitly call `{{{{builtin:{KERNEL_CAPABILITY_TALK}}}}}(to: \"foreground\", text: \"...\")`."
                )),
                entries: vec![
                    CapabilitySpec {
                        name: TOOL_WAKE_SET.to_owned(),
                        description: "Schedule or replace (via `key`, default 'default') a one-shot self-wakeup by relative `after_secs`, absolute `at`, and/or `until_signal` event watch (racing with timeout if combined).".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {
                                "title": { "type": "string", "minLength": 1, "maxLength": 120, "description": "Short 1-line wake label." },
                                "after_secs": { "type": "integer", "minimum": 1, "description": "Relative delay in seconds from now (mutually exclusive with `at`)." },
                                "at": { "type": "string", "description": "Absolute RFC 3339 wakeup timestamp (mutually exclusive with `after_secs`)." },
                                "until_signal": {
                                    "type": "object",
                                    "description": "Optional custom signal race watch; when combined with `after_secs`/`at`, whichever arrives first wakes you and cancels the other.",
                                    "properties": {
                                        "pattern": { "type": "string", "description": "Custom signal pattern ('<ns>.*' or '<ns>.<event>'; forbids 'scheduler.*'). Check 'Watchable custom signals' in <scheduler_context>; if none match, use 'after_secs' or 'at' instead." },
                                        "payload_match": { "type": "object", "description": "Optional shallow dot-path JSON equality filter." }
                                    },
                                    "required": ["pattern"],
                                    "additionalProperties": false
                                },
                                "prompt": { "type": "string", "description": "Detailed self-reminder instructions delivered on wakeup (defaults to `title`)." },
                                "key": { "type": "string", "default": "default", "description": "Upsert key within your Bot scope (default 'default' replaces any existing default wake)." },
                                "priority": { "type": "string", "enum": ["low", "normal", "high"], "default": "normal", "description": "Wakeup priority when triggered ('urgent' is disallowed for self-wakeups)." }
                            },
                            "required": ["title"],
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Atomic,
                        effect: proto::capability::CapabilityEffect::default(),
                    },
                    CapabilitySpec {
                        name: TOOL_WAKE_LIST.to_owned(),
                        description: "List your active pending self-wakeups.".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {},
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Cancel,
                        effect: CapabilityEffect::read_only(vec!["job:*".to_owned()]),
                    },
                    CapabilitySpec {
                        name: TOOL_WAKE_CANCEL.to_owned(),
                        description: "Cancel a pending self-wakeup by `key` (defaults to 'default') or `job_id`.".to_owned(),
                        params_schema: json!({
                            "type": "object",
                            "properties": {
                                "key": { "type": "string", "description": "Wake key to cancel (defaults to 'default' when both key and job_id are omitted)." },
                                "job_id": { "type": "string", "description": "Exact job_id to cancel." }
                            },
                            "additionalProperties": false
                        }),
                        exposure: None,
                        locks: Vec::new(),
                        interrupt_policy: InterruptPolicy::Atomic,
                        effect: proto::capability::CapabilityEffect::default(),
                    },
                ],
            },
        ]
    }

    /// Declares the `<1 ms` in-memory `BeforeInfer` hook (`scheduler_awareness`, `FailOpen`, `100 ms` timeout).
    #[must_use]
    pub fn hooks() -> Vec<HookMeta> {
        vec![
            HookMeta::new(HOOK_SCHEDULER_AWARENESS, HookPoint::BeforeInfer)
                .with_priority(5)
                .with_timeout_ms(BEFORE_INFER_HOOK_TIMEOUT_MS)
                .with_on_error(HookFailurePolicy::FailOpen),
        ]
    }

    /// Declares the 4 custom `SignalSpec`s emitted by `oms-ext-scheduler`.
    #[must_use]
    pub fn signal_specs() -> Vec<SignalSpec> {
        let contract = proto::SignalContract::new(
            SCHEDULER_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )
        .ok();
        let attach = |mut spec: SignalSpec| {
            spec.contract.clone_from(&contract);
            spec
        };
        vec![
            attach(SignalSpec::new(SIGNAL_JOB_CHANGED).with_description(
                "Emitted whenever a scheduled job is created, updated, paused, resumed, completed, or cancelled",
            )),
            attach(SignalSpec::new(SIGNAL_RUN_FIRED).with_description(
                "Emitted whenever a scheduled trigger dispatches onto Foreground, a Bot, an ephemeral Bot, or SignalBus",
            )),
            attach(SignalSpec::new(SIGNAL_RUN_SKIPPED).with_description(
                "Emitted whenever a scheduled occurrence is skipped (overlap, misfire, idle-inactive) or deferred by quiet hours",
            )),
            attach(SignalSpec::new(SIGNAL_RUN_FAILED).with_description(
                "Emitted whenever a scheduled dispatch fails (including circuit_opened=true auto-pause notifications)",
            )),
        ]
    }

    /// Declares the self-described `scheduler.*` Control Plane service (`15` actions).
    #[must_use]
    pub fn control_services() -> Vec<ControlServiceSpec> {
        let mut spec = ControlServiceSpec::new(SCHEDULER_CONTROL_NAMESPACE)
            .with_description(
                "Persistent time & event scheduling, calendar projection, dry-run preview, proactive Heartbeat management, and execution audit logs",
            )
            .with_actions(vec![
                    ControlActionSpec::new(
                        CONTROL_STATUS,
                        "Return live timezone, local time, quiet-hours status, managed Heartbeat status, job counts, and SQLite health",
                    ),
                    ControlActionSpec::new(
                        CONTROL_STATS,
                        "Return windowed aggregate run outcomes (24h, 7d, 30d) and active job breakdowns",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": { "window": { "type": "string", "enum": ["24h", "7d", "30d"] } },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_TEST_CONFIG,
                        "Configuration and SQLite connectivity probe backing ext.config.test",
                    ),
                    ControlActionSpec::new(
                        CONTROL_CALENDAR,
                        "Expand active jobs over a date range (<= 90 days) into chronologically sorted occurrences with quiet-hours deferral flags",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "from_ms": { "type": "integer" },
                            "to_ms": { "type": "integer" },
                            "tz": { "type": "string" },
                            "target_kind": { "type": "string" },
                            "tag": { "type": "string" },
                            "include_managed": { "type": "boolean" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_EXPORT,
                        "Export scheduled jobs as structured JSON or Markdown table",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "format": { "type": "string", "enum": ["json", "markdown"] },
                            "include_managed": { "type": "boolean" },
                            "include_terminal": { "type": "boolean" }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_JOB_LIST,
                        "List scheduled jobs with status/target/trigger/bot/owner/tag/search filters and cursor pagination",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_GET,
                        "Inspect one scheduled job together with its next 3 predicted fires and last 5 execution audit records",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_CREATE,
                        "Create or idempotently upsert (by owner_scope + key) a scheduled job",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_UPDATE,
                        "Partially update or pause/resume a non-managed scheduled job",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_CANCEL,
                        "Permanently cancel one non-managed scheduled job by job_id or key",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_CANCEL_BATCH,
                        "Atomically cancel all non-managed live jobs matching bot_id, tag, key_prefix, or owner_scope",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_PREVIEW,
                        "Validate a candidate trigger dry-run and preview upcoming local fire timestamps with DST and quiet-hours annotations",
                    ),
                    ControlActionSpec::new(
                        CONTROL_JOB_TRIGGER,
                        "Immediately execute (or dry-run render without side effects) any job including managed system:heartbeat",
                    ),
                    ControlActionSpec::new(
                        CONTROL_RUN_LIST,
                        "List immutable job execution audit logs newest-first with pagination",
                    ),
                    ControlActionSpec::new(
                        CONTROL_RUN_GET,
                        "Inspect one full job execution audit record by run_id",
                    ),
                ]);
        spec.interface = proto::InterfaceContract::new(
            SCHEDULER_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )
        .ok();
        vec![spec]
    }

    // -----------------------------------------------------------------------
    // Capability Handlers (`ext_scheduler_jobs__*` & `ext_scheduler_wake__*`)
    // -----------------------------------------------------------------------

    async fn handle_jobs_create(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let mut normalized = if args.is_null() { json!({}) } else { args };
        // Ergonomic default: if `target` is an object omitting `kind`, default to `"foreground"`.
        if let Some(target_obj) = normalized.get_mut("target").and_then(Value::as_object_mut)
            && !target_obj.contains_key("kind")
        {
            target_obj.insert("kind".to_owned(), json!("foreground"));
        }
        let req: JobCreateRequest = decode_args(TOOL_JOBS_CREATE, normalized)?;
        let resp = self.engine.create_job(actor, req).await?;
        let summary = json!({
            "job_id": resp.job.id,
            "key": resp.job.key,
            "action": resp.action,
            "status": resp.job.status,
            "title": resp.job.title,
            "trigger_kind": resp.job.trigger.kind_str(),
            "target_kind": resp.job.target.kind_str(),
            "next_fire_at": resp.job.next_fire_at,
            "next_fire_in_secs": resp.job.next_fire_in_secs,
        });
        Ok(CapabilityOutput::text(compact_json(&summary)?))
    }

    async fn handle_jobs_list(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let cap_args: CapJobsListArgs = decode_args(TOOL_JOBS_LIST, args)?;
        let req = JobListRequest {
            status: cap_args.status,
            target_kind: cap_args.target_kind,
            bot_id: cap_args.bot_id,
            tag: cap_args.tag,
            limit: cap_args.limit,
            ..JobListRequest::default()
        };
        let resp = self.engine.list_jobs(actor, req).await?;
        let jobs: Vec<Value> = resp.jobs.iter().map(project_job_summary).collect();
        let summary = json!({
            "timezone": resp.timezone,
            "jobs": jobs,
            "has_more": resp.has_more,
        });
        Ok(CapabilityOutput::text(compact_json(&summary)?))
    }

    async fn handle_jobs_update(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let req: JobUpdateRequest = decode_args(TOOL_JOBS_UPDATE, args)?;
        let resp = self.engine.update_job(actor, req).await?;
        Ok(CapabilityOutput::text(compact_json(&project_job_summary(
            &resp.job,
        ))?))
    }

    async fn handle_jobs_cancel(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let req: JobCancelRequest = decode_args(TOOL_JOBS_CANCEL, args)?;
        let resp = self.engine.cancel_job(actor, &req).await?;
        Ok(CapabilityOutput::text(compact_json(&resp)?))
    }

    async fn handle_wake_set(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let wake_set_cap = encode_remote_capability_name(
            self.engine.own_source_id(),
            SCHEDULER_WAKE_GROUP,
            TOOL_WAKE_SET,
        );
        let Actor::Bot { id: bot_id, .. } = actor else {
            return Err(SchedulerError::Unauthorized(format!(
                "{wake_set_cap} is restricted strictly to specialist Bots"
            )));
        };
        let req: CapWakeSetArgs = decode_args(TOOL_WAKE_SET, args)?;

        if req.after_secs.is_some() && req.at.is_some() {
            return Err(SchedulerError::InvalidArgument(
                "specify at most one of 'after_secs' or 'at', not both".to_owned(),
            ));
        }
        if req.after_secs.is_none() && req.at.is_none() && req.until_signal.is_none() {
            return Err(SchedulerError::InvalidArgument(format!(
                "{wake_set_cap} requires at least one of 'after_secs', 'at', or 'until_signal'"
            )));
        }
        if req.priority == Some(Priority::Urgent) {
            return Err(SchedulerError::InvalidArgument(format!(
                "{wake_set_cap} priority must be 'low', 'normal', or 'high' (not 'urgent')"
            )));
        }

        let trigger = if let Some(sig) = req.until_signal {
            TriggerInput::Signal {
                pattern: sig.pattern,
                payload_match: sig.payload_match,
                one_shot: true,
                timeout_secs: req.after_secs,
                timeout_at: req.at,
                cooldown_secs: None,
            }
        } else {
            TriggerInput::At {
                at: req.at,
                after_secs: req.after_secs,
            }
        };

        let prompt = req
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| req.title.clone(), str::to_owned);
        let key = req
            .key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| DEFAULT_WAKE_KEY.to_owned(), str::to_owned);

        let create_req = JobCreateRequest {
            title: req.title,
            trigger,
            target: TargetSpec::Bot {
                bot_id: bot_id.clone(),
                prompt,
                on_bot_close: OnBotClose::Cancel,
            },
            key: Some(key),
            priority: Some(req.priority.unwrap_or(Priority::Normal)),
            quiet_policy: None,
            overlap_policy: Some(OverlapPolicy::Skip),
            misfire_policy: Some(MisfirePolicy::RunOnce),
            tags: vec!["bot-wake".to_owned()],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        };
        let resp = self.engine.create_job(actor, create_req).await?;
        let summary = json!({
            "job_id": resp.job.id,
            "key": resp.job.key,
            "action": resp.action,
            "status": resp.job.status,
            "title": resp.job.title,
            "trigger": summarize_trigger(&resp.job.trigger),
            "next_fire_at": resp.job.next_fire_at,
            "next_fire_in_secs": resp.job.next_fire_in_secs,
        });
        Ok(CapabilityOutput::text(compact_json(&summary)?))
    }

    async fn handle_wake_list(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let _: EmptyArgs = decode_args(TOOL_WAKE_LIST, args)?;
        let Actor::Bot { id: bot_id, .. } = actor else {
            let cap = encode_remote_capability_name(
                self.engine.own_source_id(),
                SCHEDULER_WAKE_GROUP,
                TOOL_WAKE_LIST,
            );
            return Err(SchedulerError::Unauthorized(format!(
                "{cap} is restricted strictly to specialist Bots"
            )));
        };
        let req = JobListRequest {
            status: JobStatusFilter::Active,
            bot_id: Some(bot_id.clone()),
            include_managed: false,
            limit: Some(20),
            ..JobListRequest::default()
        };
        let resp = self.engine.list_jobs(actor, req).await?;
        let jobs: Vec<Value> = resp.jobs.iter().map(project_job_summary).collect();
        let summary = json!({
            "timezone": resp.timezone,
            "jobs": jobs,
            "has_more": resp.has_more,
        });
        Ok(CapabilityOutput::text(compact_json(&summary)?))
    }

    async fn handle_wake_cancel(&self, args: Value, actor: &Actor) -> Result<CapabilityOutput> {
        let Actor::Bot { .. } = actor else {
            let cap = encode_remote_capability_name(
                self.engine.own_source_id(),
                SCHEDULER_WAKE_GROUP,
                TOOL_WAKE_CANCEL,
            );
            return Err(SchedulerError::Unauthorized(format!(
                "{cap} is restricted strictly to specialist Bots"
            )));
        };
        let cap_args: CapWakeCancelArgs = decode_args(TOOL_WAKE_CANCEL, args)?;
        let (job_id, key) = match (cap_args.job_id, cap_args.key) {
            (Some(id), _) => (Some(id), None),
            (None, Some(k)) => (None, Some(k)),
            (None, None) => (None, Some(DEFAULT_WAKE_KEY.to_owned())),
        };
        let req = JobCancelRequest {
            job_id,
            key,
            owner_scope: None,
        };
        let resp = self.engine.cancel_job(actor, &req).await?;
        Ok(CapabilityOutput::text(compact_json(&resp)?))
    }
}

#[async_trait]
impl ExtensionHandler for SchedulerManager {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        debug!(
            epoch,
            reconnected, "scheduler extension registered on ExtensionPlane"
        );
        self.engine.reconcile_on_connect().await;
        self.registered_epoch.store(epoch, Ordering::Release);
    }

    async fn on_config_changed(&self, snapshot: Arc<ExtensionConfigSnapshot>) {
        self.engine.apply_config_snapshot(&snapshot).await;
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        match (hook_id, input) {
            (HOOK_SCHEDULER_AWARENESS, HookInput::BeforeInfer(payload)) => {
                let inject_texts = self
                    .engine
                    .handle_before_infer(
                        &payload.actor,
                        &payload.trigger_parts,
                        payload.now_ms,
                        payload.remaining_bytes,
                    )
                    .into_iter()
                    .collect();
                Ok(HookOutput::BeforeInfer(BeforeInferOutput { inject_texts }))
            }
            _ => Err(ExtensionHandlerError::not_found(format!(
                "unhandled scheduler hook '{hook_id}'"
            ))),
        }
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        let actor = require_actor(&ctx).map_err(SchedulerError::into_handler_error)?;
        let res = match group {
            SCHEDULER_JOBS_GROUP => {
                if !matches!(actor, Actor::Foreground) {
                    let ns =
                        namespace_remote_group(self.engine.own_source_id(), SCHEDULER_JOBS_GROUP);
                    return Err(SchedulerError::Unauthorized(format!(
                        "{ns}__* capabilities are restricted strictly to Foreground"
                    ))
                    .into_handler_error());
                }
                match name {
                    TOOL_JOBS_CREATE => self.handle_jobs_create(args, actor).await,
                    TOOL_JOBS_LIST => self.handle_jobs_list(args, actor).await,
                    TOOL_JOBS_UPDATE => self.handle_jobs_update(args, actor).await,
                    TOOL_JOBS_CANCEL => self.handle_jobs_cancel(args, actor).await,
                    _ => {
                        return Err(ExtensionHandlerError::not_found(format!(
                            "unknown scheduler capability '{group}.{name}'"
                        )));
                    }
                }
            }
            SCHEDULER_WAKE_GROUP => {
                if !matches!(actor, Actor::Bot { .. }) {
                    let ns =
                        namespace_remote_group(self.engine.own_source_id(), SCHEDULER_WAKE_GROUP);
                    return Err(SchedulerError::Unauthorized(format!(
                        "{ns}__* capabilities are restricted strictly to specialist Bots"
                    ))
                    .into_handler_error());
                }
                match name {
                    TOOL_WAKE_SET => self.handle_wake_set(args, actor).await,
                    TOOL_WAKE_LIST => self.handle_wake_list(args, actor).await,
                    TOOL_WAKE_CANCEL => self.handle_wake_cancel(args, actor).await,
                    _ => {
                        return Err(ExtensionHandlerError::not_found(format!(
                            "unknown scheduler capability '{group}.{name}'"
                        )));
                    }
                }
            }
            _ => {
                return Err(ExtensionHandlerError::not_found(format!(
                    "unknown scheduler capability group '{group}'"
                )));
            }
        };
        res.map_err(SchedulerError::into_handler_error)
    }

    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        match signal {
            Signal::TurnFinished { actor, .. } => {
                self.engine.on_turn_finished(&actor).await;
            }
            Signal::BotStatusChanged { bot_id, status, .. } => {
                self.engine.on_bot_status_changed(&bot_id, status).await;
            }
            Signal::RuntimeChanged {
                kind: RuntimeChangeKind::Signals,
            } => {
                self.engine.refresh_watchable_signals().await;
            }
            Signal::Custom(custom) => {
                self.engine
                    .on_custom_signal(&custom, ctx.parent_signal_id())
                    .await;
            }
            _ => {}
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        if channel == SignalChannel::Fact {
            warn!(
                skipped,
                "Fact SignalChannel lagged; reconciling Bot statuses, signal catalog, and ephemeral locks"
            );
            self.engine.reconcile_bots_after_lag().await;
            self.engine.refresh_watchable_signals().await;
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != SCHEDULER_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown control namespace '{namespace}'"
            )));
        }
        let actor = require_actor(&ctx).map_err(SchedulerError::into_handler_error)?;

        let res = match action {
            CONTROL_STATUS => self
                .engine
                .status(actor)
                .await
                .and_then(|r| encode_json(&r)),
            CONTROL_STATS => {
                let req: SchedulerStatsRequest = decode_args(CONTROL_STATS, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine.stats(&req).await.and_then(|r| encode_json(&r))
            }
            CONTROL_TEST_CONFIG => self
                .engine
                .test_config()
                .await
                .and_then(|r| encode_json(&r)),
            CONTROL_CALENDAR => {
                let req: CalendarRequest = decode_args(CONTROL_CALENDAR, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .calendar(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_EXPORT => {
                let req: SchedulerExportRequest = decode_args(CONTROL_EXPORT, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .export(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_LIST => {
                let req: JobListRequest = decode_args(CONTROL_JOB_LIST, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .list_jobs(actor, req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_GET => {
                let req: JobGetRequest = decode_args(CONTROL_JOB_GET, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .get_job(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_CREATE => {
                let req: JobCreateRequest = decode_args(CONTROL_JOB_CREATE, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .create_job(actor, req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_UPDATE => {
                let req: JobUpdateRequest = decode_args(CONTROL_JOB_UPDATE, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .update_job(actor, req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_CANCEL => {
                let req: JobCancelRequest = decode_args(CONTROL_JOB_CANCEL, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .cancel_job(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_CANCEL_BATCH => {
                let req: JobCancelBatchRequest = decode_args(CONTROL_JOB_CANCEL_BATCH, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .cancel_jobs_batch(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_PREVIEW => {
                let req: JobPreviewRequest = decode_args(CONTROL_JOB_PREVIEW, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine.preview_job(&req).and_then(|r| encode_json(&r))
            }
            CONTROL_JOB_TRIGGER => {
                let req: JobTriggerRequest = decode_args(CONTROL_JOB_TRIGGER, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .trigger_job(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_RUN_LIST => {
                let req: RunListRequest = decode_args(CONTROL_RUN_LIST, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .list_runs(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            CONTROL_RUN_GET => {
                let req: RunGetRequest = decode_args(CONTROL_RUN_GET, payload)
                    .map_err(SchedulerError::into_handler_error)?;
                self.engine
                    .get_run(actor, &req)
                    .await
                    .and_then(|r| encode_json(&r))
            }
            _ => {
                return Err(ExtensionHandlerError::not_found(format!(
                    "unhandled control action '{namespace}.{action}'"
                )));
            }
        };

        if let Err(ref err) = res {
            warn!(action = action, error = %err, "scheduler control action failed");
        }
        res.map_err(SchedulerError::into_handler_error)
    }
}

// ---------------------------------------------------------------------------
// Capability Argument DTOs & Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapJobsListArgs {
    #[serde(default)]
    status: JobStatusFilter,
    #[serde(default)]
    target_kind: Option<String>,
    #[serde(default)]
    bot_id: Option<proto::BotId>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapWakeUntilSignal {
    pattern: String,
    #[serde(default)]
    payload_match: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapWakeSetArgs {
    title: String,
    #[serde(default)]
    after_secs: Option<u64>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    until_signal: Option<CapWakeUntilSignal>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    priority: Option<Priority>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapWakeCancelArgs {
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    job_id: Option<String>,
}

fn decode_args<T: DeserializeOwned>(op: &str, value: Value) -> Result<T> {
    let normalized = if value.is_null() { json!({}) } else { value };
    serde_json::from_value(normalized)
        .map_err(|err| SchedulerError::InvalidArgument(format!("invalid '{op}' arguments: {err}")))
}

fn encode_json<T: serde::Serialize>(val: &T) -> Result<Value> {
    serde_json::to_value(val)
        .map_err(|err| SchedulerError::Storage(format!("encode response JSON: {err}")))
}

fn compact_json<T: serde::Serialize>(val: &T) -> Result<String> {
    serde_json::to_string(val)
        .map_err(|err| SchedulerError::Storage(format!("serialize JSON response: {err}")))
}

fn require_actor(ctx: &ExtensionCallContext) -> Result<&Actor> {
    ctx.actor().ok_or_else(|| {
        SchedulerError::Unauthorized("missing kernel-injected actor identity".to_owned())
    })
}

fn project_job_summary(job: &JobRecord) -> Value {
    let mut obj = Map::new();
    obj.insert("job_id".to_owned(), json!(job.id));
    if let Some(ref key) = job.key {
        obj.insert("key".to_owned(), json!(key));
    }
    obj.insert("title".to_owned(), json!(job.title));
    obj.insert("status".to_owned(), json!(job.status));
    if let Some(ref reason) = job.pause_reason {
        obj.insert("pause_reason".to_owned(), json!(reason));
    }
    if let Some(ref managed_by) = job.managed_by {
        obj.insert("managed_by".to_owned(), json!(managed_by));
    }
    obj.insert("trigger".to_owned(), json!(summarize_trigger(&job.trigger)));
    obj.insert("target_kind".to_owned(), json!(job.target.kind_str()));
    if let TargetSpec::Bot { ref bot_id, .. } = job.target {
        obj.insert("target_bot_id".to_owned(), json!(bot_id));
    }
    if let Some(ref next_at) = job.next_fire_at {
        obj.insert("next_fire_at".to_owned(), json!(next_at));
    }
    if let Some(in_secs) = job.next_fire_in_secs {
        obj.insert("next_fire_in_secs".to_owned(), json!(in_secs));
    }
    obj.insert("priority".to_owned(), json!(job.priority));
    if !job.tags.is_empty() {
        obj.insert("tags".to_owned(), json!(job.tags));
    }
    if job.run_count > 0 {
        obj.insert("run_count".to_owned(), json!(job.run_count));
    }
    if job.consecutive_failures > 0 {
        obj.insert(
            "consecutive_failures".to_owned(),
            json!(job.consecutive_failures),
        );
    }
    Value::Object(obj)
}

fn summarize_trigger(trigger: &TriggerSpec) -> String {
    match trigger {
        TriggerSpec::At { at_ms } => {
            format!("at: {}", sdk::proto::time::format_utc_rfc3339(*at_ms))
        }
        TriggerSpec::Cron { expr, tz } => format!("cron: {expr} ({tz})"),
        TriggerSpec::Every { interval_secs, .. } => format!("every: {interval_secs}s"),
        TriggerSpec::Idle { idle_secs, .. } => format!("idle: {idle_secs}s"),
        TriggerSpec::Signal {
            pattern, one_shot, ..
        } => {
            if *one_shot {
                format!("signal(once): {pattern}")
            } else {
                format!("signal: {pattern}")
            }
        }
    }
}
