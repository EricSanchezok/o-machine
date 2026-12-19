// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Event-driven scheduling engine, in-memory `Zone 3A` `AwarenessCache`, managed Heartbeat
//! reconciler, misfire/overlap/quiet/circuit-breaker guardrails, and core service implementation
//! for `om-ext-scheduler`.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use jiff::tz::TimeZone;
use proto::actor::Actor;
use proto::capability::{
    KERNEL_CAPABILITY_SEND, KERNEL_CAPABILITY_TALK, encode_remote_capability_name,
    link_capability_template, namespace_remote_group,
};
use proto::control::{BotSpawnRequest, BotTalkRequest, TimelineSubmitRequest};
use proto::event::{Part, Priority};
use proto::permissions::signal_pattern_matches;
use proto::policy::{BotPolicy, BotPolicyLayer, MOUNT_POLICY_LAYER, PolicyRule};
use proto::signal::{CustomSignal, SignalEmitRequest};
use proto::store::BotStatus;
use proto::{BotId, ExtensionConfigSnapshot, Map, SourceId, Value};
use rand::RngExt as _;
use sdk::{CancelToken, ControlCallMeta, OMachineClient};
use serde_json::json;
use tokio::sync::{Mutex, Notify, watch};
use tracing::{debug, info, warn};

use crate::config::SchedulerRuntimeConfig;
use crate::contract::{
    AT_PAST_TOLERANCE_MS, CalendarOccurrence, CalendarRequest, CalendarResponse,
    DEFAULT_PREVIEW_COUNT, ExportFormat, FOREGROUND_IN_FLIGHT_TTL_MS, FiredReason,
    HEARTBEAT_JOB_KEY, HEARTBEAT_MANAGED_BY, HeartbeatStatusView, JobCancelBatchRequest,
    JobCancelBatchResponse, JobCancelRequest, JobCancelResponse, JobCreateRequest,
    JobCreateResponse, JobGetRequest, JobGetResponse, JobListRequest, JobListResponse,
    JobPreviewRequest, JobPreviewResponse, JobRecord, JobRunRecord, JobStatus, JobStatusFilter,
    JobTriggerRequest, JobTriggerResponse, JobUpdateRequest, JobUpdateResponse,
    MAX_ACTIVE_JOBS_PER_BOT, MAX_ACTIVE_JOBS_PER_EXTENSION, MAX_ACTIVE_JOBS_USER,
    MAX_AWARENESS_BYTES, MAX_CALENDAR_SPAN_DAYS, MAX_PREVIEW_COUNT,
    MAX_TRIGGER_SIGNAL_PAYLOAD_BYTES, MisfirePolicy, NextJobBrief, OWNER_SCOPE_SYSTEM, OnBotClose,
    OverlapPolicy, PendingDeliveryContext, PreviewFire, QuietPolicy, RETENTION_DAYS, Result,
    RunGetRequest, RunGetResponse, RunListRequest, RunListResponse, RunOutcome,
    SCHEDULER_JOBS_GROUP, SIGNAL_JOB_CHANGED, SIGNAL_RUN_FAILED, SIGNAL_RUN_FIRED,
    SIGNAL_RUN_SKIPPED, SIGNAL_TICK_PREFIX, SchedulerConfigTestReport, SchedulerError,
    SchedulerExportRequest, SchedulerExportResponse, SchedulerStatsReport, SchedulerStatsRequest,
    SchedulerStatusReport, TOOL_JOBS_CANCEL, TOOL_JOBS_CREATE, TOOL_JOBS_LIST, TOOL_JOBS_UPDATE,
    TargetSpec, TriggerSpec, actor_owner_scope, format_duration_compact, format_relative_secs,
    format_unconfigured_utc_notice, is_admin_actor, payload_matches, validate_key,
    validate_metadata, validate_prompt, validate_signal_trigger_pattern, validate_tags,
    validate_title,
};
use crate::store::{BatchCancelFilter, SchedulerStore};
use crate::time::{
    QuietWindow, apply_quiet_deferral, compute_next_fire_ms, describe_trigger,
    format_compact_local, format_human_local, format_rfc3339_in_tz, is_in_quiet_hours,
    next_quiet_boundary_ms, normalize_trigger, now_ms, parse_rfc3339_ms, parse_timezone,
    resolve_effective_timezone,
};

const META_LAST_EXTERNAL_FG_ACTIVITY_MS: &str = "last_external_fg_activity_ms";
const META_FIRST_BOOT_MS: &str = "first_boot_ms";
const RETENTION_SWEEP_INTERVAL_MS: i64 = 60 * 60 * 1_000;
const MAX_IDLE_SLEEP_SECS: u64 = 3_600;
const BASE_RETRY_BACKOFF_SECS: u64 = 30;
const MAX_RETRY_BACKOFF_SECS: u64 = 3_600;
const DEFAULT_CALENDAR_LIMIT: usize = 200;
const MAX_CALENDAR_LIMIT: usize = 500;
const MAX_AWARENESS_JOBS: usize = 5;
const MAX_AWARENESS_ALERTS: usize = 2;
const MAX_AWARENESS_SIGNALS: usize = 12;
const FORTY_EIGHT_HOURS_MS: i64 = 48 * 60 * 60 * 1_000;

/// In-memory snapshot powering sub-millisecond `Zone 3A` `BeforeInfer` context injection with zero
/// SQLite I/O or network calls on the LLM hot path.
#[derive(Debug, Clone)]
pub(crate) struct AwarenessSnapshot {
    pub(crate) active_jobs: Vec<JobRecord>,
    pub(crate) circuit_open_jobs: Vec<JobRecord>,
    pub(crate) watchable_signals: Vec<String>,
    pub(crate) config: SchedulerRuntimeConfig,
}

impl AwarenessSnapshot {
    fn new(config: SchedulerRuntimeConfig) -> Self {
        Self {
            active_jobs: Vec::new(),
            circuit_open_jobs: Vec::new(),
            watchable_signals: Vec::new(),
            config,
        }
    }

    /// Renders a strictly read-only, title-only `<scheduler_context>` snippet bounded to
    /// `budget_bytes.min(MAX_AWARENESS_BYTES)` UTF-8 bytes.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn render(
        &self,
        actor: &Actor,
        now: i64,
        budget_bytes: usize,
        own_source_id: &SourceId,
    ) -> Option<String> {
        let cap = budget_bytes.min(MAX_AWARENESS_BYTES);
        if cap < 64 {
            return None;
        }
        let (tz, tz_name) = resolve_effective_timezone(self.config.default_timezone.as_deref())
            .unwrap_or_else(|_| (TimeZone::UTC, "UTC".to_owned()));

        let mut out = String::with_capacity(cap.min(512));
        out.push_str("<scheduler_context>\n");
        let _ = writeln!(
            out,
            "Current local time: {}",
            format_human_local(now, &tz, &tz_name)
        );
        if let Some(tz_note) =
            format_unconfigured_utc_notice(&tz_name, self.config.default_timezone.is_some())
        {
            let _ = writeln!(out, "{tz_note}");
        }

        match actor {
            Actor::Foreground => {
                if self.config.quiet_hours_enabled {
                    let window_label = self.config.quiet_hours_window_label();
                    let active = QuietWindow::from_hh_mm(
                        &self.config.quiet_hours_start,
                        &self.config.quiet_hours_end,
                    )
                    .is_ok_and(|w| is_in_quiet_hours(now, &tz, w));
                    if active {
                        let _ = writeln!(
                            out,
                            "Quiet hours: active until {} ({window_label})",
                            self.config.quiet_hours_end
                        );
                    } else {
                        let _ = writeln!(out, "Quiet hours: inactive ({window_label})");
                    }
                } else {
                    out.push_str("Quiet hours: disabled\n");
                }

                let mut pending: Vec<&JobRecord> = self
                    .active_jobs
                    .iter()
                    .filter(|j| j.managed_by.is_none())
                    .collect();
                pending.sort_by_key(|j| (j.next_fire_at_ms.unwrap_or(i64::MAX), j.id.as_str()));

                let alerts: Vec<&JobRecord> = self
                    .circuit_open_jobs
                    .iter()
                    .take(MAX_AWARENESS_ALERTS)
                    .collect();

                if !pending.is_empty() || !alerts.is_empty() {
                    out.push_str(
                        "Pending schedules (read-only status; DO NOT execute until triggered):\n",
                    );
                    for job in pending.iter().take(MAX_AWARENESS_JOBS) {
                        let key_tag = job
                            .key
                            .as_deref()
                            .map_or_else(String::new, |k| format!(" [key={k}]"));
                        let when = format_awareness_schedule(job, &tz, now);
                        // Strictly title ONLY — NEVER expose job.target prompt in Zone 3A.
                        let _ = writeln!(
                            out,
                            "- {}{key_tag} | {when} | {} | {}",
                            job.id,
                            job.target.kind_str(),
                            job.title
                        );
                    }
                    if pending.len() > MAX_AWARENESS_JOBS {
                        let list_cap = encode_remote_capability_name(
                            own_source_id,
                            SCHEDULER_JOBS_GROUP,
                            TOOL_JOBS_LIST,
                        );
                        let _ = writeln!(
                            out,
                            "- ... and {} more active schedules (call {list_cap} to inspect)",
                            pending.len() - MAX_AWARENESS_JOBS
                        );
                    }
                    for alert in alerts {
                        let key_tag = alert
                            .key
                            .as_deref()
                            .map_or_else(String::new, |k| format!(" [key={k}]"));
                        let _ = writeln!(
                            out,
                            "- ALERT paused(circuit_open): {}{key_tag} | {} ({} consecutive failures)",
                            alert.id, alert.title, alert.consecutive_failures
                        );
                    }
                }
            }
            Actor::Bot { id, .. } => {
                let mut wakes: Vec<&JobRecord> = self
                    .active_jobs
                    .iter()
                    .filter(|j| j.target.target_bot_id() == Some(id))
                    .collect();
                wakes.sort_by_key(|j| (j.next_fire_at_ms.unwrap_or(i64::MAX), j.id.as_str()));

                if !wakes.is_empty() {
                    out.push_str(
                        "Your pending wakes (read-only; DO NOT re-create unless rescheduling):\n",
                    );
                    for job in wakes.iter().take(MAX_AWARENESS_JOBS) {
                        let key_tag = job
                            .key
                            .as_deref()
                            .map_or_else(String::new, |k| format!(" [key={k}]"));
                        let when = format_awareness_schedule(job, &tz, now);
                        let _ = writeln!(out, "- {}{key_tag} | {when} | {}", job.id, job.title);
                    }
                }
            }
            Actor::Control { .. } | Actor::Extension { .. } => return None,
        }

        if !self.watchable_signals.is_empty() {
            let shown: Vec<&str> = self
                .watchable_signals
                .iter()
                .take(MAX_AWARENESS_SIGNALS)
                .map(String::as_str)
                .collect();
            let extra = self
                .watchable_signals
                .len()
                .saturating_sub(MAX_AWARENESS_SIGNALS);
            if extra > 0 {
                let _ = writeln!(
                    out,
                    "Watchable custom signals: {} (+{extra} more)",
                    shown.join(", ")
                );
            } else {
                let _ = writeln!(out, "Watchable custom signals: {}", shown.join(", "));
            }
        }

        out.push_str("</scheduler_context>");
        Some(clamp_awareness_xml(out, cap))
    }
}

fn format_awareness_schedule(job: &JobRecord, tz: &TimeZone, now: i64) -> String {
    match (&job.trigger, job.next_fire_at_ms) {
        (TriggerSpec::Signal { pattern, .. }, Some(timeout_ms)) => {
            let rel = format_relative_secs((timeout_ms - now) / 1_000);
            format!(
                "signal '{pattern}' or {} ({rel})",
                format_compact_local(timeout_ms, tz)
            )
        }
        (TriggerSpec::Signal { pattern, .. }, None) => format!("signal '{pattern}'"),
        (_, Some(next_ms)) => {
            let rel = format_relative_secs((next_ms - now) / 1_000);
            format!("{} ({rel})", format_compact_local(next_ms, tz))
        }
        (TriggerSpec::Idle { idle_secs, .. }, None) => {
            format!("after {} idle", format_duration_compact(*idle_secs))
        }
        (_, None) => "unscheduled".to_owned(),
    }
}

fn clamp_awareness_xml(mut text: String, max_bytes: usize) -> String {
    const CLOSE: &str = "\n...</scheduler_context>";
    if text.len() <= max_bytes {
        return text;
    }
    let keep = max_bytes.saturating_sub(CLOSE.len());
    let mut end = keep.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    // Avoid breaking mid-line when possible.
    if let Some(pos) = text.rfind('\n')
        && pos > 32
    {
        text.truncate(pos);
    }
    text.push_str(CLOSE);
    text
}

/// Core scheduling runtime coordinating durable SQLite jobs, `jiff` time evaluation, signal
/// triggers, Bot lifecycle reaping, managed Heartbeat, and Control/Capability operations.
pub(crate) struct SchedulerEngine {
    store: Arc<dyn SchedulerStore>,
    omachine: OMachineClient,
    own_source_id: SourceId,
    fallback_config: SchedulerRuntimeConfig,
    live_config: RwLock<SchedulerRuntimeConfig>,
    config_revision: AtomicU64,
    awareness: RwLock<AwarenessSnapshot>,
    bot_statuses: RwLock<HashMap<BotId, BotStatus>>,
    fg_in_flight_since_ms: AtomicI64,
    fg_turn_has_external_input: AtomicBool,
    last_external_fg_activity_ms: AtomicI64,
    first_boot_ms: i64,
    last_retention_sweep_ms: AtomicI64,
    reconcile_lock: Mutex<()>,
    latest_connect_epoch: AtomicU64,
    connected_tx: watch::Sender<bool>,
    dispatch_lock: Mutex<()>,
    wake_notify: Arc<Notify>,
    cancel: CancelToken,
    worker_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for SchedulerEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchedulerEngine")
            .field("source_id", &self.own_source_id)
            .field(
                "config_revision",
                &self.config_revision.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl SchedulerEngine {
    /// Constructs and starts the event-driven [`SchedulerEngine`] background wake loop.
    pub(crate) async fn spawn(
        store: Arc<dyn SchedulerStore>,
        omachine: OMachineClient,
        own_source_id: SourceId,
        fallback_config: SchedulerRuntimeConfig,
    ) -> Result<Arc<Self>> {
        let saved_activity = store
            .get_meta(META_LAST_EXTERNAL_FG_ACTIVITY_MS)
            .await?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let first_boot_ms = if let Some(existing) = store
            .get_meta(META_FIRST_BOOT_MS)
            .await?
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| *v > 0)
        {
            existing
        } else {
            let boot_now = now_ms();
            store
                .set_meta(META_FIRST_BOOT_MS, &boot_now.to_string())
                .await?;
            boot_now
        };
        let (connected_tx, _connected_rx) = watch::channel(false);

        let engine = Arc::new(Self {
            store,
            omachine,
            own_source_id,
            fallback_config: fallback_config.clone(),
            live_config: RwLock::new(fallback_config.clone()),
            config_revision: AtomicU64::new(0),
            awareness: RwLock::new(AwarenessSnapshot::new(fallback_config)),
            bot_statuses: RwLock::new(HashMap::new()),
            fg_in_flight_since_ms: AtomicI64::new(0),
            fg_turn_has_external_input: AtomicBool::new(false),
            last_external_fg_activity_ms: AtomicI64::new(saved_activity),
            first_boot_ms,
            last_retention_sweep_ms: AtomicI64::new(0),
            reconcile_lock: Mutex::new(()),
            latest_connect_epoch: AtomicU64::new(0),
            connected_tx,
            dispatch_lock: Mutex::new(()),
            wake_notify: Arc::new(Notify::new()),
            cancel: CancelToken::new(),
            worker_handle: Mutex::new(None),
        });

        engine.refresh_awareness_cache().await;

        let runner = Arc::clone(&engine);
        let handle = tokio::spawn(async move {
            runner.run_loop().await;
        });
        *engine.worker_handle.lock().await = Some(handle);
        Ok(engine)
    }

    /// Gracefully stops the background wake loop.
    pub(crate) async fn shutdown(&self) {
        self.set_connected(false);
        self.cancel.cancel();
        self.wake_notify.notify_waiters();
        if let Some(handle) = self.worker_handle.lock().await.take() {
            let _ = handle.await;
        }
    }

    /// Updates the connection/reconciliation gate observed by `run_loop`.
    pub(crate) fn set_connected(&self, ready: bool) {
        let _ = self.connected_tx.send(ready);
    }

    /// Returns `true` when the engine has completed connect + config sync + reconciliation and is
    /// actively dispatching due timers.
    #[inline]
    #[must_use]
    pub(crate) fn is_connected_and_reconciled(&self) -> bool {
        *self.connected_tx.borrow()
    }

    /// Returns a clone of the active validated [`SchedulerRuntimeConfig`].
    #[must_use]
    pub(crate) fn current_config(&self) -> SchedulerRuntimeConfig {
        self.live_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the latest applied host declarative config revision (`0` if standalone).
    #[must_use]
    pub(crate) fn config_revision(&self) -> u64 {
        self.config_revision.load(Ordering::Relaxed)
    }

    /// Returns the authoritative Extension Plane `SourceId` for this scheduler instance.
    #[inline]
    #[must_use]
    pub(crate) fn own_source_id(&self) -> &SourceId {
        &self.own_source_id
    }

    /// Returns the last observed real external Foreground activity timestamp in ms, if any.
    #[must_use]
    pub(crate) fn last_external_fg_activity_ms(&self) -> Option<i64> {
        let v = self.last_external_fg_activity_ms.load(Ordering::Acquire);
        (v > 0).then_some(v)
    }

    /// Renders the `<1 ms` in-memory `Zone 3A` `<scheduler_context>` block and records whether a
    /// `Foreground` turn contains real external (non-scheduler) input.
    pub(crate) fn handle_before_infer(
        &self,
        actor: &Actor,
        trigger_parts: &[Part],
        now: i64,
        remaining_bytes: usize,
    ) -> Option<String> {
        if matches!(actor, Actor::Foreground) {
            self.fg_in_flight_since_ms.store(now, Ordering::Release);
            if has_external_non_scheduler_input(trigger_parts, &self.own_source_id) {
                self.fg_turn_has_external_input
                    .store(true, Ordering::Release);
            }
        }
        let guard = self
            .awareness
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.render(actor, now, remaining_bytes, &self.own_source_id)
    }

    fn update_live_config_from_snapshot(
        &self,
        snapshot: &ExtensionConfigSnapshot,
        skip_same_nonzero_revision: bool,
    ) -> Option<SchedulerRuntimeConfig> {
        let current_rev = self.config_revision.load(Ordering::Acquire);
        if snapshot.revision < current_rev
            || (skip_same_nonzero_revision && current_rev > 0 && snapshot.revision == current_rev)
        {
            return None;
        }
        let resolved = match SchedulerRuntimeConfig::from_snapshot(snapshot, &self.fallback_config)
        {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    revision = snapshot.revision,
                    error = %err,
                    "ignoring invalid hot scheduler config snapshot"
                );
                return None;
            }
        };
        {
            let mut guard = self
                .live_config
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = resolved.clone();
        }
        self.config_revision
            .store(snapshot.revision, Ordering::Release);
        Some(resolved)
    }

    async fn sync_config_on_connect(&self) {
        match self.omachine.extensions().self_config().await {
            Ok(snapshot) => {
                let _ = self.update_live_config_from_snapshot(&snapshot, true);
            }
            Err(err) => {
                debug!(
                    error = %err,
                    "host-managed extension config unavailable on connect; keeping active config"
                );
            }
        }
    }

    /// Applies a host-managed declarative `[config]` snapshot, reconciling managed Heartbeat and
    /// waking the scheduler loop.
    pub(crate) async fn apply_config_snapshot(&self, snapshot: &ExtensionConfigSnapshot) {
        let Some(resolved) = self.update_live_config_from_snapshot(snapshot, false) else {
            return;
        };
        if let Err(err) = self.reconcile_managed_heartbeat(&resolved).await {
            warn!(error = %err, "failed to reconcile managed Heartbeat after config change");
        }
        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
        info!(
            revision = snapshot.revision,
            heartbeat_enabled = resolved.heartbeat_enabled,
            heartbeat_cron = %resolved.heartbeat_cron,
            quiet_hours_enabled = resolved.quiet_hours_enabled,
            "applied hot scheduler configuration snapshot"
        );
    }

    /// Runs startup / reconnect reconciliation: pauses `run_loop`, syncs host config, holds
    /// `dispatch_lock` atomically across Bot roster sync, stale `active_ephemeral_bot_id` cleanup,
    /// managed Heartbeat upsert, and misfire recovery, then opens the `connected_and_reconciled`
    /// gate.
    pub(crate) async fn reconcile_on_connect(&self, epoch: u64) {
        self.latest_connect_epoch.fetch_max(epoch, Ordering::AcqRel);
        self.set_connected(false);

        let _reconcile_guard = self.reconcile_lock.lock().await;
        if self.cancel.is_cancelled() || epoch < self.latest_connect_epoch.load(Ordering::Acquire) {
            return;
        }

        self.sync_config_on_connect().await;

        {
            let _guard = self.dispatch_lock.lock().await;
            self.reconcile_bots_locked().await;
            let cfg = self.current_config();
            if let Err(err) = self.reconcile_managed_heartbeat_locked(&cfg).await {
                warn!(error = %err, "startup managed Heartbeat reconciliation failed");
            }
            self.run_misfire_recovery_locked().await;
        }

        self.refresh_awareness_cache().await;
        self.refresh_watchable_signals().await;

        if !self.cancel.is_cancelled() && epoch >= self.latest_connect_epoch.load(Ordering::Acquire)
        {
            self.set_connected(true);
            self.wake_notify.notify_one();
        }
    }

    /// Reconciles Bot roster and ephemeral-Bot locks after a `Fact` channel lag notification.
    pub(crate) async fn reconcile_bots_after_lag(&self) {
        let guard = self.dispatch_lock.lock().await;
        self.reconcile_bots_locked().await;
        drop(guard);
        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
    }

    async fn reconcile_bots_locked(&self) {
        // 1. Refresh roster statuses.
        match self.omachine.bots().roster().await {
            Ok(bots) => {
                let mut map = self
                    .bot_statuses
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for summary in bots {
                    map.insert(summary.id, summary.status);
                }
            }
            Err(err) => {
                debug!(error = %err, "non-fatal: bot.roster unavailable during reconciliation");
            }
        }

        // 2. Reconcile persisted `active_ephemeral_bot_id` locks so restarts never wedge jobs.
        if let Ok(jobs) = self.store.list_jobs_with_active_ephemeral_bot().await {
            for mut job in jobs {
                let Some(bot_id) = job.active_ephemeral_bot_id.clone() else {
                    continue;
                };
                match self.omachine.bots().get(&bot_id).await {
                    Ok(Some(rec)) => {
                        self.set_bot_status(bot_id.clone(), rec.status);
                        match rec.status {
                            BotStatus::Running => {}
                            BotStatus::Idle | BotStatus::Failed | BotStatus::Cancelled => {
                                let _ = self.omachine.bots().close(&bot_id).await;
                                self.set_bot_status(bot_id, BotStatus::Closed);
                                job.active_ephemeral_bot_id = None;
                                job.updated_at_ms = now_ms();
                                let _ = self.store.update_job(job).await;
                            }
                            BotStatus::Closed => {
                                job.active_ephemeral_bot_id = None;
                                job.updated_at_ms = now_ms();
                                let _ = self.store.update_job(job).await;
                            }
                        }
                    }
                    Ok(None) => {
                        job.active_ephemeral_bot_id = None;
                        job.updated_at_ms = now_ms();
                        let _ = self.store.update_job(job).await;
                    }
                    Err(err) => {
                        debug!(
                            job_id = %job.id,
                            bot_id = %bot_id,
                            error = %err,
                            "non-fatal: failed to probe ephemeral bot on startup"
                        );
                    }
                }
            }
        }

        // 3. Reconcile active persistent Bot targets (including non-roster Bots) and reap closed ones.
        if let Ok(active_jobs) = self.store.list_active_jobs().await {
            let mut checked: HashMap<BotId, BotStatus> = HashMap::new();
            for job in active_jobs {
                let Some(bot_id) = job.target.target_bot_id() else {
                    continue;
                };
                if let Some(&status) = checked.get(bot_id) {
                    if status == BotStatus::Closed {
                        let _ = self.reap_closed_bot_job_locked(job, now_ms()).await;
                    }
                    continue;
                }
                match self.omachine.bots().get(bot_id).await {
                    Ok(Some(rec)) => {
                        self.set_bot_status(bot_id.clone(), rec.status);
                        checked.insert(bot_id.clone(), rec.status);
                        if rec.status == BotStatus::Closed {
                            let _ = self.reap_closed_bot_job_locked(job, now_ms()).await;
                        }
                    }
                    Ok(None) => {
                        self.set_bot_status(bot_id.clone(), BotStatus::Closed);
                        checked.insert(bot_id.clone(), BotStatus::Closed);
                        let _ = self.reap_closed_bot_job_locked(job, now_ms()).await;
                    }
                    Err(err) => {
                        debug!(bot_id = %bot_id, error = %err, "non-fatal: bot.get failed on startup");
                    }
                }
            }
        }
    }

    async fn reconcile_managed_heartbeat(&self, cfg: &SchedulerRuntimeConfig) -> Result<()> {
        let _guard = self.dispatch_lock.lock().await;
        self.reconcile_managed_heartbeat_locked(cfg).await
    }

    fn link_heartbeat_prompt(&self, raw_prompt: &str) -> String {
        let namespaced_jobs_group =
            namespace_remote_group(&self.own_source_id, SCHEDULER_JOBS_GROUP);
        let linked = link_capability_template(
            raw_prompt,
            &namespaced_jobs_group,
            &[
                TOOL_JOBS_CREATE,
                TOOL_JOBS_LIST,
                TOOL_JOBS_UPDATE,
                TOOL_JOBS_CANCEL,
            ],
        );
        if !linked.unresolved.is_empty() {
            warn!(
                source_id = %self.own_source_id,
                unresolved = ?linked.unresolved,
                "unresolved capability template symbols in heartbeat prompt"
            );
        }
        linked.text
    }

    async fn reconcile_managed_heartbeat_locked(&self, cfg: &SchedulerRuntimeConfig) -> Result<()> {
        let now = now_ms();
        let existing = self
            .store
            .get_live_job_by_key(OWNER_SCOPE_SYSTEM, HEARTBEAT_JOB_KEY)
            .await?;

        if !cfg.heartbeat_enabled {
            if let Some(mut job) = existing {
                job.status = JobStatus::Cancelled;
                job.pause_reason = Some("config_disabled".to_owned());
                job.next_fire_at_ms = None;
                job.pending_coalesce = false;
                job.pending_delivery = None;
                job.updated_at_ms = now;
                let updated = self.store.update_job(job).await?;
                self.emit_job_changed("cancelled", &updated, None).await;
            }
            return Ok(());
        }

        let (_, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let desired_trigger = TriggerSpec::Cron {
            expr: cfg.heartbeat_cron.clone(),
            tz: tz_name,
        };
        let desired_target = TargetSpec::Foreground {
            prompt: self.link_heartbeat_prompt(cfg.effective_heartbeat_prompt()),
        };

        if let Some(mut job) = existing {
            let schedule_changed = job.trigger != desired_trigger
                || job.status != JobStatus::Active
                || job.next_fire_at_ms.is_none();
            let prompt_changed = job.target != desired_target;
            if schedule_changed || prompt_changed {
                job.trigger = desired_trigger.clone();
                job.target = desired_target;
                job.status = JobStatus::Active;
                job.pause_reason = None;
                job.priority = Priority::Low;
                job.quiet_policy = Some(QuietPolicy::RunSilent);
                job.overlap_policy = OverlapPolicy::Skip;
                job.misfire_policy = MisfirePolicy::SkipStale;
                if schedule_changed {
                    job.next_fire_at_ms =
                        compute_next_fire_ms(&desired_trigger, now, None)?.map(|(ms, _)| ms);
                }
                job.updated_at_ms = now;
                let updated = self.store.update_job(job).await?;
                self.emit_job_changed("updated", &updated, None).await;
            }
            return Ok(());
        }

        let next_fire_at_ms = compute_next_fire_ms(&desired_trigger, now, None)?.map(|(ms, _)| ms);
        let record = JobRecord {
            id: next_job_id(),
            owner_scope: OWNER_SCOPE_SYSTEM.to_owned(),
            created_by_actor: self.own_source_id.as_str().to_owned(),
            key: Some(HEARTBEAT_JOB_KEY.to_owned()),
            title: "Proactive Heartbeat".to_owned(),
            status: JobStatus::Active,
            pause_reason: None,
            managed_by: Some(HEARTBEAT_MANAGED_BY.to_owned()),
            trigger: desired_trigger,
            target: desired_target,
            priority: Priority::Low,
            quiet_policy: Some(QuietPolicy::RunSilent),
            overlap_policy: OverlapPolicy::Skip,
            misfire_policy: MisfirePolicy::SkipStale,
            tags: vec!["system".to_owned(), "heartbeat".to_owned()],
            metadata: Map::new(),
            max_runs: None,
            expires_at_ms: None,
            next_fire_at_ms,
            next_fire_at: None,
            next_fire_in_secs: None,
            pending_coalesce: false,
            pending_delivery: None,
            active_ephemeral_bot_id: None,
            run_count: 0,
            consecutive_failures: 0,
            last_fired_at_ms: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let outcome = self.store.upsert_job(record, None).await?;
        self.emit_job_changed(&outcome.action, &outcome.job, None)
            .await;
        Ok(())
    }

    /// Handles `Signal::TurnFinished` for `Foreground` (serialized under `dispatch_lock`:
    /// clearing `in_flight`, committing real external activity for `idle` triggers, and draining
    /// `pending_coalesce`).
    pub(crate) async fn on_turn_finished(&self, actor: &Actor) {
        if !matches!(actor, Actor::Foreground) {
            return;
        }
        let now = now_ms();
        let (idle_changed, coalesced_ids) = {
            let _guard = self.dispatch_lock.lock().await;
            self.fg_in_flight_since_ms.store(0, Ordering::Release);

            // Commit external user activity ONLY if this turn contained non-scheduler input.
            let idle_changed = if self
                .fg_turn_has_external_input
                .swap(false, Ordering::AcqRel)
            {
                self.last_external_fg_activity_ms
                    .store(now, Ordering::Release);
                let _ = self
                    .store
                    .set_meta(META_LAST_EXTERNAL_FG_ACTIVITY_MS, &now.to_string())
                    .await;
                self.arm_idle_jobs_after_activity_locked(now).await
            } else {
                false
            };

            let coalesced_ids = self
                .store
                .list_active_jobs()
                .await
                .map(|jobs| {
                    jobs.into_iter()
                        .filter(|j| {
                            j.pending_coalesce && matches!(j.target, TargetSpec::Foreground { .. })
                        })
                        .map(|j| j.id)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            (idle_changed, coalesced_ids)
        };

        if idle_changed {
            self.refresh_awareness_cache().await;
            self.wake_notify.notify_one();
        }

        // Fire any coalesced Foreground jobs now that Foreground is idle.
        for job_id in coalesced_ids {
            self.dispatch_coalesced_job(&job_id).await;
        }
    }

    async fn arm_idle_jobs_after_activity_locked(&self, activity_ms: i64) -> bool {
        let Ok(active_jobs) = self.store.list_active_jobs().await else {
            return false;
        };
        let mut changed = false;
        for mut job in active_jobs {
            let TriggerSpec::Idle {
                idle_secs,
                cooldown_secs,
            } = job.trigger
            else {
                continue;
            };
            let idle_due = activity_ms.saturating_add(secs_to_ms(idle_secs));
            let cooldown_due = job
                .last_fired_at_ms
                .map_or(0, |lf| lf.saturating_add(secs_to_ms(cooldown_secs)));
            let target_due = idle_due.max(cooldown_due);
            if job.next_fire_at_ms != Some(target_due) {
                job.next_fire_at_ms = Some(target_due);
                job.updated_at_ms = activity_ms;
                if self.store.update_job(job).await.is_ok() {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Handles `Signal::BotStatusChanged`: serialized under `dispatch_lock`, updates live status
    /// cache, reaps closed Bots, auto-closes completed ephemeral Bots, and triggers
    /// `pending_coalesce` jobs when a Bot returns to `Idle`.
    pub(crate) async fn on_bot_status_changed(&self, bot_id: &BotId, status: BotStatus) {
        let now = now_ms();

        let mut coalesce_job_ids: Vec<String> = Vec::new();
        {
            let _guard = self.dispatch_lock.lock().await;
            self.set_bot_status(bot_id.clone(), status);

            // 1. Check ephemeral Bot completion/termination -> deterministic `bot.close`.
            if matches!(
                status,
                BotStatus::Idle | BotStatus::Failed | BotStatus::Cancelled | BotStatus::Closed
            ) && let Ok(eph_jobs) = self.store.list_jobs_with_active_ephemeral_bot().await
            {
                for mut job in eph_jobs {
                    if job.active_ephemeral_bot_id.as_ref() != Some(bot_id) {
                        continue;
                    }
                    if status != BotStatus::Closed {
                        if let Err(err) = self.omachine.bots().close(bot_id).await {
                            debug!(
                                bot_id = %bot_id,
                                job_id = %job.id,
                                error = %err,
                                "non-fatal: ephemeral bot close returned error"
                            );
                        } else {
                            self.set_bot_status(bot_id.clone(), BotStatus::Closed);
                        }
                    }
                    let should_coalesce = job.pending_coalesce && job.status == JobStatus::Active;
                    let job_id = job.id.clone();
                    job.active_ephemeral_bot_id = None;
                    job.updated_at_ms = now;
                    let _ = self.store.update_job(job).await;
                    if should_coalesce {
                        coalesce_job_ids.push(job_id);
                    }
                }
            }

            // 2. Reap persistent Bot targets when `BotStatus::Closed`.
            if status == BotStatus::Closed {
                if let Ok(bot_jobs) = self.store.list_live_jobs_for_bot(bot_id).await {
                    for job in bot_jobs {
                        let _ = self.reap_closed_bot_job_locked(job, now).await;
                    }
                }
            } else if status == BotStatus::Idle
                && let Ok(bot_jobs) = self.store.list_live_jobs_for_bot(bot_id).await
            {
                for job in bot_jobs {
                    if job.status == JobStatus::Active && job.pending_coalesce {
                        coalesce_job_ids.push(job.id);
                    }
                }
            }
        }

        self.refresh_awareness_cache().await;
        for job_id in coalesce_job_ids {
            self.dispatch_coalesced_job(&job_id).await;
        }
    }

    async fn reap_closed_bot_job_locked(&self, mut job: JobRecord, now: i64) -> Result<()> {
        let on_close = match &job.target {
            TargetSpec::Bot { on_bot_close, .. } => *on_bot_close,
            _ => return Ok(()),
        };
        let action = match on_close {
            OnBotClose::Cancel => {
                job.status = JobStatus::Cancelled;
                job.pause_reason = Some("bot_closed".to_owned());
                "cancelled"
            }
            OnBotClose::Pause => {
                job.status = JobStatus::Paused;
                job.pause_reason = Some("bot_closed".to_owned());
                "paused"
            }
        };
        job.next_fire_at_ms = None;
        job.pending_coalesce = false;
        job.pending_delivery = None;
        job.updated_at_ms = now;
        let updated = self.store.update_job(job).await?;
        self.emit_job_changed(action, &updated, None).await;
        Ok(())
    }

    /// Evaluates incoming `Signal::Custom` broadcasts against active `TriggerSpec::Signal` jobs.
    pub(crate) async fn on_custom_signal(
        &self,
        custom: &CustomSignal,
        parent_signal_id: Option<&str>,
    ) {
        // Defense-in-depth alongside `SignalFilter.exclude_self = true`.
        if custom.name.starts_with("scheduler.") {
            return;
        }
        let Ok(active_jobs) = self.store.list_active_jobs().await else {
            return;
        };

        let matching_ids: Vec<String> = active_jobs
            .into_iter()
            .filter_map(|job| {
                let TriggerSpec::Signal {
                    ref pattern,
                    ref payload_match,
                    ..
                } = job.trigger
                else {
                    return None;
                };
                if signal_pattern_matches(pattern, &custom.name)
                    && payload_matches(&custom.payload, payload_match.as_ref())
                {
                    Some(job.id)
                } else {
                    None
                }
            })
            .collect();

        if matching_ids.is_empty() {
            return;
        }

        let signal_summary = build_signal_summary(custom);
        let parent_id = parent_signal_id.unwrap_or(&custom.id);
        for job_id in matching_ids {
            let _guard = self.dispatch_lock.lock().await;
            let Ok(Some(job)) = self.store.get_job(&job_id).await else {
                continue;
            };
            if job.status != JobStatus::Active {
                continue;
            }
            let TriggerSpec::Signal {
                one_shot,
                cooldown_secs,
                ..
            } = job.trigger
            else {
                continue;
            };
            // A one-shot signal watch with a persisted pending delivery already matched once and
            // is waiting on quiet-hours deferral, overlap coalescing, or retry backoff.
            if one_shot && job.pending_delivery.is_some() {
                continue;
            }
            let now = now_ms();
            // Enforce standing listener cooldown silently to prevent audit flood on noisy buses.
            if !one_shot
                && let Some(cd) = cooldown_secs
                && let Some(last) = job.last_fired_at_ms
                && now.saturating_sub(last) < secs_to_ms(cd)
            {
                continue;
            }
            let idem_key = format!("sched:{}:sig:{}", job.id, custom.id);
            let _ = self
                .execute_job_locked(
                    job,
                    now,
                    now,
                    FiredReason::SignalMatched,
                    idem_key,
                    false,
                    Some(signal_summary.clone()),
                    Some(parent_id),
                )
                .await;
        }
        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
    }

    async fn dispatch_coalesced_job(&self, job_id: &str) {
        let guard = self.dispatch_lock.lock().await;
        let Ok(Some(mut job)) = self.store.get_job(job_id).await else {
            return;
        };
        if job.status != JobStatus::Active || !job.pending_coalesce {
            return;
        }
        job.pending_coalesce = false;
        let now = now_ms();
        let scheduled_for = job.last_fired_at_ms.unwrap_or(now);
        let (reason, idem_key, signal_summary, parent_signal_id) =
            resolve_pending_or_coalesced_fire(&job, now);
        let _ = self
            .execute_job_locked(
                job,
                scheduled_for,
                now,
                reason,
                idem_key,
                false,
                signal_summary,
                parent_signal_id.as_deref(),
            )
            .await;
        drop(guard);
        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
    }

    /// Background event-driven timer loop sleeping strictly until the earliest due job.
    async fn run_loop(self: Arc<Self>) {
        let mut connected_rx = self.connected_tx.subscribe();
        loop {
            if self.cancel.is_cancelled() {
                break;
            }
            if !*connected_rx.borrow_and_update() {
                tokio::select! {
                    () = self.cancel.cancelled() => break,
                    res = connected_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        continue;
                    }
                }
            }

            let now = now_ms();
            // Periodic retention pruning (once per hour).
            let last_sweep = self.last_retention_sweep_ms.load(Ordering::Relaxed);
            if now.saturating_sub(last_sweep) >= RETENTION_SWEEP_INTERVAL_MS {
                self.last_retention_sweep_ms.store(now, Ordering::Relaxed);
                let cutoff = now.saturating_sub(RETENTION_DAYS * 86_400_000);
                if let Ok((runs_pruned, jobs_pruned)) = self.store.prune_expired(cutoff).await
                    && (runs_pruned > 0 || jobs_pruned > 0)
                {
                    debug!(runs_pruned, jobs_pruned, "pruned expired scheduler history");
                }
            }

            let due_or_next = self.collect_due_and_next_wake(now).await;
            match due_or_next {
                Ok((due_ids, next_wake_ms)) => {
                    if !due_ids.is_empty() {
                        for job_id in due_ids {
                            if self.cancel.is_cancelled() || !self.is_connected_and_reconciled() {
                                break;
                            }
                            self.fire_due_job(&job_id).await;
                        }
                        self.refresh_awareness_cache().await;
                        continue;
                    }

                    let sleep_dur = match next_wake_ms {
                        Some(target_ms) => {
                            let delta_ms = target_ms.saturating_sub(now_ms()).max(0);
                            Duration::from_millis(
                                u64::try_from(delta_ms)
                                    .unwrap_or(MAX_IDLE_SLEEP_SECS * 1_000)
                                    .min(MAX_IDLE_SLEEP_SECS * 1_000),
                            )
                        }
                        None => Duration::from_secs(MAX_IDLE_SLEEP_SECS),
                    };

                    tokio::select! {
                        () = self.cancel.cancelled() => break,
                        res = connected_rx.changed() => {
                            if res.is_err() {
                                break;
                            }
                        }
                        () = self.wake_notify.notified() => {}
                        () = tokio::time::sleep(sleep_dur) => {}
                    }
                }
                Err(err) => {
                    warn!(error = %err, "scheduler loop failed to query active jobs; backing off 5s");
                    tokio::select! {
                        () = self.cancel.cancelled() => break,
                        res = connected_rx.changed() => {
                            if res.is_err() {
                                break;
                            }
                        }
                        () = self.wake_notify.notified() => {}
                        () = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                }
            }
        }
    }

    async fn collect_due_and_next_wake(&self, now: i64) -> Result<(Vec<String>, Option<i64>)> {
        let active = self.store.list_active_jobs().await?;
        let mut due: Vec<(i64, String)> = Vec::new();
        let mut earliest_future: Option<i64> = None;

        for job in active {
            if let Some(next_ms) = job.next_fire_at_ms {
                if next_ms <= now {
                    due.push((next_ms, job.id));
                } else {
                    earliest_future = Some(earliest_future.map_or(next_ms, |e| e.min(next_ms)));
                }
            }
        }
        due.sort_by_key(|(ms, _)| *ms);
        Ok((due.into_iter().map(|(_, id)| id).collect(), earliest_future))
    }

    /// Evaluates overdue active jobs at startup/reconnect against `misfire_policy` + grace window.
    ///
    /// Caller MUST hold `dispatch_lock`.
    async fn run_misfire_recovery_locked(&self) {
        let now = now_ms();
        let cfg = self.current_config();
        let grace_ms = secs_to_ms(cfg.default_misfire_grace_secs);
        let Ok(active_jobs) = self.store.list_active_jobs().await else {
            return;
        };

        for job in active_jobs {
            let Some(scheduled_ms) = job.next_fire_at_ms else {
                continue;
            };
            if scheduled_ms > now {
                continue;
            }
            let lag_ms = now.saturating_sub(scheduled_ms);
            if lag_ms <= 5_000 {
                // Essentially on-time; let the regular loop fire it immediately.
                continue;
            }

            let Ok(Some(mut fresh)) = self.store.get_job(&job.id).await else {
                continue;
            };
            if fresh.status != JobStatus::Active || fresh.next_fire_at_ms != Some(scheduled_ms) {
                continue;
            }

            let should_skip = match fresh.misfire_policy {
                MisfirePolicy::RunOnce => false,
                MisfirePolicy::SkipAll => true,
                MisfirePolicy::SkipStale => lag_ms > grace_ms,
            };

            let (reason, idem_key, signal_summary, parent_signal_id) =
                resolve_pending_or_timer_fire(&fresh, scheduled_ms);

            if should_skip {
                let run_id = next_run_id();
                let run = JobRunRecord {
                    run_id,
                    job_id: fresh.id.clone(),
                    scheduled_for_ms: scheduled_ms,
                    fired_at_ms: now,
                    outcome: RunOutcome::SkippedMisfire,
                    fired_reason: reason,
                    idempotency_key: idem_key,
                    receipt: None,
                    signal_summary,
                    error_message: Some(format!(
                        "missed by {} (misfire_policy={})",
                        format_duration_compact(u64::try_from(lag_ms / 1_000).unwrap_or(0)),
                        fresh.misfire_policy
                    )),
                    duration_ms: 0,
                };
                fresh.pending_delivery = None;
                Self::advance_or_complete_job(&mut fresh, now, false);
                fresh.updated_at_ms = now;
                let updated = match self.store.record_run_and_update_job(&run, fresh).await {
                    Ok(updated) => updated,
                    Err(err) => {
                        tracing::warn!(
                            job_id = %run.job_id,
                            error = %err,
                            "failed to persist misfire skip run and job transition"
                        );
                        continue;
                    }
                };
                self.emit_run_skipped(&updated, &run, "skipped_misfire")
                    .await;
            } else {
                let _ = self
                    .execute_job_locked(
                        fresh,
                        scheduled_ms,
                        now,
                        reason,
                        idem_key,
                        false,
                        signal_summary,
                        parent_signal_id.as_deref(),
                    )
                    .await;
            }
        }
    }

    async fn fire_due_job(&self, job_id: &str) {
        let _guard = self.dispatch_lock.lock().await;
        if !self.is_connected_and_reconciled() {
            return;
        }
        let Ok(Some(job)) = self.store.get_job(job_id).await else {
            return;
        };
        if job.status != JobStatus::Active {
            return;
        }
        let now = now_ms();
        let Some(scheduled_ms) = job.next_fire_at_ms else {
            return;
        };
        if scheduled_ms > now {
            return;
        }
        let (reason, idem_key, signal_summary, parent_signal_id) =
            resolve_pending_or_timer_fire(&job, scheduled_ms);
        let _ = self
            .execute_job_locked(
                job,
                scheduled_ms,
                now,
                reason,
                idem_key,
                false,
                signal_summary,
                parent_signal_id.as_deref(),
            )
            .await;
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn execute_job_locked(
        &self,
        mut job: JobRecord,
        scheduled_for_ms: i64,
        fired_at_ms: i64,
        reason: FiredReason,
        idempotency_key: String,
        bypass_quiet: bool,
        signal_summary: Option<Value>,
        parent_signal_id: Option<&str>,
    ) -> Result<JobRunRecord> {
        let cfg = self.current_config();
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let started = std::time::Instant::now();

        // Check absolute expiry before dispatching (for non-manual fires).
        if reason != FiredReason::ManualTrigger
            && let Some(exp_ms) = job.expires_at_ms
            && fired_at_ms >= exp_ms
        {
            job.status = JobStatus::Completed;
            job.next_fire_at_ms = None;
            job.pending_coalesce = false;
            job.pending_delivery = None;
            job.updated_at_ms = fired_at_ms;
            let updated = self.store.update_job(job).await?;
            self.emit_job_changed("completed", &updated, None).await;
            return Err(SchedulerError::InvalidArgument("job expired".to_owned()));
        }

        // 1. Heartbeat zero-LLM idle-inactivity auto-skip check.
        if reason != FiredReason::ManualTrigger
            && job.managed_by.as_deref() == Some(HEARTBEAT_MANAGED_BY)
            && cfg.heartbeat_skip_if_idle_days > 0
            && self.should_skip_heartbeat_idle(&cfg, fired_at_ms).await
        {
            let run = JobRunRecord {
                run_id: next_run_id(),
                job_id: job.id.clone(),
                scheduled_for_ms,
                fired_at_ms,
                outcome: RunOutcome::SkippedIdleInactive,
                fired_reason: reason,
                idempotency_key,
                receipt: None,
                signal_summary: None,
                error_message: Some(format!(
                    "no external Foreground activity for >= {} days, zero Running Bots, and zero upcoming schedules within 48h",
                    cfg.heartbeat_skip_if_idle_days
                )),
                duration_ms: elapsed_ms(started),
            };
            Self::advance_or_complete_job(&mut job, fired_at_ms, false);
            job.updated_at_ms = fired_at_ms;
            let updated = self.store.record_run_and_update_job(&run, job).await?;
            self.emit_run_skipped(&updated, &run, "skipped_idle_inactive")
                .await;
            return Ok(run);
        }

        // 2. Quiet-hours governance (strictly scoped to TargetSpec::Foreground).
        let quiet_active = if cfg.quiet_hours_enabled {
            QuietWindow::from_hh_mm(&cfg.quiet_hours_start, &cfg.quiet_hours_end)
                .is_ok_and(|w| is_in_quiet_hours(fired_at_ms, &tz, w))
        } else {
            false
        };
        if !bypass_quiet
            && matches!(job.target, TargetSpec::Foreground { .. })
            && quiet_active
            && job.quiet_policy == Some(QuietPolicy::Defer)
        {
            let (deferred_ms, did_defer) =
                apply_quiet_deferral(fired_at_ms, &tz, &cfg, job.quiet_policy);
            if did_defer {
                let pending = capture_pending_delivery(
                    &job.trigger,
                    reason,
                    signal_summary.as_ref(),
                    parent_signal_id,
                );
                let run = JobRunRecord {
                    run_id: next_run_id(),
                    job_id: job.id.clone(),
                    scheduled_for_ms,
                    fired_at_ms,
                    outcome: RunOutcome::DeferredQuiet,
                    fired_reason: reason,
                    idempotency_key,
                    receipt: None,
                    signal_summary,
                    error_message: Some(format!(
                        "deferred until quiet_hours_end {}",
                        format_rfc3339_in_tz(deferred_ms, &tz)
                    )),
                    duration_ms: elapsed_ms(started),
                };
                job.next_fire_at_ms = Some(deferred_ms);
                if pending.is_some() {
                    job.pending_delivery = pending;
                }
                if matches!(
                    job.trigger,
                    TriggerSpec::Signal {
                        one_shot: false,
                        ..
                    }
                ) {
                    job.last_fired_at_ms = Some(fired_at_ms);
                }
                job.updated_at_ms = fired_at_ms;
                let updated = self.store.record_run_and_update_job(&run, job).await?;
                self.emit_run_skipped(&updated, &run, "deferred_quiet")
                    .await;
                return Ok(run);
            }
        }

        // 3. Exact overlap check (non-manual fires, and manual fires still respect target state if configured).
        if reason != FiredReason::ManualTrigger
            && job.overlap_policy != OverlapPolicy::Queue
            && self.is_target_busy(&job, fired_at_ms)
        {
            let pending = if job.overlap_policy == OverlapPolicy::Coalesce {
                capture_pending_delivery(
                    &job.trigger,
                    reason,
                    signal_summary.as_ref(),
                    parent_signal_id,
                )
            } else {
                None
            };
            let run = JobRunRecord {
                run_id: next_run_id(),
                job_id: job.id.clone(),
                scheduled_for_ms,
                fired_at_ms,
                outcome: RunOutcome::SkippedOverlap,
                fired_reason: reason,
                idempotency_key,
                receipt: None,
                signal_summary,
                error_message: Some(format!(
                    "target busy (overlap_policy={})",
                    job.overlap_policy
                )),
                duration_ms: elapsed_ms(started),
            };
            if job.overlap_policy == OverlapPolicy::Coalesce {
                job.pending_coalesce = true;
                if pending.is_some() {
                    job.pending_delivery = pending;
                }
            } else {
                job.pending_delivery = None;
            }
            if matches!(
                job.trigger,
                TriggerSpec::Signal {
                    one_shot: false,
                    ..
                }
            ) {
                job.last_fired_at_ms = Some(fired_at_ms);
            }
            // Advance recurring schedule so we don't spin tightly while busy.
            if !job.trigger.is_one_shot() {
                Self::advance_or_complete_job(&mut job, fired_at_ms, false);
            } else if job.overlap_policy == OverlapPolicy::Coalesce {
                // Keep one-shot pending until target idles.
                job.next_fire_at_ms = None;
            } else {
                Self::advance_or_complete_job(&mut job, fired_at_ms, false);
            }
            job.updated_at_ms = fired_at_ms;
            let updated = self.store.record_run_and_update_job(&run, job).await?;
            self.emit_run_skipped(&updated, &run, "skipped_overlap")
                .await;
            return Ok(run);
        }

        // 4. Dispatch onto kernel / SignalBus.
        let dispatch_res = self
            .dispatch_target(
                &job,
                &cfg,
                &tz,
                &tz_name,
                scheduled_for_ms,
                fired_at_ms,
                reason,
                &idempotency_key,
                quiet_active && !bypass_quiet,
                signal_summary.as_ref(),
                parent_signal_id,
            )
            .await;

        match dispatch_res {
            Ok((receipt_val, spawned_ephemeral_bot)) => {
                let run = JobRunRecord {
                    run_id: next_run_id(),
                    job_id: job.id.clone(),
                    scheduled_for_ms,
                    fired_at_ms,
                    outcome: RunOutcome::Dispatched,
                    fired_reason: reason,
                    idempotency_key,
                    receipt: Some(receipt_val),
                    signal_summary,
                    error_message: None,
                    duration_ms: elapsed_ms(started),
                };
                job.run_count = job.run_count.saturating_add(1);
                job.consecutive_failures = 0;
                job.last_fired_at_ms = Some(fired_at_ms);
                job.pending_delivery = None;
                if let Some(eph_id) = spawned_ephemeral_bot {
                    job.active_ephemeral_bot_id = Some(eph_id);
                }

                // Manual triggers on recurring jobs do NOT disturb their next scheduled tick unless
                // the job hits `max_runs` or is one-shot.
                let hit_max_runs = job
                    .max_runs
                    .is_some_and(|max| job.run_count >= u64::from(max));
                if hit_max_runs {
                    job.status = JobStatus::Completed;
                    job.next_fire_at_ms = None;
                    job.pending_coalesce = false;
                    job.pending_delivery = None;
                } else if reason != FiredReason::ManualTrigger || job.trigger.is_one_shot() {
                    Self::advance_or_complete_job(&mut job, fired_at_ms, true);
                }

                job.updated_at_ms = fired_at_ms;
                let completed = job.status == JobStatus::Completed;
                let updated = self.store.record_run_and_update_job(&run, job).await?;
                self.emit_run_fired(&updated, &run).await;
                if completed {
                    self.emit_job_changed("completed", &updated, None).await;
                }
                Ok(run)
            }
            Err(err) => {
                let err_msg = err.to_string();
                let pending = capture_pending_delivery(
                    &job.trigger,
                    reason,
                    signal_summary.as_ref(),
                    parent_signal_id,
                );
                let run = JobRunRecord {
                    run_id: next_run_id(),
                    job_id: job.id.clone(),
                    scheduled_for_ms,
                    fired_at_ms,
                    outcome: RunOutcome::Failed,
                    fired_reason: reason,
                    idempotency_key,
                    receipt: None,
                    signal_summary,
                    error_message: Some(err_msg.clone()),
                    duration_ms: elapsed_ms(started),
                };
                job.consecutive_failures = job.consecutive_failures.saturating_add(1);
                job.last_fired_at_ms = Some(fired_at_ms);

                let mut circuit_opened = false;
                if job.consecutive_failures >= cfg.circuit_breaker_threshold {
                    job.status = JobStatus::Paused;
                    job.pause_reason = Some("circuit_open".to_owned());
                    job.next_fire_at_ms = None;
                    job.pending_coalesce = false;
                    job.pending_delivery = None;
                    circuit_opened = true;
                } else if reason != FiredReason::ManualTrigger {
                    // Exponential retry backoff capped at 1h.
                    let shift = job.consecutive_failures.saturating_sub(1).min(10);
                    let backoff_secs = BASE_RETRY_BACKOFF_SECS
                        .saturating_mul(1u64 << shift)
                        .min(MAX_RETRY_BACKOFF_SECS);
                    let retry_at = fired_at_ms.saturating_add(secs_to_ms(backoff_secs));
                    job.next_fire_at_ms = Some(retry_at);
                    if pending.is_some() {
                        job.pending_delivery = pending;
                    }
                }

                job.updated_at_ms = fired_at_ms;
                let updated = self.store.record_run_and_update_job(&run, job).await?;
                self.emit_run_failed(&updated, &run, circuit_opened).await;
                if circuit_opened {
                    self.emit_job_changed("paused", &updated, None).await;
                }
                Ok(run)
            }
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn dispatch_target(
        &self,
        job: &JobRecord,
        cfg: &SchedulerRuntimeConfig,
        tz: &TimeZone,
        tz_name: &str,
        scheduled_for_ms: i64,
        fired_at_ms: i64,
        reason: FiredReason,
        idempotency_key: &str,
        quiet_active: bool,
        signal_summary: Option<&Value>,
        parent_signal_id: Option<&str>,
    ) -> Result<(Value, Option<BotId>)> {
        match &job.target {
            TargetSpec::Foreground { .. } => {
                let text = self
                    .render_foreground_message(
                        job,
                        cfg,
                        tz,
                        tz_name,
                        scheduled_for_ms,
                        fired_at_ms,
                        reason,
                        quiet_active,
                        signal_summary,
                    )
                    .await;
                let mut meta = Map::new();
                meta.insert("scheduler_job_id".to_owned(), json!(job.id));
                if let Some(ref key) = job.key {
                    meta.insert("scheduler_key".to_owned(), json!(key));
                }
                meta.insert("scheduler_fired_reason".to_owned(), json!(reason.as_str()));
                if job.managed_by.as_deref() == Some(HEARTBEAT_MANAGED_BY) {
                    meta.insert("scheduler_heartbeat".to_owned(), json!(true));
                }
                let req = TimelineSubmitRequest {
                    parts: vec![Part::text(text)],
                    priority: job.priority,
                    source_kind: Some("scheduler".to_owned()),
                    source_id: Some(self.own_source_id.clone()),
                    idempotency_key: Some(idempotency_key.to_owned()),
                    reply_to: None,
                    meta,
                };
                // Mark Foreground in-flight BEFORE submitting so a fast `TurnFinished` signal
                // serialized on `dispatch_lock` always clears it afterward rather than being
                // overwritten into a 15-minute lockup.
                let prev_fg_in_flight = self
                    .fg_in_flight_since_ms
                    .swap(fired_at_ms, Ordering::AcqRel);
                let receipt = match self.omachine.timeline().submit(&req).await {
                    Ok(receipt) => {
                        if !receipt.created {
                            self.fg_in_flight_since_ms
                                .store(prev_fg_in_flight, Ordering::Release);
                        }
                        receipt
                    }
                    Err(err) => {
                        self.fg_in_flight_since_ms
                            .store(prev_fg_in_flight, Ordering::Release);
                        return Err(SchedulerError::Transport(format!("timeline.submit: {err}")));
                    }
                };
                let val = serde_json::to_value(&receipt)
                    .map_err(|err| SchedulerError::Storage(err.to_string()))?;
                Ok((val, None))
            }
            TargetSpec::Bot { bot_id, .. } => {
                let text = render_bot_message(
                    job,
                    tz,
                    scheduled_for_ms,
                    fired_at_ms,
                    reason,
                    signal_summary,
                    &self.own_source_id,
                );
                let req = BotTalkRequest {
                    bot_id: bot_id.clone(),
                    parts: vec![Part::text(text)],
                    priority: job.priority,
                    idempotency_key: Some(idempotency_key.to_owned()),
                };
                // Mark Bot `Running` BEFORE `bot.talk` so a fast `BotStatusChanged(Idle)` signal
                // serialized on `dispatch_lock` always overwrites it afterward rather than sticking
                // the cache in `Running`.
                let prev_status = self.get_bot_status(bot_id);
                self.set_bot_status(bot_id.clone(), BotStatus::Running);
                let receipt = match self.omachine.bots().talk(&req).await {
                    Ok(receipt) => {
                        if !receipt.created {
                            self.restore_bot_status(bot_id, prev_status);
                        }
                        receipt
                    }
                    Err(err) => {
                        self.restore_bot_status(bot_id, prev_status);
                        return Err(SchedulerError::Transport(format!("bot.talk: {err}")));
                    }
                };
                let val = serde_json::to_value(&receipt)
                    .map_err(|err| SchedulerError::Storage(err.to_string()))?;
                Ok((val, None))
            }
            TargetSpec::EphemeralBot {
                name,
                role,
                instructions,
                groups,
                skills,
                ..
            } => {
                let text = render_bot_message(
                    job,
                    tz,
                    scheduled_for_ms,
                    fired_at_ms,
                    reason,
                    signal_summary,
                    &self.own_source_id,
                );
                let mut layers = BTreeMap::new();
                if groups.is_some() || skills.is_some() {
                    let layer = BotPolicyLayer {
                        capabilities: groups
                            .as_ref()
                            .map(|g| PolicyRule::allow_groups_with_kernel(g.iter().cloned())),
                        before_infer_hooks: None,
                        static_slots: None,
                        skills: skills
                            .as_ref()
                            .map(|s| PolicyRule::allow_skills(s.iter().cloned())),
                    };
                    layers.insert(MOUNT_POLICY_LAYER.to_owned(), layer);
                }
                let policy = BotPolicy {
                    layers,
                    in_roster: false,
                };
                let instance_name = format!("{name}-{}", job.run_count + 1);
                let mut req = BotSpawnRequest::new(instance_name, role.clone())
                    .with_parts(vec![Part::text(text)])
                    .with_policy(policy);
                if let Some(inst) = instructions.clone() {
                    req = req.with_instructions(inst);
                }
                let bot = self
                    .omachine
                    .bots()
                    .spawn(&req)
                    .await
                    .map_err(|err| SchedulerError::Transport(format!("bot.spawn: {err}")))?;
                let bot_id = bot.id.clone();
                self.set_bot_status(bot_id.clone(), bot.status);
                let val = json!({
                    "bot_id": bot_id,
                    "name": bot.name,
                    "status": bot.status,
                });
                Ok((val, Some(bot_id)))
            }
            TargetSpec::Signal { slug, data } => {
                let sig_name = format!("{SIGNAL_TICK_PREFIX}{slug}");
                let mut payload = json!({
                    "job_id": job.id,
                    "key": job.key,
                    "title": job.title,
                    "scheduled_for_ms": scheduled_for_ms,
                    "fired_at_ms": fired_at_ms,
                    "fired_reason": reason.as_str(),
                    "run_count": job.run_count + 1,
                    "data": data,
                });
                if let Some(sig) = signal_summary
                    && let Some(obj) = payload.as_object_mut()
                {
                    obj.insert("trigger_signal".to_owned(), sig.clone());
                }
                let mut req = SignalEmitRequest::new(sig_name, payload);
                let mut meta = ControlCallMeta::default();
                if let Some(pid) = parent_signal_id {
                    req = req.with_parent_signal_id(pid);
                    meta.parent_signal_id = Some(pid.to_owned());
                }
                let receipt = self
                    .omachine
                    .signals()
                    .emit_with_meta(&req, meta)
                    .await
                    .map_err(|err| SchedulerError::Transport(format!("signal.emit: {err}")))?;
                let val = serde_json::to_value(&receipt)
                    .map_err(|err| SchedulerError::Storage(err.to_string()))?;
                Ok((val, None))
            }
        }
    }

    async fn should_skip_heartbeat_idle(&self, cfg: &SchedulerRuntimeConfig, now: i64) -> bool {
        let baseline = self
            .last_external_fg_activity_ms()
            .unwrap_or(self.first_boot_ms);
        let threshold_ms = i64::from(cfg.heartbeat_skip_if_idle_days) * 86_400_000;
        if now.saturating_sub(baseline) < threshold_ms {
            return false;
        }
        // Check zero Running Bots.
        {
            let map = self
                .bot_statuses
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.values().any(|s| *s == BotStatus::Running) {
                return false;
            }
        }
        // Check zero other non-managed jobs due within 48 hours.
        if let Ok(active) = self.store.list_active_jobs().await {
            let horizon = now.saturating_add(FORTY_EIGHT_HOURS_MS);
            if active.iter().any(|j| {
                j.managed_by.is_none()
                    && j.next_fire_at_ms
                        .is_some_and(|ms| ms >= now && ms <= horizon)
            }) {
                return false;
            }
        }
        true
    }

    fn is_target_busy(&self, job: &JobRecord, now: i64) -> bool {
        match &job.target {
            TargetSpec::Foreground { .. } => {
                let since = self.fg_in_flight_since_ms.load(Ordering::Acquire);
                since > 0 && now.saturating_sub(since) < FOREGROUND_IN_FLIGHT_TTL_MS
            }
            TargetSpec::Bot { bot_id, .. } => {
                let map = self
                    .bot_statuses
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.get(bot_id).copied() == Some(BotStatus::Running)
            }
            TargetSpec::EphemeralBot { .. } => job.active_ephemeral_bot_id.is_some(),
            TargetSpec::Signal { .. } => false,
        }
    }

    fn advance_or_complete_job(job: &mut JobRecord, now: i64, was_dispatched: bool) {
        if job.trigger.is_one_shot() {
            job.status = JobStatus::Completed;
            job.next_fire_at_ms = None;
            job.pending_coalesce = false;
            job.pending_delivery = None;
            return;
        }
        match &job.trigger {
            TriggerSpec::Idle { .. }
            | TriggerSpec::Signal {
                one_shot: false, ..
            } => {
                job.next_fire_at_ms = None;
            }
            TriggerSpec::Cron { .. } | TriggerSpec::Every { .. } => {
                let jitter_draw = Some(rand::rng().random::<u64>());
                if let Ok(Some((next_ms, _))) = compute_next_fire_ms(&job.trigger, now, jitter_draw)
                {
                    if let Some(exp_ms) = job.expires_at_ms
                        && next_ms >= exp_ms
                    {
                        job.status = JobStatus::Completed;
                        job.next_fire_at_ms = None;
                        job.pending_coalesce = false;
                        job.pending_delivery = None;
                    } else {
                        job.next_fire_at_ms = Some(next_ms);
                    }
                } else {
                    if was_dispatched {
                        job.status = JobStatus::Completed;
                        job.pending_delivery = None;
                    }
                    job.next_fire_at_ms = None;
                }
            }
            TriggerSpec::At { .. } | TriggerSpec::Signal { one_shot: true, .. } => {
                job.status = JobStatus::Completed;
                job.next_fire_at_ms = None;
                job.pending_delivery = None;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn render_foreground_message(
        &self,
        job: &JobRecord,
        cfg: &SchedulerRuntimeConfig,
        tz: &TimeZone,
        _tz_name: &str,
        scheduled_for_ms: i64,
        fired_at_ms: i64,
        reason: FiredReason,
        quiet_active: bool,
        signal_summary: Option<&Value>,
    ) -> String {
        let prompt = match &job.target {
            TargetSpec::Foreground { prompt } => prompt.as_str(),
            _ => "",
        };
        let mut out = String::with_capacity(prompt.len() + 384);
        out.push_str("[Scheduler Trigger Fired]\n");
        let _ = writeln!(out, "job_id: {}", job.id);
        if let Some(ref key) = job.key {
            let _ = writeln!(out, "key: {key}");
        }
        let _ = writeln!(out, "title: {}", job.title);
        if job.owner_scope.starts_with("ext:") {
            let _ = writeln!(out, "[origin_extension: {}]", job.owner_scope);
        }
        let _ = writeln!(out, "trigger: {}", describe_trigger(&job.trigger, tz));
        let _ = writeln!(out, "fired_reason: {reason}");
        let _ = writeln!(
            out,
            "scheduled_at: {}",
            format_rfc3339_in_tz(scheduled_for_ms, tz)
        );
        let _ = writeln!(out, "fired_at: {}", format_rfc3339_in_tz(fired_at_ms, tz));

        let delay_secs = (fired_at_ms - scheduled_for_ms) / 1_000;
        if delay_secs >= 60 {
            let _ = writeln!(
                out,
                "delayed_by: {}",
                format_duration_compact(u64::try_from(delay_secs).unwrap_or(0))
            );
        }

        if cfg.quiet_hours_enabled && quiet_active {
            match job.quiet_policy {
                Some(QuietPolicy::RunSilent) => {
                    let _ = writeln!(
                        out,
                        "quiet_hours: active (run_silent: do NOT call {KERNEL_CAPABILITY_SEND}() for non-urgent notifications; perform background prep only)"
                    );
                }
                Some(QuietPolicy::Bypass) => {
                    out.push_str("quiet_hours: active (bypass: explicit user alarm overriding quiet hours)\n");
                }
                Some(QuietPolicy::Defer) | None => {
                    out.push_str("quiet_hours: active\n");
                }
            }
        } else {
            out.push_str("quiet_hours: inactive\n");
        }

        if !job.metadata.is_empty()
            && let Ok(meta_json) = serde_json::to_string(&job.metadata)
        {
            let _ = writeln!(out, "metadata: {meta_json}");
        }

        // Live situational counters for managed Heartbeat ticks.
        if job.managed_by.as_deref() == Some(HEARTBEAT_MANAGED_BY) {
            let last_act = self
                .last_external_fg_activity_ms()
                .map_or_else(|| "unknown".to_owned(), |ms| format_rfc3339_in_tz(ms, tz));
            let last_hb = job
                .last_fired_at_ms
                .map_or_else(|| "never".to_owned(), |ms| format_rfc3339_in_tz(ms, tz));
            let active_bots = {
                let map = self
                    .bot_statuses
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.values()
                    .filter(|s| matches!(s, BotStatus::Running | BotStatus::Idle))
                    .count()
            };
            let upcoming_48h = self.store.list_active_jobs().await.map_or(0, |jobs| {
                let horizon = fired_at_ms.saturating_add(FORTY_EIGHT_HOURS_MS);
                jobs.iter()
                    .filter(|j| {
                        j.managed_by.is_none()
                            && j.next_fire_at_ms
                                .is_some_and(|ms| ms >= fired_at_ms && ms <= horizon)
                    })
                    .count()
            });
            let _ = writeln!(out, "last_user_activity: {last_act}");
            let _ = writeln!(out, "last_heartbeat: {last_hb}");
            let _ = writeln!(out, "active_bots: {active_bots}");
            let _ = writeln!(out, "upcoming_48h: {upcoming_48h}");
        }

        if let Some(sig) = signal_summary {
            out.push_str("<trigger_signal_payload>\n");
            out.push_str(&truncate_json_for_prompt(
                sig,
                MAX_TRIGGER_SIGNAL_PAYLOAD_BYTES,
            ));
            out.push_str("\n</trigger_signal_payload>\n");
        }

        out.push_str("<scheduled_task>\n");
        out.push_str(prompt);
        out.push_str("\n</scheduled_task>");
        out
    }

    pub(crate) async fn refresh_awareness_cache(&self) {
        let active_jobs = self.store.list_active_jobs().await.unwrap_or_default();
        let circuit_open_jobs = self
            .store
            .list_circuit_open_jobs()
            .await
            .unwrap_or_default();
        let config = self.current_config();
        let mut guard = self
            .awareness
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_jobs = active_jobs;
        guard.circuit_open_jobs = circuit_open_jobs;
        guard.config = config;
    }

    /// Queries public read-only `signal.list` and updates the in-memory watchable custom signal
    /// catalog (excluding this extension's own signals suppressed by `exclude_self` and filtering
    /// strictly through `validate_signal_trigger_pattern`) for `<1 ms` `<scheduler_context>` rendering.
    pub(crate) async fn refresh_watchable_signals(&self) {
        match self.omachine.signals().list().await {
            Ok(specs) => {
                let mut names: Vec<String> = specs
                    .into_iter()
                    .filter(|spec| {
                        spec.owner.as_ref() != Some(&self.own_source_id)
                            && validate_signal_trigger_pattern(&spec.name).is_ok()
                    })
                    .map(|spec| spec.name)
                    .collect();
                names.sort();
                names.dedup();
                self.awareness
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .watchable_signals = names;
            }
            Err(err) => {
                debug!(error = %err, "non-fatal: signal.list unavailable during signal catalog refresh");
            }
        }
    }

    fn get_bot_status(&self, bot_id: &BotId) -> Option<BotStatus> {
        self.bot_statuses
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(bot_id)
            .copied()
    }

    fn set_bot_status(&self, bot_id: BotId, status: BotStatus) {
        let mut map = self
            .bot_statuses
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if status == BotStatus::Closed {
            map.remove(&bot_id);
        } else {
            map.insert(bot_id, status);
        }
    }

    fn restore_bot_status(&self, bot_id: &BotId, prev: Option<BotStatus>) {
        let mut map = self
            .bot_statuses
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match prev {
            Some(status) if status != BotStatus::Closed => {
                map.insert(bot_id.clone(), status);
            }
            _ => {
                map.remove(bot_id);
            }
        }
    }

    // -----------------------------------------------------------------------
    // 15 Control Plane & Capability Service Operations
    // -----------------------------------------------------------------------

    /// `scheduler.status`
    pub(crate) async fn status(&self, actor: &Actor) -> Result<SchedulerStatusReport> {
        let now = now_ms();
        let cfg = self.current_config();
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let diag = self.store.diagnostics().await?;
        let active_jobs = self.store.list_active_jobs().await?;
        let admin = is_admin_actor(actor);
        let scope_restrict = (!admin).then(|| actor_owner_scope(actor));

        let (quiet_active, quiet_next_change) = if cfg.quiet_hours_enabled {
            let window = QuietWindow::from_hh_mm(&cfg.quiet_hours_start, &cfg.quiet_hours_end)?;
            let active = is_in_quiet_hours(now, &tz, window);
            let next_change =
                next_quiet_boundary_ms(now, &tz, window).map(|ms| format_rfc3339_in_tz(ms, &tz));
            (active, next_change)
        } else {
            (false, None)
        };

        let next_job = active_jobs
            .iter()
            .filter(|j| {
                scope_restrict
                    .as_ref()
                    .is_none_or(|scope| &j.owner_scope == scope)
            })
            .filter_map(|j| j.next_fire_at_ms.map(|ms| (ms, j)))
            .min_by_key(|(ms, _)| *ms)
            .map(|(ms, j)| NextJobBrief {
                job_id: j.id.clone(),
                title: j.title.clone(),
                target_kind: j.target.kind_str().to_owned(),
                next_fire_at: format_rfc3339_in_tz(ms, &tz),
                next_fire_in_secs: (ms - now) / 1_000,
            });

        let hb_job = self
            .store
            .get_live_job_by_key(OWNER_SCOPE_SYSTEM, HEARTBEAT_JOB_KEY)
            .await?;
        let hb_last_outcome = match hb_job.as_ref() {
            Some(j) => self
                .store
                .list_recent_runs_for_job(&j.id, 1)
                .await?
                .into_iter()
                .next()
                .map(|r| r.outcome),
            None => None,
        };
        let heartbeat = HeartbeatStatusView {
            enabled: cfg.heartbeat_enabled,
            job_id: hb_job.as_ref().map(|j| j.id.clone()),
            cron: cfg.heartbeat_cron.clone(),
            skip_if_idle_days: cfg.heartbeat_skip_if_idle_days,
            next_fire_at: hb_job
                .as_ref()
                .and_then(|j| j.next_fire_at_ms)
                .map(|ms| format_rfc3339_in_tz(ms, &tz)),
            last_fired_at_ms: hb_job.as_ref().and_then(|j| j.last_fired_at_ms),
            last_outcome: hb_last_outcome,
        };

        Ok(SchedulerStatusReport {
            timezone: tz_name.clone(),
            timezone_configured: cfg.default_timezone.is_some(),
            local_time: format_human_local(now, &tz, &tz_name),
            now_ms: now,
            quiet_hours_enabled: cfg.quiet_hours_enabled,
            quiet_hours_active: quiet_active,
            quiet_hours_window: cfg.quiet_hours_window_label(),
            quiet_hours_next_change: quiet_next_change,
            heartbeat,
            counts: diag.counts,
            next_job,
            last_external_fg_activity_ms: admin
                .then(|| self.last_external_fg_activity_ms())
                .flatten(),
            schema_version: diag.schema_version,
            db_size_bytes: diag.db_size_bytes,
            config_revision: self.config_revision(),
        })
    }

    /// `scheduler.stats`
    pub(crate) async fn stats(&self, req: &SchedulerStatsRequest) -> Result<SchedulerStatsReport> {
        let now = now_ms();
        let (window_label, span_ms) = match req.window.as_deref().unwrap_or("24h").trim() {
            "24h" => ("24h", 24 * 60 * 60 * 1_000_i64),
            "7d" => ("7d", 7 * 24 * 60 * 60 * 1_000_i64),
            "30d" => ("30d", 30 * 24 * 60 * 60 * 1_000_i64),
            other => {
                return Err(SchedulerError::InvalidArgument(format!(
                    "invalid stats window '{other}' (expected '24h', '7d', or '30d')"
                )));
            }
        };
        let since_ms = now.saturating_sub(span_ms);
        let by_outcome = self.store.count_runs_by_outcome(since_ms, now + 1).await?;
        let total_runs = by_outcome.dispatched
            + by_outcome.skipped_overlap
            + by_outcome.deferred_quiet
            + by_outcome.skipped_misfire
            + by_outcome.skipped_idle_inactive
            + by_outcome.failed;

        let active_jobs = self.store.list_active_jobs().await?;
        let diag = self.store.diagnostics().await?;
        let mut by_target: BTreeMap<&'static str, u64> = BTreeMap::new();
        let mut by_trigger: BTreeMap<&'static str, u64> = BTreeMap::new();
        for job in active_jobs {
            *by_target.entry(job.target.kind_str()).or_insert(0) += 1;
            *by_trigger.entry(job.trigger.kind_str()).or_insert(0) += 1;
        }
        let active_by_target: Map<String, Value> = by_target
            .into_iter()
            .map(|(k, v)| (k.to_owned(), json!(v)))
            .collect();
        let active_by_trigger: Map<String, Value> = by_trigger
            .into_iter()
            .map(|(k, v)| (k.to_owned(), json!(v)))
            .collect();

        Ok(SchedulerStatsReport {
            window: window_label.to_owned(),
            since_ms,
            until_ms: now,
            total_runs,
            by_outcome,
            active_by_target,
            active_by_trigger,
            circuit_open_jobs: diag.counts.circuit_open,
        })
    }

    /// `scheduler.test_config`
    pub(crate) async fn test_config(&self) -> Result<SchedulerConfigTestReport> {
        let started = std::time::Instant::now();
        let cfg = self.current_config();
        cfg.validate()?;
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let diag = self.store.diagnostics().await?;
        let now = now_ms();
        let next_heartbeat_at = if cfg.heartbeat_enabled {
            let trig = TriggerSpec::Cron {
                expr: cfg.heartbeat_cron.clone(),
                tz: tz_name.clone(),
            };
            compute_next_fire_ms(&trig, now, None)?.map(|(ms, _)| format_rfc3339_in_tz(ms, &tz))
        } else {
            None
        };
        let latency = elapsed_ms(started);
        let summary = format!(
            "scheduler.db v{} healthy ({} active, {} paused); tz={tz_name}; quiet={}; heartbeat={}",
            diag.schema_version,
            diag.counts.active,
            diag.counts.paused,
            if cfg.quiet_hours_enabled {
                cfg.quiet_hours_window_label()
            } else {
                "disabled".to_owned()
            },
            if cfg.heartbeat_enabled {
                cfg.heartbeat_cron.as_str()
            } else {
                "disabled"
            }
        );
        Ok(SchedulerConfigTestReport {
            ok: true,
            effective_timezone: tz_name,
            timezone_configured: cfg.default_timezone.is_some(),
            summary,
            next_heartbeat_at,
            db_latency_ms: latency,
        })
    }

    /// `scheduler.calendar`
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn calendar(
        &self,
        actor: &Actor,
        req: &CalendarRequest,
    ) -> Result<CalendarResponse> {
        let now = now_ms();
        let from_ms = req.from_ms.unwrap_or(now);
        let to_ms = req.to_ms.unwrap_or_else(|| from_ms + 7 * 86_400_000);
        if to_ms <= from_ms {
            return Err(SchedulerError::InvalidArgument(
                "calendar 'to_ms' must be strictly greater than 'from_ms'".to_owned(),
            ));
        }
        if to_ms.saturating_sub(from_ms) > MAX_CALENDAR_SPAN_DAYS * 86_400_000 {
            return Err(SchedulerError::InvalidArgument(format!(
                "calendar range cannot exceed {MAX_CALENDAR_SPAN_DAYS} days"
            )));
        }

        let cfg = self.current_config();
        let (default_tz, default_tz_name) =
            resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let (display_tz, display_tz_name) =
            match req.tz.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => {
                    let z = parse_timezone(raw)?;
                    let canonical = z.iana_name().unwrap_or(raw).to_owned();
                    (z, canonical)
                }
                None => (default_tz.clone(), default_tz_name),
            };
        let limit = req
            .limit
            .unwrap_or(DEFAULT_CALENDAR_LIMIT)
            .clamp(1, MAX_CALENDAR_LIMIT);

        let scope_restrict = (!is_admin_actor(actor)).then(|| actor_owner_scope(actor));
        let active_jobs = self.store.list_active_jobs().await?;
        let mut occs: Vec<CalendarOccurrence> = Vec::new();
        let mut truncated = false;

        for job in active_jobs {
            if let Some(ref scope) = scope_restrict
                && &job.owner_scope != scope
            {
                continue;
            }
            if !req.include_managed && job.managed_by.is_some() {
                continue;
            }
            if let Some(ref tk) = req.target_kind
                && job.target.kind_str() != tk.trim()
            {
                continue;
            }
            if let Some(ref tag) = req.tag
                && !job.tags.iter().any(|t| t == tag.trim())
            {
                continue;
            }

            let job_end = job.expires_at_ms.map_or(to_ms, |e| e.min(to_ms));
            if job_end <= from_ms {
                continue;
            }
            let remaining_runs = job
                .max_runs
                .map(|m| usize::try_from(u64::from(m).saturating_sub(job.run_count)).unwrap_or(0));

            let projected = expand_job_occurrences(
                &job,
                from_ms,
                job_end,
                remaining_runs,
                limit + 1,
                &default_tz,
                &cfg,
            )?;
            for (scheduled_at_ms, effective_at_ms, quiet_deferred) in projected {
                occs.push(CalendarOccurrence {
                    job_id: job.id.clone(),
                    key: job.key.clone(),
                    title: job.title.clone(),
                    tags: job.tags.clone(),
                    target_kind: job.target.kind_str().to_owned(),
                    priority: job.priority,
                    managed_by: job.managed_by.clone(),
                    scheduled_at_ms,
                    scheduled_at: format_rfc3339_in_tz(scheduled_at_ms, &display_tz),
                    effective_at_ms,
                    effective_at: format_rfc3339_in_tz(effective_at_ms, &display_tz),
                    quiet_deferred,
                });
            }
        }

        occs.sort_by_key(|o| (o.effective_at_ms, o.scheduled_at_ms, o.job_id.clone()));
        if occs.len() > limit {
            occs.truncate(limit);
            truncated = true;
        }

        Ok(CalendarResponse {
            timezone: display_tz_name,
            from_ms,
            to_ms,
            occurrences: occs,
            truncated,
        })
    }

    /// `scheduler.job.list`
    pub(crate) async fn list_jobs(
        &self,
        actor: &Actor,
        mut req: JobListRequest,
    ) -> Result<JobListResponse> {
        if !is_admin_actor(actor) {
            req.owner_scope = Some(actor_owner_scope(actor));
        }
        let cfg = self.current_config();
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let now = now_ms();
        let page = self.store.list_jobs(&req).await?;
        let jobs = page
            .jobs
            .into_iter()
            .map(|mut j| {
                decorate_job_times(&mut j, &tz, now);
                j
            })
            .collect();
        Ok(JobListResponse {
            timezone: tz_name,
            jobs,
            has_more: page.has_more,
            next_cursor: page.next_cursor,
        })
    }

    /// `scheduler.job.get`
    pub(crate) async fn get_job(
        &self,
        actor: &Actor,
        req: &JobGetRequest,
    ) -> Result<JobGetResponse> {
        let mut job = self
            .resolve_job_for_actor(
                actor,
                req.job_id.as_deref(),
                req.key.as_deref(),
                req.owner_scope.as_deref(),
                false,
            )
            .await?;
        let cfg = self.current_config();
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let now = now_ms();
        decorate_job_times(&mut job, &tz, now);

        let upcoming_fires = if job.status == JobStatus::Active {
            preview_trigger_fires(
                &job.trigger,
                job.next_fire_at_ms,
                matches!(job.target, TargetSpec::Foreground { .. }),
                job.quiet_policy,
                3,
                now,
                &tz,
                &tz,
                &cfg,
            )
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        let recent_runs = self.store.list_recent_runs_for_job(&job.id, 5).await?;
        Ok(JobGetResponse {
            timezone: tz_name,
            job,
            upcoming_fires,
            recent_runs,
        })
    }

    /// `scheduler.job.create` (and underlying engine path for `ext_scheduler_jobs__create` & `ext_scheduler_wake__set`).
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn create_job(
        &self,
        actor: &Actor,
        req: JobCreateRequest,
    ) -> Result<JobCreateResponse> {
        let now = now_ms();
        let cfg = self.current_config();
        let (tz, _) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;

        // Enforce anti-privilege-laundering & ownership boundary!
        let owner_scope = actor_owner_scope(actor);
        let quota_limit = match actor {
            Actor::Foreground | Actor::Control { .. } => Some(MAX_ACTIVE_JOBS_USER),
            Actor::Bot { id, .. } => {
                // Bots may ONLY target themselves.
                match &req.target {
                    TargetSpec::Bot { bot_id, .. } if bot_id == id => {}
                    _ => {
                        return Err(SchedulerError::Unauthorized(
                            "Bots may only schedule self-wakeups targeting their own bot_id"
                                .to_owned(),
                        ));
                    }
                }
                Some(MAX_ACTIVE_JOBS_PER_BOT)
            }
            Actor::Extension { id } => {
                // Prevent sibling extensions from laundering scheduler's `bot_control` syscall.
                if matches!(
                    req.target,
                    TargetSpec::Bot { .. } | TargetSpec::EphemeralBot { .. }
                ) {
                    return Err(SchedulerError::Unauthorized(format!(
                        "extension 'ext:{id}' is not permitted to create 'bot' or 'ephemeral_bot' targets (only 'foreground' and 'signal' targets are allowed for sibling extensions)"
                    )));
                }
                Some(MAX_ACTIVE_JOBS_PER_EXTENSION)
            }
        };

        let title = validate_title(&req.title)?;
        let key = match req.key.as_deref() {
            Some(raw) => Some(validate_key(raw, false)?),
            None => None,
        };
        req.target.validate()?;
        let tags = validate_tags(&req.tags)?;
        validate_metadata(&req.metadata)?;

        // Quiet policy is valid strictly for Foreground targets.
        let quiet_policy = if matches!(req.target, TargetSpec::Foreground { .. }) {
            Some(req.quiet_policy.unwrap_or(QuietPolicy::Defer))
        } else {
            if req.quiet_policy.is_some() {
                return Err(SchedulerError::InvalidArgument(
                    "quiet_policy is only supported for 'foreground' targets (bots and signals are never delayed by quiet hours)"
                        .to_owned(),
                ));
            }
            None
        };

        // Verify persistent Bot target exists and is not Closed.
        if let TargetSpec::Bot { ref bot_id, .. } = req.target
            && !matches!(actor, Actor::Bot { id, .. } if id == bot_id)
        {
            match self.omachine.bots().get(bot_id).await {
                Ok(Some(rec)) => {
                    if rec.status == BotStatus::Closed {
                        return Err(SchedulerError::InvalidArgument(format!(
                            "target bot '{bot_id}' is already closed"
                        )));
                    }
                    self.set_bot_status(bot_id.clone(), rec.status);
                }
                Ok(None) => {
                    return Err(SchedulerError::NotFound(format!(
                        "target bot '{bot_id}' not found"
                    )));
                }
                Err(err) => {
                    return Err(SchedulerError::Transport(format!(
                        "verify target bot '{bot_id}': {err}"
                    )));
                }
            }
        }

        let (trigger, mut next_fire_at_ms) = normalize_trigger(&req.trigger, now, &cfg)?;
        // If creating an `idle` trigger and recent external activity already exists, arm relative to it.
        if let TriggerSpec::Idle { idle_secs, .. } = trigger
            && let Some(last_act) = self.last_external_fg_activity_ms()
        {
            let due = last_act.saturating_add(secs_to_ms(idle_secs));
            if due > now {
                next_fire_at_ms = Some(due);
            }
        }

        let expires_at_ms = match req.expires_at.as_deref() {
            Some(raw) => {
                let ms = parse_rfc3339_ms(raw)?;
                if ms <= now {
                    return Err(SchedulerError::InvalidArgument(
                        "expires_at must be in the future".to_owned(),
                    ));
                }
                Some(ms)
            }
            None => None,
        };
        if let Some(0) = req.max_runs {
            return Err(SchedulerError::InvalidArgument(
                "max_runs must be >= 1".to_owned(),
            ));
        }

        let is_at = matches!(trigger, TriggerSpec::At { .. });
        let overlap_policy = req.overlap_policy.unwrap_or(if is_at {
            OverlapPolicy::Queue
        } else {
            OverlapPolicy::Skip
        });
        let misfire_policy = req.misfire_policy.unwrap_or(if is_at {
            MisfirePolicy::RunOnce
        } else {
            MisfirePolicy::SkipStale
        });

        let mut record = JobRecord {
            id: next_job_id(),
            owner_scope,
            created_by_actor: actor_label(actor),
            key,
            title,
            status: JobStatus::Active,
            pause_reason: None,
            managed_by: None,
            trigger,
            target: req.target,
            priority: req.priority.unwrap_or(Priority::Normal),
            quiet_policy,
            overlap_policy,
            misfire_policy,
            tags,
            metadata: req.metadata,
            max_runs: req.max_runs,
            expires_at_ms,
            next_fire_at_ms,
            next_fire_at: None,
            next_fire_in_secs: None,
            pending_coalesce: false,
            pending_delivery: None,
            active_ephemeral_bot_id: None,
            run_count: 0,
            consecutive_failures: 0,
            last_fired_at_ms: None,
            created_at_ms: now,
            updated_at_ms: now,
        };

        let mut old_ephemeral_to_close: Option<BotId> = None;
        let guard = self.dispatch_lock.lock().await;
        if let Some(ref key) = record.key
            && let Some(existing) = self
                .store
                .get_live_job_by_key(&record.owner_scope, key)
                .await?
            && let Some(eph_id) = existing.active_ephemeral_bot_id
        {
            if matches!(record.target, TargetSpec::EphemeralBot { .. }) {
                record.active_ephemeral_bot_id = Some(eph_id);
            } else {
                old_ephemeral_to_close = Some(eph_id);
            }
        }
        let mut outcome = self.store.upsert_job(record, quota_limit).await?;
        if let Some(ref old_eph) = old_ephemeral_to_close {
            if let Err(err) = self.omachine.bots().close(old_eph).await {
                debug!(
                    bot_id = %old_eph,
                    job_id = %outcome.job.id,
                    error = %err,
                    "non-fatal: failed to close previous ephemeral bot after keyed target change"
                );
            } else {
                self.set_bot_status(old_eph.clone(), BotStatus::Closed);
            }
        }
        drop(guard);

        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
        self.emit_job_changed(&outcome.action, &outcome.job, None)
            .await;

        decorate_job_times(&mut outcome.job, &tz, now);
        Ok(JobCreateResponse {
            action: outcome.action,
            job: outcome.job,
        })
    }

    /// `scheduler.job.update`
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn update_job(
        &self,
        actor: &Actor,
        req: JobUpdateRequest,
    ) -> Result<JobUpdateResponse> {
        let now = now_ms();
        let cfg = self.current_config();
        let (tz, _) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;

        let guard = self.dispatch_lock.lock().await;
        let mut job = self
            .resolve_job_for_actor(
                actor,
                req.job_id.as_deref(),
                req.key.as_deref(),
                req.owner_scope.as_deref(),
                true,
            )
            .await?;

        if let Some(ref managed) = job.managed_by {
            let msg = if matches!(actor, Actor::Control { .. }) {
                format!(
                    "job '{}' is managed by '{managed}'; modify it via 'om ext config scheduler set ...' or 'om scheduler heartbeat disable|enable'",
                    job.id
                )
            } else {
                format!(
                    "job '{}' is operator-managed ('{managed}') and cannot be modified by agent tools; ask the operator to update its scheduler configuration",
                    job.id
                )
            };
            return Err(SchedulerError::Unauthorized(msg));
        }
        if !job.status.is_live() {
            return Err(SchedulerError::InvalidArgument(format!(
                "cannot update terminal job '{}' (status={})",
                job.id, job.status
            )));
        }

        let mut recompute_next = false;

        if let Some(ref raw_title) = req.title {
            job.title = validate_title(raw_title)?;
        }
        if let Some(ref trig_in) = req.trigger {
            let (new_trig, new_next) = normalize_trigger(trig_in, now, &cfg)?;
            job.trigger = new_trig;
            job.next_fire_at_ms = new_next;
            job.pending_coalesce = false;
            job.pending_delivery = None;
            recompute_next = false;
        }
        if let Some(ref new_prompt) = req.prompt {
            validate_prompt(new_prompt)?;
            match &mut job.target {
                TargetSpec::Foreground { prompt }
                | TargetSpec::Bot { prompt, .. }
                | TargetSpec::EphemeralBot { prompt, .. } => {
                    prompt.clone_from(new_prompt);
                }
                TargetSpec::Signal { .. } => {
                    return Err(SchedulerError::InvalidArgument(
                        "cannot set 'prompt' on a 'signal' target (use 'data' instead)".to_owned(),
                    ));
                }
            }
        }
        if let Some(new_data) = req.data {
            match &mut job.target {
                TargetSpec::Signal { data, .. } => {
                    *data = new_data;
                    job.target.validate()?;
                }
                _ => {
                    return Err(SchedulerError::InvalidArgument(
                        "cannot set 'data' on a non-signal target (use 'prompt' instead)"
                            .to_owned(),
                    ));
                }
            }
        }
        if let Some(prio) = req.priority {
            job.priority = prio;
        }
        if let Some(qp) = req.quiet_policy {
            if !matches!(job.target, TargetSpec::Foreground { .. }) {
                return Err(SchedulerError::InvalidArgument(
                    "quiet_policy is only supported for 'foreground' targets".to_owned(),
                ));
            }
            job.quiet_policy = Some(qp);
        }
        if let Some(op) = req.overlap_policy {
            job.overlap_policy = op;
        }
        if let Some(mp) = req.misfire_policy {
            job.misfire_policy = mp;
        }
        if let Some(ref raw_tags) = req.tags {
            job.tags = validate_tags(raw_tags)?;
        }
        if let Some(ref raw_meta) = req.metadata {
            validate_metadata(raw_meta)?;
            job.metadata = raw_meta.clone();
        }
        if let Some(max_opt) = req.max_runs {
            if max_opt == Some(0) {
                return Err(SchedulerError::InvalidArgument(
                    "max_runs must be >= 1".to_owned(),
                ));
            }
            job.max_runs = max_opt;
        }
        if let Some(exp_opt) = req.expires_at {
            job.expires_at_ms = match exp_opt {
                Some(raw) => {
                    let ms = parse_rfc3339_ms(&raw)?;
                    if ms <= now {
                        return Err(SchedulerError::InvalidArgument(
                            "expires_at must be in the future".to_owned(),
                        ));
                    }
                    Some(ms)
                }
                None => None,
            };
        }

        let mut event_action = "updated";
        if let Some(want_paused) = req.paused {
            if want_paused {
                job.status = JobStatus::Paused;
                job.pause_reason = Some("manual".to_owned());
                job.next_fire_at_ms = None;
                job.pending_coalesce = false;
                job.pending_delivery = None;
                event_action = "paused";
            } else {
                if let TargetSpec::Bot { ref bot_id, .. } = job.target {
                    match self.omachine.bots().get(bot_id).await {
                        Ok(Some(rec)) => {
                            self.set_bot_status(bot_id.clone(), rec.status);
                            if rec.status == BotStatus::Closed {
                                return Err(SchedulerError::InvalidArgument(format!(
                                    "cannot resume job '{}': target bot '{bot_id}' is closed",
                                    job.id
                                )));
                            }
                        }
                        Ok(None) => {
                            return Err(SchedulerError::NotFound(format!(
                                "cannot resume job '{}': target bot '{bot_id}' not found",
                                job.id
                            )));
                        }
                        Err(err) => {
                            return Err(SchedulerError::Transport(format!(
                                "verify target bot '{bot_id}': {err}"
                            )));
                        }
                    }
                }
                if let TriggerSpec::At { at_ms } = job.trigger
                    && at_ms < now.saturating_sub(AT_PAST_TOLERANCE_MS)
                {
                    return Err(SchedulerError::InvalidArgument(format!(
                        "cannot resume one-shot 'at' job '{}' whose timestamp ({}) is in the past; provide a new future trigger",
                        job.id,
                        format_rfc3339_in_tz(at_ms, &tz)
                    )));
                }
                job.status = JobStatus::Active;
                job.pause_reason = None;
                job.consecutive_failures = 0;
                job.pending_delivery = None;
                recompute_next = true;
                event_action = "resumed";
            }
        }

        if job.status == JobStatus::Paused {
            job.next_fire_at_ms = None;
        } else if recompute_next && job.next_fire_at_ms.is_none() {
            job.next_fire_at_ms = match &job.trigger {
                TriggerSpec::At { at_ms } => Some(*at_ms),
                TriggerSpec::Signal {
                    one_shot: true,
                    timeout_at_ms,
                    ..
                } => *timeout_at_ms,
                _ => compute_next_fire_ms(&job.trigger, now, None)?.map(|(ms, _)| ms),
            };
        }

        job.updated_at_ms = now;
        let mut updated = self.store.update_job(job).await?;
        drop(guard);

        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
        self.emit_job_changed(event_action, &updated, None).await;
        decorate_job_times(&mut updated, &tz, now);

        Ok(JobUpdateResponse { job: updated })
    }

    /// `scheduler.job.cancel`
    pub(crate) async fn cancel_job(
        &self,
        actor: &Actor,
        req: &JobCancelRequest,
    ) -> Result<JobCancelResponse> {
        let now = now_ms();
        let guard = self.dispatch_lock.lock().await;
        let mut job = self
            .resolve_job_for_actor(
                actor,
                req.job_id.as_deref(),
                req.key.as_deref(),
                req.owner_scope.as_deref(),
                true,
            )
            .await?;

        if let Some(ref managed) = job.managed_by {
            let msg = if matches!(actor, Actor::Control { .. }) {
                format!(
                    "job '{}' is managed by '{managed}'; disable it via 'om scheduler heartbeat disable' or 'om ext config scheduler set heartbeat_enabled=false'",
                    job.id
                )
            } else {
                format!(
                    "job '{}' is operator-managed ('{managed}') and cannot be cancelled by agent tools; ask the operator to disable it in scheduler configuration",
                    job.id
                )
            };
            return Err(SchedulerError::Unauthorized(msg));
        }

        job.status = JobStatus::Cancelled;
        job.next_fire_at_ms = None;
        job.pending_coalesce = false;
        job.pending_delivery = None;
        job.updated_at_ms = now;
        let updated = self.store.update_job(job).await?;
        drop(guard);

        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();
        self.emit_job_changed("cancelled", &updated, None).await;

        Ok(JobCancelResponse {
            job_id: updated.id,
            key: updated.key,
            status: updated.status,
        })
    }

    /// `scheduler.job.cancel_batch`
    pub(crate) async fn cancel_jobs_batch(
        &self,
        actor: &Actor,
        req: &JobCancelBatchRequest,
    ) -> Result<JobCancelBatchResponse> {
        let caller_scope = actor_owner_scope(actor);
        let effective_scope = if is_admin_actor(actor) {
            req.owner_scope.clone()
        } else {
            Some(caller_scope)
        };
        if req.bot_id.is_none()
            && req.tag.is_none()
            && req.key_prefix.is_none()
            && effective_scope.is_none()
        {
            return Err(SchedulerError::InvalidArgument(
                "cancel_batch requires at least one filter (bot_id, tag, key_prefix, or owner_scope)"
                    .to_owned(),
            ));
        }

        let filter = BatchCancelFilter {
            bot_id: req.bot_id.clone(),
            tag: req.tag.clone(),
            key_prefix: req.key_prefix.clone(),
            owner_scope: effective_scope,
        };
        let now = now_ms();
        let guard = self.dispatch_lock.lock().await;
        let job_ids = self.store.cancel_jobs_batch(&filter, now).await?;
        drop(guard);

        if !job_ids.is_empty() {
            self.refresh_awareness_cache().await;
            self.wake_notify.notify_one();
            let _ = self
                .omachine
                .signals()
                .emit_simple(
                    SIGNAL_JOB_CHANGED,
                    json!({
                        "action": "cancelled_batch",
                        "cancelled": job_ids.len(),
                        "job_ids": job_ids,
                    }),
                )
                .await;
        }

        Ok(JobCancelBatchResponse {
            cancelled: job_ids.len(),
            job_ids,
        })
    }

    /// `scheduler.job.preview`
    pub(crate) fn preview_job(&self, req: &JobPreviewRequest) -> Result<JobPreviewResponse> {
        let now = now_ms();
        let cfg = self.current_config();
        let (default_tz, default_tz_name) =
            resolve_effective_timezone(cfg.default_timezone.as_deref())?;
        let (normalized, first_next) = normalize_trigger(&req.trigger, now, &cfg)?;
        let target_kind = req.target_kind.as_deref().unwrap_or("foreground").trim();
        let is_foreground = target_kind == "foreground";
        if !is_foreground && req.quiet_policy.is_some() {
            return Err(SchedulerError::InvalidArgument(
                "quiet_policy is only supported for 'foreground' targets".to_owned(),
            ));
        }
        let quiet_policy = if is_foreground {
            Some(req.quiet_policy.unwrap_or(QuietPolicy::Defer))
        } else {
            None
        };
        let count = req
            .count
            .unwrap_or(DEFAULT_PREVIEW_COUNT)
            .clamp(1, MAX_PREVIEW_COUNT);

        let (display_tz, display_tz_name) = match &normalized {
            TriggerSpec::Cron { tz, .. } => (parse_timezone(tz)?, tz.clone()),
            _ => (default_tz.clone(), default_tz_name),
        };
        let upcoming_fires = preview_trigger_fires(
            &normalized,
            first_next,
            is_foreground,
            quiet_policy,
            count,
            now,
            &default_tz,
            &display_tz,
            &cfg,
        )?;
        Ok(JobPreviewResponse {
            valid: true,
            description: describe_trigger(&normalized, &display_tz),
            normalized_trigger: normalized,
            timezone: display_tz_name,
            upcoming_fires,
        })
    }

    /// `scheduler.job.trigger`
    pub(crate) async fn trigger_job(
        &self,
        actor: &Actor,
        req: &JobTriggerRequest,
    ) -> Result<JobTriggerResponse> {
        let now = now_ms();
        let cfg = self.current_config();
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;

        // Allow locating `system:heartbeat` effortlessly by key even without explicit `owner_scope`.
        let scope_override = if req.owner_scope.is_none()
            && req.key.as_deref() == Some(HEARTBEAT_JOB_KEY)
            && is_admin_actor(actor)
        {
            Some(OWNER_SCOPE_SYSTEM)
        } else {
            req.owner_scope.as_deref()
        };

        let guard = self.dispatch_lock.lock().await;
        let job = self
            .resolve_job_for_actor(
                actor,
                req.job_id.as_deref(),
                req.key.as_deref(),
                scope_override,
                true,
            )
            .await?;

        let quiet_active = if cfg.quiet_hours_enabled {
            QuietWindow::from_hh_mm(&cfg.quiet_hours_start, &cfg.quiet_hours_end)
                .is_ok_and(|w| is_in_quiet_hours(now, &tz, w))
        } else {
            false
        };

        let rendered_payload = match &job.target {
            TargetSpec::Foreground { .. } => {
                self.render_foreground_message(
                    &job,
                    &cfg,
                    &tz,
                    &tz_name,
                    now,
                    now,
                    FiredReason::ManualTrigger,
                    quiet_active && !req.bypass_quiet,
                    None,
                )
                .await
            }
            TargetSpec::Bot { .. } | TargetSpec::EphemeralBot { .. } => render_bot_message(
                &job,
                &tz,
                now,
                now,
                FiredReason::ManualTrigger,
                None,
                &self.own_source_id,
            ),
            TargetSpec::Signal { slug, data } => {
                let preview = json!({
                    "signal": format!("{SIGNAL_TICK_PREFIX}{slug}"),
                    "job_id": job.id,
                    "key": job.key,
                    "title": job.title,
                    "data": data,
                });
                serde_json::to_string_pretty(&preview).unwrap_or_default()
            }
        };

        if req.dry_run {
            return Ok(JobTriggerResponse {
                job_id: job.id,
                dry_run: true,
                run: None,
                rendered_payload,
            });
        }

        let job_id = job.id.clone();
        let idem_key = format!("sched:{job_id}:manual:{}", next_run_id());
        let run = self
            .execute_job_locked(
                job,
                now,
                now,
                FiredReason::ManualTrigger,
                idem_key,
                req.bypass_quiet,
                None,
                None,
            )
            .await?;
        drop(guard);
        self.refresh_awareness_cache().await;
        self.wake_notify.notify_one();

        Ok(JobTriggerResponse {
            job_id,
            dry_run: false,
            run: Some(run),
            rendered_payload,
        })
    }

    /// `scheduler.run.list`
    pub(crate) async fn list_runs(
        &self,
        actor: &Actor,
        req: &RunListRequest,
    ) -> Result<RunListResponse> {
        if !is_admin_actor(actor) {
            let scope = actor_owner_scope(actor);
            if let Some(ref job_id) = req.job_id {
                let Some(job) = self.store.get_job(job_id).await? else {
                    return Err(SchedulerError::NotFound(format!(
                        "job '{job_id}' not found"
                    )));
                };
                if job.owner_scope != scope {
                    return Err(SchedulerError::Unauthorized(format!(
                        "caller '{scope}' cannot read runs for job '{job_id}'"
                    )));
                }
            } else {
                return Err(SchedulerError::Unauthorized(
                    "non-admin callers must specify 'job_id' inside their own owner_scope"
                        .to_owned(),
                ));
            }
        }
        let page = self.store.list_runs(req).await?;
        Ok(RunListResponse {
            runs: page.runs,
            has_more: page.has_more,
            next_cursor: page.next_cursor,
        })
    }

    /// `scheduler.run.get`
    pub(crate) async fn get_run(
        &self,
        actor: &Actor,
        req: &RunGetRequest,
    ) -> Result<RunGetResponse> {
        let run =
            self.store.get_run(&req.run_id).await?.ok_or_else(|| {
                SchedulerError::NotFound(format!("run '{}' not found", req.run_id))
            })?;
        if !is_admin_actor(actor) {
            let scope = actor_owner_scope(actor);
            let job = self.store.get_job(&run.job_id).await?;
            if job.as_ref().is_none_or(|j| j.owner_scope != scope) {
                return Err(SchedulerError::Unauthorized(format!(
                    "caller '{scope}' cannot inspect run '{}'",
                    req.run_id
                )));
            }
        }
        Ok(RunGetResponse { run })
    }

    /// `scheduler.export`
    pub(crate) async fn export(
        &self,
        actor: &Actor,
        req: &SchedulerExportRequest,
    ) -> Result<SchedulerExportResponse> {
        let now = now_ms();
        let cfg = self.current_config();
        let (tz, tz_name) = resolve_effective_timezone(cfg.default_timezone.as_deref())?;

        let mut cursor: Option<String> = None;
        let mut jobs: Vec<JobRecord> = Vec::new();
        loop {
            let list_req = JobListRequest {
                status: if req.include_terminal {
                    JobStatusFilter::All
                } else {
                    JobStatusFilter::ActiveOrPaused
                },
                owner_scope: (!is_admin_actor(actor)).then(|| actor_owner_scope(actor)),
                include_managed: req.include_managed,
                cursor: cursor.clone(),
                limit: Some(100),
                ..JobListRequest::default()
            };
            let page = self.store.list_jobs(&list_req).await?;
            for mut j in page.jobs {
                decorate_job_times(&mut j, &tz, now);
                jobs.push(j);
            }
            if !page.has_more {
                break;
            }
            match page.next_cursor {
                Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
                _ => break,
            }
        }

        let markdown = if req.format == ExportFormat::Markdown {
            Some(render_export_markdown(&jobs, &tz, &tz_name, now))
        } else {
            None
        };

        Ok(SchedulerExportResponse {
            format: req.format,
            timezone: tz_name,
            exported_at_ms: now,
            job_count: jobs.len(),
            jobs,
            markdown,
        })
    }

    // -----------------------------------------------------------------------
    // Helper & Signal Emission Methods
    // -----------------------------------------------------------------------

    async fn resolve_job_for_actor(
        &self,
        actor: &Actor,
        job_id: Option<&str>,
        key: Option<&str>,
        owner_scope_override: Option<&str>,
        for_mutation: bool,
    ) -> Result<JobRecord> {
        let caller_scope = actor_owner_scope(actor);
        let admin = is_admin_actor(actor);

        let job = match (job_id, key) {
            (Some(id), _) => self
                .store
                .get_job(id)
                .await?
                .ok_or_else(|| SchedulerError::NotFound(format!("job '{id}' not found")))?,
            (None, Some(k)) => {
                let lookup_scope = if admin {
                    owner_scope_override.unwrap_or(&caller_scope)
                } else {
                    &caller_scope
                };
                // Convenience: admins looking up `system:heartbeat` by key without explicit scope.
                let found = self.store.get_live_job_by_key(lookup_scope, k).await?;
                match found {
                    Some(j) => j,
                    None if admin && owner_scope_override.is_none() && k == HEARTBEAT_JOB_KEY => {
                        self.store
                            .get_live_job_by_key(OWNER_SCOPE_SYSTEM, k)
                            .await?
                            .ok_or_else(|| {
                                SchedulerError::NotFound(format!(
                                    "no active/paused job with key '{k}'"
                                ))
                            })?
                    }
                    None => {
                        return Err(SchedulerError::NotFound(format!(
                            "no active/paused job with key '{k}' in scope '{lookup_scope}'"
                        )));
                    }
                }
            }
            (None, None) => {
                return Err(SchedulerError::InvalidArgument(
                    "specify either 'job_id' or 'key'".to_owned(),
                ));
            }
        };

        if !admin && job.owner_scope != caller_scope {
            let verb = if for_mutation { "modify" } else { "inspect" };
            return Err(SchedulerError::Unauthorized(format!(
                "caller '{caller_scope}' cannot {verb} job '{}' owned by '{}'",
                job.id, job.owner_scope
            )));
        }
        Ok(job)
    }

    async fn emit_job_changed(
        &self,
        action: &str,
        job: &JobRecord,
        parent_signal_id: Option<&str>,
    ) {
        let payload = json!({
            "action": action,
            "job_id": job.id,
            "key": job.key,
            "owner_scope": job.owner_scope,
            "title": job.title,
            "status": job.status,
            "pause_reason": job.pause_reason,
            "target_kind": job.target.kind_str(),
            "next_fire_at_ms": job.next_fire_at_ms,
        });
        let mut req = SignalEmitRequest::new(SIGNAL_JOB_CHANGED, payload);
        if let Some(pid) = parent_signal_id {
            req = req.with_parent_signal_id(pid);
        }
        if let Err(err) = self.omachine.signals().emit(&req).await {
            debug!(error = %err, "non-fatal: failed to emit scheduler.job.changed");
        }
    }

    async fn emit_run_fired(&self, job: &JobRecord, run: &JobRunRecord) {
        let payload = json!({
            "job_id": job.id,
            "key": job.key,
            "title": job.title,
            "run_id": run.run_id,
            "target_kind": job.target.kind_str(),
            "fired_reason": run.fired_reason,
            "fired_at_ms": run.fired_at_ms,
            "next_fire_at_ms": job.next_fire_at_ms,
        });
        if let Err(err) = self
            .omachine
            .signals()
            .emit_simple(SIGNAL_RUN_FIRED, payload)
            .await
        {
            debug!(error = %err, "non-fatal: failed to emit scheduler.run.fired");
        }
    }

    async fn emit_run_skipped(&self, job: &JobRecord, run: &JobRunRecord, reason: &str) {
        let payload = json!({
            "job_id": job.id,
            "key": job.key,
            "title": job.title,
            "run_id": run.run_id,
            "outcome": run.outcome,
            "reason": reason,
            "next_fire_at_ms": job.next_fire_at_ms,
        });
        if let Err(err) = self
            .omachine
            .signals()
            .emit_simple(SIGNAL_RUN_SKIPPED, payload)
            .await
        {
            debug!(error = %err, "non-fatal: failed to emit scheduler.run.skipped");
        }
    }

    async fn emit_run_failed(&self, job: &JobRecord, run: &JobRunRecord, circuit_opened: bool) {
        let payload = json!({
            "job_id": job.id,
            "key": job.key,
            "title": job.title,
            "run_id": run.run_id,
            "consecutive_failures": job.consecutive_failures,
            "circuit_opened": circuit_opened,
            "error": run.error_message,
            "next_fire_at_ms": job.next_fire_at_ms,
        });
        if let Err(err) = self
            .omachine
            .signals()
            .emit_simple(SIGNAL_RUN_FAILED, payload)
            .await
        {
            debug!(error = %err, "non-fatal: failed to emit scheduler.run.failed");
        }
    }
}

// ---------------------------------------------------------------------------
// Pure Helpers
// ---------------------------------------------------------------------------

fn render_bot_message(
    job: &JobRecord,
    tz: &TimeZone,
    scheduled_for_ms: i64,
    fired_at_ms: i64,
    reason: FiredReason,
    signal_summary: Option<&Value>,
    own_source_id: &SourceId,
) -> String {
    let prompt = match &job.target {
        TargetSpec::Bot { prompt, .. } | TargetSpec::EphemeralBot { prompt, .. } => prompt.as_str(),
        _ => "",
    };
    let mut out = String::with_capacity(prompt.len() + 384);
    out.push_str("[Scheduler Wakeup — Automated Timer]\n");
    let _ = writeln!(out, "job_id: {}", job.id);
    if let Some(ref key) = job.key {
        let _ = writeln!(out, "key: {key}");
    }
    let _ = writeln!(out, "title: {}", job.title);
    if reason == FiredReason::SignalMatched
        && let Some(sig) = signal_summary
    {
        let name = sig.get("name").and_then(Value::as_str).unwrap_or("unknown");
        let id = sig.get("id").and_then(Value::as_str).unwrap_or("unknown");
        let _ = writeln!(out, "fired_reason: signal_matched {name} ({id})");
    } else {
        let _ = writeln!(out, "fired_reason: {reason}");
    }
    let _ = writeln!(
        out,
        "scheduled_at: {}",
        format_rfc3339_in_tz(scheduled_for_ms, tz)
    );
    let _ = writeln!(out, "fired_at: {}", format_rfc3339_in_tz(fired_at_ms, tz));
    let _ = writeln!(
        out,
        "note: [source: {own_source_id}] is a stateless alarm and does NOT read or forward your final reply. Use {KERNEL_CAPABILITY_TALK}(to: \"foreground\", text: \"...\") whenever you need to report findings or completion."
    );
    if let Some(sig) = signal_summary {
        out.push_str("<trigger_signal_payload>\n");
        out.push_str(&truncate_json_for_prompt(
            sig,
            MAX_TRIGGER_SIGNAL_PAYLOAD_BYTES,
        ));
        out.push_str("\n</trigger_signal_payload>\n");
    }
    out.push_str("<scheduled_task>\n");
    out.push_str(prompt);
    out.push_str("\n</scheduled_task>");
    out
}

fn has_external_non_scheduler_input(parts: &[Part], own_source_id: &SourceId) -> bool {
    if parts.is_empty() {
        return false;
    }
    let own_prefix = format!("[source: {own_source_id} ");
    let own_exact = format!("[source: {own_source_id}]");
    parts.iter().any(|p| match p {
        Part::Text { text } => {
            let trimmed = text.trim_start();
            let is_own_source = trimmed.starts_with(&own_prefix)
                || trimmed.starts_with(&own_exact)
                || trimmed.starts_with("[Scheduler Trigger Fired]")
                || trimmed.starts_with("[Scheduler Wakeup");
            !is_own_source
        }
        _ => true,
    })
}

fn build_signal_summary(custom: &CustomSignal) -> Value {
    json!({
        "id": custom.id,
        "name": custom.name,
        "ts_ms": custom.ts_ms,
        "hop": custom.hop,
        "payload": custom.payload,
    })
}

fn truncate_json_for_prompt(val: &Value, max_bytes: usize) -> String {
    let mut encoded = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_owned());
    if encoded.len() <= max_bytes {
        return encoded;
    }
    let suffix = "\n... (truncated)";
    let keep = max_bytes.saturating_sub(suffix.len());
    let mut end = keep.min(encoded.len());
    while end > 0 && !encoded.is_char_boundary(end) {
        end -= 1;
    }
    encoded.truncate(end);
    encoded.push_str(suffix);
    encoded
}

fn decorate_job_times(job: &mut JobRecord, tz: &TimeZone, now: i64) {
    if let Some(next_ms) = job.next_fire_at_ms {
        job.next_fire_at = Some(format_rfc3339_in_tz(next_ms, tz));
        job.next_fire_in_secs = Some((next_ms - now) / 1_000);
    } else {
        job.next_fire_at = None;
        job.next_fire_in_secs = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn preview_trigger_fires(
    trigger: &TriggerSpec,
    initial_next: Option<i64>,
    is_foreground: bool,
    quiet_policy: Option<QuietPolicy>,
    count: usize,
    now: i64,
    quiet_tz: &TimeZone,
    display_tz: &TimeZone,
    cfg: &SchedulerRuntimeConfig,
) -> Result<Vec<PreviewFire>> {
    let mut out = Vec::new();
    match trigger {
        TriggerSpec::At { at_ms } => {
            let ms = initial_next.unwrap_or(*at_ms);
            let (eff, deferred) = if is_foreground {
                apply_quiet_deferral(ms, quiet_tz, cfg, quiet_policy)
            } else {
                (ms, false)
            };
            out.push(PreviewFire {
                scheduled_at_ms: ms,
                scheduled_at: format_rfc3339_in_tz(ms, display_tz),
                effective_at_ms: eff,
                effective_at: format_rfc3339_in_tz(eff, display_tz),
                quiet_deferred: deferred,
                dst_note: None,
            });
        }
        TriggerSpec::Signal {
            one_shot: true,
            timeout_at_ms: Some(ms),
            ..
        } => {
            let (eff, deferred) = if is_foreground {
                apply_quiet_deferral(*ms, quiet_tz, cfg, quiet_policy)
            } else {
                (*ms, false)
            };
            out.push(PreviewFire {
                scheduled_at_ms: *ms,
                scheduled_at: format_rfc3339_in_tz(*ms, display_tz),
                effective_at_ms: eff,
                effective_at: format_rfc3339_in_tz(eff, display_tz),
                quiet_deferred: deferred,
                dst_note: None,
            });
        }
        TriggerSpec::Idle { .. } | TriggerSpec::Signal { .. } => {}
        TriggerSpec::Cron { .. } | TriggerSpec::Every { .. } => {
            let mut cursor = now;
            if let Some(first_ms) = initial_next
                && first_ms >= now
                && out.len() < count
            {
                let (eff, deferred) = if is_foreground {
                    apply_quiet_deferral(first_ms, quiet_tz, cfg, quiet_policy)
                } else {
                    (first_ms, false)
                };
                out.push(PreviewFire {
                    scheduled_at_ms: first_ms,
                    scheduled_at: format_rfc3339_in_tz(first_ms, display_tz),
                    effective_at_ms: eff,
                    effective_at: format_rfc3339_in_tz(eff, display_tz),
                    quiet_deferred: deferred,
                    dst_note: None,
                });
                cursor = eff.max(first_ms);
            }
            while out.len() < count {
                let Some((ms, dst_note)) = compute_next_fire_ms(trigger, cursor, None)? else {
                    break;
                };
                let (eff, deferred) = if is_foreground {
                    apply_quiet_deferral(ms, quiet_tz, cfg, quiet_policy)
                } else {
                    (ms, false)
                };
                out.push(PreviewFire {
                    scheduled_at_ms: ms,
                    scheduled_at: format_rfc3339_in_tz(ms, display_tz),
                    effective_at_ms: eff,
                    effective_at: format_rfc3339_in_tz(eff, display_tz),
                    quiet_deferred: deferred,
                    dst_note,
                });
                cursor = eff.max(ms);
            }
        }
    }
    Ok(out)
}

fn expand_job_occurrences(
    job: &JobRecord,
    from_ms: i64,
    to_ms: i64,
    remaining_runs: Option<usize>,
    max_per_job: usize,
    tz: &TimeZone,
    cfg: &SchedulerRuntimeConfig,
) -> Result<Vec<(i64, i64, bool)>> {
    let cap = remaining_runs.map_or(max_per_job, |r| r.min(max_per_job));
    if cap == 0 {
        return Ok(Vec::new());
    }
    let is_foreground = matches!(job.target, TargetSpec::Foreground { .. });
    let eval_defer = |ms: i64| -> (i64, i64, bool) {
        if is_foreground {
            let (eff, deferred) = apply_quiet_deferral(ms, tz, cfg, job.quiet_policy);
            (ms, eff, deferred)
        } else {
            (ms, ms, false)
        }
    };

    let mut out: Vec<(i64, i64, bool)> = Vec::new();
    match &job.trigger {
        TriggerSpec::At { at_ms } => {
            let ms = job.next_fire_at_ms.unwrap_or(*at_ms);
            if ms >= from_ms && ms < to_ms {
                out.push(eval_defer(ms));
            }
        }
        TriggerSpec::Signal {
            one_shot: true,
            timeout_at_ms: Some(ms),
            ..
        } => {
            if *ms >= from_ms && *ms < to_ms {
                out.push(eval_defer(*ms));
            }
        }
        TriggerSpec::Idle { .. } | TriggerSpec::Signal { .. } => {
            if let Some(ms) = job.next_fire_at_ms
                && ms >= from_ms
                && ms < to_ms
            {
                out.push(eval_defer(ms));
            }
        }
        TriggerSpec::Cron { .. } | TriggerSpec::Every { .. } => {
            let mut cursor = from_ms.saturating_sub(1);
            // Honor explicit persisted `next_fire_at_ms` as the earliest bound if in the future.
            if let Some(persisted) = job.next_fire_at_ms
                && persisted >= from_ms
                && persisted < to_ms
            {
                let triple = eval_defer(persisted);
                out.push(triple);
                cursor = triple.1.max(persisted);
            }
            while out.len() < cap {
                let Some((next_ms, _)) = compute_next_fire_ms(&job.trigger, cursor, None)? else {
                    break;
                };
                if next_ms >= to_ms {
                    break;
                }
                let triple = eval_defer(next_ms);
                if next_ms >= from_ms && out.last().map(|x| x.1) != Some(triple.1) {
                    out.push(triple);
                }
                let advanced = triple.1.max(next_ms);
                if advanced <= cursor {
                    break;
                }
                cursor = advanced;
            }
        }
    }
    Ok(out)
}

fn render_export_markdown(
    jobs: &[JobRecord],
    tz: &TimeZone,
    tz_name: &str,
    exported_at_ms: i64,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# O-Machine Scheduled Jobs\n");
    let _ = writeln!(
        out,
        "- Exported at: {}",
        format_human_local(exported_at_ms, tz, tz_name)
    );
    let _ = writeln!(out, "- Timezone: `{tz_name}`");
    let _ = writeln!(out, "- Jobs: {}\n", jobs.len());
    if jobs.is_empty() {
        out.push_str("_No scheduled jobs._\n");
        return out;
    }
    out.push_str("| ID | Key | Status | Target | Trigger | Next Fire | Title |\n");
    out.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");
    for job in jobs {
        let key = job.key.as_deref().unwrap_or("-");
        let next = job.next_fire_at.as_deref().unwrap_or("-");
        let trig = describe_trigger(&job.trigger, tz).replace('|', "\\|");
        let title = job.title.replace('|', "\\|");
        let _ = writeln!(
            out,
            "| `{}` | `{key}` | {} | {} | {trig} | `{next}` | {title} |",
            job.id,
            job.status,
            job.target.kind_str()
        );
    }
    out
}

fn capture_pending_delivery(
    trigger: &TriggerSpec,
    reason: FiredReason,
    signal_summary: Option<&Value>,
    parent_signal_id: Option<&str>,
) -> Option<PendingDeliveryContext> {
    if matches!(trigger, TriggerSpec::Signal { .. })
        && (reason == FiredReason::SignalMatched
            || signal_summary.is_some()
            || parent_signal_id.is_some())
    {
        Some(PendingDeliveryContext {
            fired_reason: reason,
            signal_summary: signal_summary.cloned(),
            parent_signal_id: parent_signal_id.map(str::to_owned),
        })
    } else {
        None
    }
}

fn resolve_pending_or_timer_fire(
    job: &JobRecord,
    scheduled_ms: i64,
) -> (FiredReason, String, Option<Value>, Option<String>) {
    if let Some(ref pending) = job.pending_delivery {
        let idem_key = pending
            .signal_summary
            .as_ref()
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .or(pending.parent_signal_id.as_deref())
            .filter(|_| pending.fired_reason == FiredReason::SignalMatched)
            .map_or_else(
                || format!("sched:{}:{scheduled_ms}", job.id),
                |sig_id| format!("sched:{}:sig:{sig_id}", job.id),
            );
        (
            pending.fired_reason,
            idem_key,
            pending.signal_summary.clone(),
            pending.parent_signal_id.clone(),
        )
    } else {
        (
            infer_timer_fired_reason(&job.trigger),
            format!("sched:{}:{scheduled_ms}", job.id),
            None,
            None,
        )
    }
}

fn resolve_pending_or_coalesced_fire(
    job: &JobRecord,
    now: i64,
) -> (FiredReason, String, Option<Value>, Option<String>) {
    if let Some(ref pending) = job.pending_delivery {
        let idem_key = pending
            .signal_summary
            .as_ref()
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .or(pending.parent_signal_id.as_deref())
            .filter(|_| pending.fired_reason == FiredReason::SignalMatched)
            .map_or_else(
                || format!("sched:{}:coalesce:{now}", job.id),
                |sig_id| format!("sched:{}:sig:{sig_id}", job.id),
            );
        (
            pending.fired_reason,
            idem_key,
            pending.signal_summary.clone(),
            pending.parent_signal_id.clone(),
        )
    } else {
        (
            FiredReason::CoalescedReady,
            format!("sched:{}:coalesce:{now}", job.id),
            None,
            None,
        )
    }
}

fn infer_timer_fired_reason(trigger: &TriggerSpec) -> FiredReason {
    match trigger {
        TriggerSpec::Idle { .. } => FiredReason::IdleElapsed,
        TriggerSpec::Signal { .. } => FiredReason::SignalTimeout,
        TriggerSpec::At { .. } | TriggerSpec::Cron { .. } | TriggerSpec::Every { .. } => {
            FiredReason::TimerElapsed
        }
    }
}

fn actor_label(actor: &Actor) -> String {
    match actor {
        Actor::Foreground => "foreground".to_owned(),
        Actor::Bot { id, .. } => format!("bot:{id}"),
        Actor::Control { source_id, .. } => format!("control:{source_id}"),
        Actor::Extension { id } => format!("ext:{id}"),
    }
}

fn next_job_id() -> String {
    let raw: u64 = rand::rng().random::<u64>() & 0xffff_ffff_ffff;
    format!("job_{raw:012x}")
}

fn next_run_id() -> String {
    let raw: u64 = rand::rng().random::<u64>() & 0xffff_ffff_ffff;
    format!("run_{raw:012x}")
}

fn secs_to_ms(secs: u64) -> i64 {
    i64::try_from(secs)
        .unwrap_or(i64::MAX / 1_000)
        .saturating_mul(1_000)
}

fn elapsed_ms(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
