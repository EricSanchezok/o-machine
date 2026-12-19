// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, width-injectable terminal presentation formatters for `om-scheduler`, built exclusively on
//! [`host::theme`] for visual parity with O-Machine's core `om` and `om-memory` CLIs.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, error_badge, muted, render_header, render_kv_table_for_width,
    render_table_for_width, success_badge, truncate_single_line, warning_badge,
};

use crate::contract::{
    CalendarResponse, HeartbeatStatusView, JobCancelBatchResponse, JobCancelResponse,
    JobCreateResponse, JobGetResponse, JobListResponse, JobPreviewResponse, JobRecord,
    JobRunRecord, JobStatus, JobTriggerResponse, JobUpdateResponse, RunGetResponse,
    RunListResponse, RunOutcome, SchedulerStatsReport, SchedulerStatusReport, TargetSpec,
    TriggerSpec, format_relative_secs, is_utc_timezone,
};

/// Formats a byte count into concise IEC units (`512 B`, `12.4 KiB`, `1.28 MiB`).
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let val = bytes as f64;
    if val >= MIB {
        format!("{:.2} MiB", val / MIB)
    } else if val >= KIB {
        format!("{:.1} KiB", val / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a concise trigger summary without needing `jiff` on the client side.
#[must_use]
pub fn format_trigger_brief(trigger: &TriggerSpec) -> String {
    match trigger {
        TriggerSpec::At { .. } => "at (one-shot)".to_owned(),
        TriggerSpec::Cron { expr, tz } => format!("cron '{expr}' ({tz})"),
        TriggerSpec::Every {
            interval_secs,
            jitter_secs,
        } => match jitter_secs {
            Some(j) if *j > 0 => format!("every {interval_secs}s (±{j}s)"),
            _ => format!("every {interval_secs}s"),
        },
        TriggerSpec::Idle {
            idle_secs,
            cooldown_secs,
        } => format!("idle {idle_secs}s (cd {cooldown_secs}s)"),
        TriggerSpec::Signal {
            pattern,
            one_shot,
            timeout_at_ms,
            ..
        } => {
            if *one_shot {
                if timeout_at_ms.is_some() {
                    format!("signal '{pattern}' (race)")
                } else {
                    format!("signal '{pattern}' (once)")
                }
            } else {
                format!("signal '{pattern}' (watch)")
            }
        }
    }
}

/// Formats a concise target descriptor for table rows.
#[must_use]
pub fn format_target_brief(target: &TargetSpec) -> String {
    match target {
        TargetSpec::Foreground { .. } => "foreground".to_owned(),
        TargetSpec::Bot { bot_id, .. } => format!("bot:{bot_id}"),
        TargetSpec::EphemeralBot { name, .. } => format!("ephemeral:{name}"),
        TargetSpec::Signal { slug, .. } => format!("signal:tick.{slug}"),
    }
}

/// Renders `om scheduler status`.
#[must_use]
pub fn render_status(
    report: &SchedulerStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let quiet_text = if !report.quiet_hours_enabled {
        "disabled".to_owned()
    } else if report.quiet_hours_active {
        let next = report
            .quiet_hours_next_change
            .as_deref()
            .unwrap_or("unknown");
        format!("ACTIVE ({}) · ends {next}", report.quiet_hours_window)
    } else {
        let next = report
            .quiet_hours_next_change
            .as_deref()
            .unwrap_or("unknown");
        format!("inactive ({}) · starts {next}", report.quiet_hours_window)
    };

    let hb_text = if report.heartbeat.enabled {
        let next = report.heartbeat.next_fire_at.as_deref().unwrap_or("-");
        let last = report
            .heartbeat
            .last_outcome
            .map_or_else(|| "no runs yet".to_owned(), |o| format!("last={o}"));
        format!(
            "enabled · cron '{}' · next {next} · skip_idle={}d · {last}",
            report.heartbeat.cron, report.heartbeat.skip_if_idle_days
        )
    } else {
        "disabled".to_owned()
    };

    let next_job_text = report.next_job.as_ref().map_or_else(
        || "none".to_owned(),
        |nj| {
            format!(
                "{} ({}) · {} · {}",
                nj.next_fire_at,
                format_relative_secs(nj.next_fire_in_secs),
                nj.target_kind,
                truncate_single_line(&nj.title, 48)
            )
        },
    );

    let counts = &report.counts;
    let counts_text = format!(
        "{} active · {} paused ({} circuit_open) · {} signal_watches · {} completed · {} cancelled",
        counts.active,
        counts.paused,
        counts.circuit_open,
        counts.signal_watches,
        counts.completed,
        counts.cancelled
    );

    let unconfigured_utc = !report.timezone_configured && is_utc_timezone(&report.timezone);
    let timezone_text = if unconfigured_utc {
        format!("{} (unconfigured host fallback)", report.timezone)
    } else {
        report.timezone.clone()
    };

    let rows = vec![
        ("Local Time", report.local_time.clone()),
        ("Timezone", timezone_text),
        ("Quiet Hours", quiet_text),
        ("Heartbeat", hb_text),
        ("Jobs", counts_text),
        ("Next Fire", next_job_text),
        (
            "Storage",
            format!(
                "sqlite v{} · {} · config rev {}",
                report.schema_version,
                format_bytes(report.db_size_bytes),
                report.config_revision
            ),
        ),
    ];

    let mut out = render_header(&format!("Scheduler · {}", report.timezone), mode);
    out.push('\n');
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));
    if unconfigured_utc {
        out.push('\n');
        out.push_str(&warning_badge("timezone", mode));
        let _ = write!(
            out,
            " default_timezone is unset and fell back to {}; set your local IANA timezone with `om ext config scheduler set default_timezone=<IANA>` (for example Asia/Shanghai or America/New_York)",
            report.timezone
        );
    }
    out
}

/// Renders `om scheduler stats`.
#[must_use]
pub fn render_stats(
    report: &SchedulerStatsReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let o = &report.by_outcome;
    let mut target_parts: Vec<String> = report
        .active_by_target
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    target_parts.sort();
    let mut trigger_parts: Vec<String> = report
        .active_by_trigger
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    trigger_parts.sort();

    let rows = vec![
        ("Window", report.window.clone()),
        ("Total Runs", report.total_runs.to_string()),
        (
            "Outcomes",
            format!(
                "{} dispatched · {} failed · {} deferred_quiet · {} skipped_overlap · {} skipped_misfire · {} skipped_idle",
                o.dispatched,
                o.failed,
                o.deferred_quiet,
                o.skipped_overlap,
                o.skipped_misfire,
                o.skipped_idle_inactive
            ),
        ),
        (
            "Active By Target",
            if target_parts.is_empty() {
                "none".to_owned()
            } else {
                target_parts.join(" · ")
            },
        ),
        (
            "Active By Trigger",
            if trigger_parts.is_empty() {
                "none".to_owned()
            } else {
                trigger_parts.join(" · ")
            },
        ),
        ("Circuit Open Jobs", report.circuit_open_jobs.to_string()),
    ];

    let mut out = render_header(&format!("Scheduler Stats · {}", report.window), mode);
    out.push('\n');
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));
    out
}

/// Renders `om scheduler calendar`.
#[must_use]
pub fn render_calendar(resp: &CalendarResponse, mode: ColorMode, max_width: Option<u16>) -> String {
    let mut out = render_header(
        &format!(
            "Schedule Calendar · {} occurrences · {}",
            resp.occurrences.len(),
            resp.timezone
        ),
        mode,
    );
    out.push('\n');
    if resp.occurrences.is_empty() {
        out.push_str(&muted("No scheduled occurrences in this window.", mode));
        return out;
    }

    let headers = [
        "Effective Time",
        "Target",
        "Priority",
        "Job",
        "Title",
        "Note",
    ];
    let rows: Vec<Vec<String>> = resp
        .occurrences
        .iter()
        .map(|occ| {
            let job_label = occ
                .key
                .as_deref()
                .map_or_else(|| occ.job_id.clone(), |k| format!("{} [{k}]", occ.job_id));
            let note = if occ.quiet_deferred {
                format!("quiet-deferred from {}", occ.scheduled_at)
            } else if occ.managed_by.is_some() {
                "managed".to_owned()
            } else {
                String::new()
            };
            vec![
                occ.effective_at.clone(),
                occ.target_kind.clone(),
                format!("{:?}", occ.priority).to_ascii_lowercase(),
                job_label,
                truncate_single_line(&occ.title, 44),
                note,
            ]
        })
        .collect();
    out.push_str(&render_table_for_width(
        &headers,
        &rows,
        &[0, 1, 2],
        mode,
        max_width,
    ));
    if resp.truncated {
        out.push('\n');
        out.push_str(&muted(
            "Output truncated; raise --limit to show more occurrences.",
            mode,
        ));
    }
    out
}

/// Renders `om scheduler list`.
#[must_use]
pub fn render_job_list(resp: &JobListResponse, mode: ColorMode, max_width: Option<u16>) -> String {
    let mut out = render_header(
        &format!(
            "Scheduled Jobs · {} shown · {}",
            resp.jobs.len(),
            resp.timezone
        ),
        mode,
    );
    out.push('\n');
    if resp.jobs.is_empty() {
        out.push_str(&muted("No matching scheduled jobs.", mode));
        return out;
    }

    let headers = [
        "ID",
        "Key",
        "Status",
        "Target",
        "Next Fire",
        "Runs",
        "Title",
    ];
    let rows: Vec<Vec<String>> = resp
        .jobs
        .iter()
        .map(|job| {
            let status_cell = match (&job.status, job.pause_reason.as_deref()) {
                (JobStatus::Paused, Some(reason)) => format!("paused({reason})"),
                (st, _) => st.to_string(),
            };
            let next_cell = match (job.next_fire_at.as_deref(), job.next_fire_in_secs) {
                (Some(ts), Some(secs)) => format!("{ts} ({})", format_relative_secs(secs)),
                (Some(ts), None) => ts.to_owned(),
                (None, _) if job.pending_coalesce => "pending (when idle)".to_owned(),
                (None, _) => format_trigger_brief(&job.trigger),
            };
            vec![
                job.id.clone(),
                job.key.clone().unwrap_or_else(|| "-".to_owned()),
                status_cell,
                format_target_brief(&job.target),
                truncate_single_line(&next_cell, 38),
                job.run_count.to_string(),
                truncate_single_line(&job.title, 36),
            ]
        })
        .collect();
    out.push_str(&render_table_for_width(
        &headers,
        &rows,
        &[0, 1, 2],
        mode,
        max_width,
    ));
    if resp.has_more
        && let Some(ref cursor) = resp.next_cursor
    {
        out.push('\n');
        out.push_str(&muted(
            &format!("More jobs available — pass --cursor {cursor}"),
            mode,
        ));
    }
    out
}

/// Renders `om scheduler inspect`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_job_inspect(
    resp: &JobGetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let job = &resp.job;
    let status_badge = match job.status {
        JobStatus::Active => success_badge("active", mode),
        JobStatus::Paused => warning_badge(
            &job.pause_reason
                .as_deref()
                .map_or_else(|| "paused".to_owned(), |r| format!("paused:{r}")),
            mode,
        ),
        JobStatus::Completed => muted("completed", mode),
        JobStatus::Cancelled => error_badge("cancelled", mode),
    };

    let mut rows = vec![
        ("Job ID", job.id.clone()),
        ("Title", job.title.clone()),
        (
            "Owner Scope",
            format!("{} (by {})", job.owner_scope, job.created_by_actor),
        ),
        ("Key", job.key.clone().unwrap_or_else(|| "-".to_owned())),
        (
            "Managed By",
            job.managed_by.clone().unwrap_or_else(|| "-".to_owned()),
        ),
        ("Trigger", format_trigger_brief(&job.trigger)),
        ("Target", format_target_brief(&job.target)),
        (
            "Policies",
            format!(
                "priority={:?} · quiet={} · overlap={} · misfire={}",
                job.priority,
                job.quiet_policy
                    .map_or_else(|| "n/a".to_owned(), |q| q.to_string()),
                job.overlap_policy,
                job.misfire_policy
            ),
        ),
        (
            "Next Fire",
            match (job.next_fire_at.as_deref(), job.next_fire_in_secs) {
                (Some(ts), Some(s)) => format!("{ts} ({})", format_relative_secs(s)),
                (Some(ts), None) => ts.to_owned(),
                (None, _) if job.pending_coalesce => "pending (when idle)".to_owned(),
                (None, _) => "-".to_owned(),
            },
        ),
        (
            "Counters",
            format!(
                "{} runs · {} consecutive failures · pending_coalesce={}",
                job.run_count, job.consecutive_failures, job.pending_coalesce
            ),
        ),
    ];
    if !job.tags.is_empty() {
        rows.push(("Tags", job.tags.join(", ")));
    }
    if let Some(ref eph) = job.active_ephemeral_bot_id {
        rows.push(("Active Ephemeral Bot", eph.to_string()));
    }

    let mut out = format!(
        "{}  {status_badge}\n",
        render_header(&format!("Job Detail · {}", job.id), mode)
    );
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));

    match &job.target {
        TargetSpec::Foreground { prompt }
        | TargetSpec::Bot { prompt, .. }
        | TargetSpec::EphemeralBot { prompt, .. } => {
            out.push_str("\n\n");
            out.push_str(&accent("Prompt", mode));
            out.push('\n');
            out.push_str(prompt);
        }
        TargetSpec::Signal { slug, data } => {
            out.push_str("\n\n");
            out.push_str(&accent(
                &format!("Signal Tick (scheduler.tick.{slug})"),
                mode,
            ));
            out.push('\n');
            out.push_str(&serde_json::to_string_pretty(data).unwrap_or_default());
        }
    }

    if !resp.upcoming_fires.is_empty() {
        out.push_str("\n\n");
        out.push_str(&accent("Upcoming Fires", mode));
        out.push('\n');
        let headers = ["Scheduled", "Effective", "Notes"];
        let fire_rows: Vec<Vec<String>> = resp
            .upcoming_fires
            .iter()
            .map(|f| {
                let mut notes = Vec::new();
                if f.quiet_deferred {
                    notes.push("quiet_deferred");
                }
                if let Some(ref d) = f.dst_note {
                    notes.push(d.as_str());
                }
                vec![
                    f.scheduled_at.clone(),
                    f.effective_at.clone(),
                    notes.join(", "),
                ]
            })
            .collect();
        out.push_str(&render_table_for_width(
            &headers,
            &fire_rows,
            &[0, 1],
            mode,
            max_width,
        ));
    }

    if !resp.recent_runs.is_empty() {
        out.push_str("\n\n");
        out.push_str(&accent("Recent Runs", mode));
        out.push('\n');
        out.push_str(&render_runs_table(&resp.recent_runs, mode, max_width));
    }
    out
}

/// Renders `om scheduler add` / `update` / `pause` / `resume`.
#[must_use]
pub fn render_job_mutation(action: &str, job: &JobRecord, mode: ColorMode) -> String {
    let badge = success_badge(action, mode);
    let next = job.next_fire_at.as_deref().map_or_else(
        || {
            if job.pending_coalesce {
                "pending (when idle)".to_owned()
            } else {
                "unscheduled".to_owned()
            }
        },
        str::to_owned,
    );
    let key_part = job
        .key
        .as_deref()
        .map_or_else(String::new, |k| format!(" [key={k}]"));
    format!(
        "{badge} {}{key_part} ({}) — {} · next: {next}",
        job.id,
        job.status,
        truncate_single_line(&job.title, 60)
    )
}

/// Renders `om scheduler add`.
#[must_use]
pub fn render_job_create(resp: &JobCreateResponse, mode: ColorMode) -> String {
    render_job_mutation(&resp.action, &resp.job, mode)
}

/// Renders `om scheduler update` / `pause` / `resume`.
#[must_use]
pub fn render_job_update(label: &str, resp: &JobUpdateResponse, mode: ColorMode) -> String {
    render_job_mutation(label, &resp.job, mode)
}

/// Renders `om scheduler cancel`.
#[must_use]
pub fn render_job_cancel(resp: &JobCancelResponse, mode: ColorMode) -> String {
    let key_part = resp
        .key
        .as_deref()
        .map_or_else(String::new, |k| format!(" [key={k}]"));
    format!(
        "{} {}{key_part} ({})",
        success_badge("cancelled", mode),
        resp.job_id,
        resp.status
    )
}

/// Renders `om scheduler cancel-batch`.
#[must_use]
pub fn render_job_cancel_batch(resp: &JobCancelBatchResponse, mode: ColorMode) -> String {
    if resp.cancelled == 0 {
        return muted("No matching live non-managed jobs cancelled.", mode);
    }
    format!(
        "{} {} job(s): {}",
        success_badge("cancelled", mode),
        resp.cancelled,
        resp.job_ids.join(", ")
    )
}

/// Renders `om scheduler preview`.
#[must_use]
pub fn render_preview(
    resp: &JobPreviewResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(
        &format!("Trigger Preview · {} · {}", resp.description, resp.timezone),
        mode,
    );
    out.push('\n');
    if resp.upcoming_fires.is_empty() {
        out.push_str(&muted(
            "Event-driven trigger (no fixed wall-clock occurrences).",
            mode,
        ));
        return out;
    }
    let headers = ["#", "Scheduled", "Effective", "Notes"];
    let rows: Vec<Vec<String>> = resp
        .upcoming_fires
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            let mut notes = Vec::new();
            if f.quiet_deferred {
                notes.push("quiet_deferred");
            }
            if let Some(ref d) = f.dst_note {
                notes.push(d.as_str());
            }
            vec![
                (idx + 1).to_string(),
                f.scheduled_at.clone(),
                f.effective_at.clone(),
                notes.join(", "),
            ]
        })
        .collect();
    out.push_str(&render_table_for_width(
        &headers,
        &rows,
        &[0, 1, 2],
        mode,
        max_width,
    ));
    out
}

/// Renders `om scheduler trigger`.
#[must_use]
pub fn render_trigger(resp: &JobTriggerResponse, mode: ColorMode) -> String {
    let mut out = String::new();
    if resp.dry_run {
        let _ = writeln!(
            out,
            "{} {} (no dispatch, no state mutation)",
            warning_badge("dry-run", mode),
            resp.job_id
        );
        out.push_str(&resp.rendered_payload);
        return out;
    }
    if let Some(ref run) = resp.run {
        let badge = match run.outcome {
            RunOutcome::Dispatched => success_badge("dispatched", mode),
            RunOutcome::Failed => error_badge("failed", mode),
            other => warning_badge(other.as_str(), mode),
        };
        let _ = write!(
            out,
            "{badge} job={} run={} latency={}ms",
            resp.job_id, run.run_id, run.duration_ms
        );
        if let Some(ref err) = run.error_message {
            let _ = write!(out, " · {err}");
        }
    }
    out
}

/// Renders `om scheduler runs`.
#[must_use]
pub fn render_run_list(resp: &RunListResponse, mode: ColorMode, max_width: Option<u16>) -> String {
    let mut out = render_header(&format!("Scheduler Runs · {} shown", resp.runs.len()), mode);
    out.push('\n');
    if resp.runs.is_empty() {
        out.push_str(&muted("No execution runs recorded.", mode));
        return out;
    }
    out.push_str(&render_runs_table(&resp.runs, mode, max_width));
    if resp.has_more
        && let Some(ref cursor) = resp.next_cursor
    {
        out.push('\n');
        out.push_str(&muted(
            &format!("More runs available — pass --cursor {cursor}"),
            mode,
        ));
    }
    out
}

/// Renders `om scheduler run <run_id>`.
#[must_use]
pub fn render_run_detail(resp: &RunGetResponse, mode: ColorMode, max_width: Option<u16>) -> String {
    let run = &resp.run;
    let mut rows = vec![
        ("Run ID", run.run_id.clone()),
        ("Job ID", run.job_id.clone()),
        ("Outcome", run.outcome.to_string()),
        ("Fired Reason", run.fired_reason.to_string()),
        ("Scheduled For (ms)", run.scheduled_for_ms.to_string()),
        ("Fired At (ms)", run.fired_at_ms.to_string()),
        ("Idempotency Key", run.idempotency_key.clone()),
        ("Duration", format!("{} ms", run.duration_ms)),
    ];
    if let Some(ref err) = run.error_message {
        rows.push(("Error / Note", err.clone()));
    }
    let mut out = render_header(&format!("Run Audit Detail · {}", run.run_id), mode);
    out.push('\n');
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));
    if let Some(ref receipt) = run.receipt {
        out.push_str("\n\n");
        out.push_str(&accent("Receipt", mode));
        out.push('\n');
        out.push_str(&serde_json::to_string_pretty(receipt).unwrap_or_default());
    }
    if let Some(ref sig) = run.signal_summary {
        out.push_str("\n\n");
        out.push_str(&accent("Trigger Signal", mode));
        out.push('\n');
        out.push_str(&serde_json::to_string_pretty(sig).unwrap_or_default());
    }
    out
}

/// Renders `om scheduler heartbeat status`.
#[must_use]
pub fn render_heartbeat_status(
    hb: &HeartbeatStatusView,
    timezone: &str,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if hb.enabled {
        success_badge("enabled", mode)
    } else {
        muted("disabled", mode)
    };
    let rows = vec![
        (
            "Job ID",
            hb.job_id.clone().unwrap_or_else(|| "-".to_owned()),
        ),
        ("Cron", format!("{} ({timezone})", hb.cron)),
        ("Skip If Idle", format!("{} days", hb.skip_if_idle_days)),
        (
            "Next Fire",
            hb.next_fire_at.clone().unwrap_or_else(|| "-".to_owned()),
        ),
        (
            "Last Outcome",
            hb.last_outcome
                .map_or_else(|| "none".to_owned(), |o| o.to_string()),
        ),
    ];
    let mut out = format!("{}  {badge}\n", render_header("Proactive Heartbeat", mode));
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));
    out
}

fn render_runs_table(runs: &[JobRunRecord], mode: ColorMode, max_width: Option<u16>) -> String {
    let headers = ["Run ID", "Job ID", "Outcome", "Reason", "Latency", "Note"];
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|r| {
            vec![
                r.run_id.clone(),
                r.job_id.clone(),
                r.outcome.to_string(),
                r.fired_reason.to_string(),
                format!("{}ms", r.duration_ms),
                r.error_message
                    .as_deref()
                    .map_or_else(String::new, |e| truncate_single_line(e, 48)),
            ]
        })
        .collect();
    render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4], mode, max_width)
}
