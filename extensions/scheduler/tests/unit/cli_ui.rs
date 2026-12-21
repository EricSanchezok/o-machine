// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for pure width-injectable `om-scheduler` terminal UI formatters.

use host::theme::ColorMode;
use om_ext_scheduler::cli::{TriggerFlags, parse_trigger_flags, ui};
use om_ext_scheduler::{
    CalendarOccurrence, CalendarResponse, FiredReason, HeartbeatStatusView, JobGetResponse,
    JobListResponse, JobPreviewResponse, JobRecord, JobRunRecord, JobStatus, JobStatusCounts,
    MisfirePolicy, OverlapPolicy, PreviewFire, QuietPolicy, RunOutcome, RunOutcomeCounts,
    SchedulerStatsReport, SchedulerStatusReport, TargetSpec, TriggerInput, TriggerSpec,
};
use proto::Map;
use proto::event::Priority;

#[test]
fn ui_renderers_status_stats_and_calendar_work_in_color_and_plain_modes() {
    let status = SchedulerStatusReport {
        timezone: "Asia/Shanghai".to_owned(),
        timezone_configured: true,
        local_time: "2026-12-08 (Tue) 19:00 Asia/Shanghai (UTC+08:00)".to_owned(),
        now_ms: 1_796_727_600_000,
        quiet_hours_enabled: true,
        quiet_hours_active: false,
        quiet_hours_window: "23:00-08:00".to_owned(),
        quiet_hours_next_change: Some("2026-12-08T23:00:00+08:00".to_owned()),
        heartbeat: HeartbeatStatusView {
            enabled: true,
            job_id: Some("job_000000000001".to_owned()),
            cron: "0 9,14,20 * * *".to_owned(),
            skip_if_idle_days: 7,
            next_fire_at: Some("2026-12-08T20:00:00+08:00".to_owned()),
            last_fired_at_ms: None,
            last_outcome: None,
        },
        counts: JobStatusCounts {
            active: 2,
            paused: 1,
            circuit_open: 1,
            completed: 5,
            cancelled: 0,
            signal_watches: 1,
        },
        next_job: None,
        last_external_fg_activity_ms: None,
        schema_version: 1,
        db_size_bytes: 24_576,
        config_revision: 1,
    };

    for mode in [ColorMode::Plain, ColorMode::Enabled] {
        let s = ui::render_status(&status, mode, Some(100));
        assert!(s.contains("Asia/Shanghai"));
        assert!(s.contains("23:00-08:00"));
        assert!(s.contains("0 9,14,20 * * *"));

        let metrics = SchedulerStatsReport {
            window: "24h".to_owned(),
            since_ms: 0,
            until_ms: 100,
            total_runs: 3,
            by_outcome: RunOutcomeCounts {
                dispatched: 2,
                failed: 1,
                ..RunOutcomeCounts::default()
            },
            active_by_target: Map::new(),
            active_by_trigger: Map::new(),
            circuit_open_jobs: 0,
        };
        assert!(ui::render_stats(&metrics, mode, Some(100)).contains("2 dispatched"));

        let cal = CalendarResponse {
            timezone: "Asia/Shanghai".to_owned(),
            from_ms: 0,
            to_ms: 100,
            occurrences: vec![CalendarOccurrence {
                job_id: "job_1".to_owned(),
                key: Some("k1".to_owned()),
                title: "Morning review".to_owned(),
                tags: vec![],
                target_kind: "foreground".to_owned(),
                priority: Priority::Normal,
                managed_by: None,
                scheduled_at_ms: 10,
                scheduled_at: "2026-12-09T02:00:00+08:00".to_owned(),
                effective_at_ms: 20,
                effective_at: "2026-12-09T08:00:00+08:00".to_owned(),
                quiet_deferred: true,
            }],
            truncated: false,
        };
        let cal_out = ui::render_calendar(&cal, mode, Some(100));
        assert!(cal_out.contains("Morning review"));
        assert!(cal_out.contains("quiet-deferred"));
    }
}

#[test]
fn ui_renderers_job_list_inspect_and_preview_work_in_color_and_plain_modes() {
    for mode in [ColorMode::Plain, ColorMode::Enabled] {
        let job = JobRecord {
            id: "job_1".to_owned(),
            owner_scope: "user".to_owned(),
            created_by_actor: "foreground".to_owned(),
            key: Some("k1".to_owned()),
            title: "Morning review".to_owned(),
            status: JobStatus::Active,
            pause_reason: None,
            managed_by: None,
            trigger: TriggerSpec::Cron {
                expr: "0 9 * * *".to_owned(),
                tz: "Asia/Shanghai".to_owned(),
            },
            target: TargetSpec::Foreground {
                prompt: "Check inbox".to_owned(),
            },
            priority: Priority::Normal,
            quiet_policy: Some(QuietPolicy::Defer),
            overlap_policy: OverlapPolicy::Skip,
            misfire_policy: MisfirePolicy::SkipStale,
            tags: vec!["daily".to_owned()],
            metadata: Map::new(),
            max_runs: None,
            expires_at_ms: None,
            next_fire_at_ms: Some(1_800_000_000_000),
            next_fire_at: Some("2026-12-09T09:00:00+08:00".to_owned()),
            next_fire_in_secs: Some(3600),
            pending_coalesce: false,
            pending_delivery: None,
            active_ephemeral_bot_id: None,
            run_count: 1,
            consecutive_failures: 0,
            last_fired_at_ms: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let list_out = ui::render_job_list(
            &JobListResponse {
                timezone: "Asia/Shanghai".to_owned(),
                jobs: vec![job.clone()],
                has_more: false,
                next_cursor: None,
            },
            mode,
            Some(100),
        );
        assert!(list_out.contains("job_1"));

        let inspect_out = ui::render_job_inspect(
            &JobGetResponse {
                timezone: "Asia/Shanghai".to_owned(),
                job,
                upcoming_fires: vec![PreviewFire {
                    scheduled_at_ms: 10,
                    scheduled_at: "2026-12-09T09:00:00+08:00".to_owned(),
                    effective_at_ms: 10,
                    effective_at: "2026-12-09T09:00:00+08:00".to_owned(),
                    quiet_deferred: false,
                    dst_note: None,
                }],
                recent_runs: vec![JobRunRecord {
                    run_id: "run_1".to_owned(),
                    job_id: "job_1".to_owned(),
                    scheduled_for_ms: 10,
                    fired_at_ms: 11,
                    outcome: RunOutcome::Dispatched,
                    fired_reason: FiredReason::TimerElapsed,
                    idempotency_key: "sched:job_1:10".to_owned(),
                    receipt: None,
                    signal_summary: None,
                    error_message: None,
                    duration_ms: 5,
                }],
            },
            mode,
            Some(100),
        );
        assert!(inspect_out.contains("Check inbox"));
        assert!(inspect_out.contains("run_1"));

        let preview_out = ui::render_preview(
            &JobPreviewResponse {
                valid: true,
                normalized_trigger: TriggerSpec::Every {
                    interval_secs: 600,
                    jitter_secs: None,
                },
                timezone: "UTC".to_owned(),
                description: "every 10m".to_owned(),
                upcoming_fires: vec![],
            },
            mode,
            Some(100),
        );
        assert!(preview_out.contains("every 10m"));
    }
}

#[test]
fn render_status_warns_only_on_unconfigured_utc_fallback() {
    let base = SchedulerStatusReport {
        timezone: "Etc/UTC".to_owned(),
        timezone_configured: false,
        local_time: "2026-12-08 (Tue) 11:00 Etc/UTC (UTC+00:00)".to_owned(),
        now_ms: 1_796_727_600_000,
        quiet_hours_enabled: true,
        quiet_hours_active: false,
        quiet_hours_window: "23:00-08:00".to_owned(),
        quiet_hours_next_change: None,
        heartbeat: HeartbeatStatusView {
            enabled: true,
            job_id: None,
            cron: "0 9,14,20 * * *".to_owned(),
            skip_if_idle_days: 7,
            next_fire_at: None,
            last_fired_at_ms: None,
            last_outcome: None,
        },
        counts: JobStatusCounts::default(),
        next_job: None,
        last_external_fg_activity_ms: None,
        schema_version: 2,
        db_size_bytes: 4_096,
        config_revision: 0,
    };

    for tz in ["UTC", "Etc/UTC"] {
        let mut unconfigured = base.clone();
        unconfigured.timezone = tz.to_owned();
        let rendered = ui::render_status(&unconfigured, ColorMode::Plain, Some(120));
        assert!(
            rendered.contains("unconfigured host fallback")
                && rendered.contains("default_timezone"),
            "expected unconfigured UTC warning for {tz}: {rendered}"
        );
    }

    let mut explicit_utc = base.clone();
    explicit_utc.timezone = "UTC".to_owned();
    explicit_utc.timezone_configured = true;
    let rendered_explicit = ui::render_status(&explicit_utc, ColorMode::Plain, Some(120));
    assert!(
        !rendered_explicit.contains("unconfigured host fallback"),
        "explicit UTC should not warn: {rendered_explicit}"
    );

    let mut host_local = base;
    host_local.timezone = "Asia/Shanghai".to_owned();
    host_local.timezone_configured = false;
    let rendered_local = ui::render_status(&host_local, ColorMode::Plain, Some(120));
    assert!(
        !rendered_local.contains("unconfigured host fallback"),
        "detected non-UTC host timezone should not warn: {rendered_local}"
    );
}

#[test]
fn cli_parse_trigger_flags_rejects_conflicting_timeout_after_and_stray_tz() {
    // Stray `--tz` without `--cron` is rejected.
    assert!(
        parse_trigger_flags(&TriggerFlags {
            after: Some("5m".to_owned()),
            tz: Some("Asia/Shanghai".to_owned()),
            ..TriggerFlags::default()
        })
        .is_err()
    );
    assert!(
        parse_trigger_flags(&TriggerFlags {
            tz: Some("UTC".to_owned()),
            ..TriggerFlags::default()
        })
        .is_err()
    );

    // Mutually exclusive `--timeout` and `--after` are rejected.
    assert!(
        parse_trigger_flags(&TriggerFlags {
            signal: Some("ci.build.finished".to_owned()),
            timeout: Some("10m".to_owned()),
            after: Some("5m".to_owned()),
            ..TriggerFlags::default()
        })
        .is_err()
    );

    // Stray `--timeout` without `--signal` is rejected.
    assert!(
        parse_trigger_flags(&TriggerFlags {
            timeout: Some("10m".to_owned()),
            ..TriggerFlags::default()
        })
        .is_err()
    );

    // Conflicting `--at` and `--timeout` on `--signal` is rejected.
    assert!(
        parse_trigger_flags(&TriggerFlags {
            signal: Some("ci.build.finished".to_owned()),
            at: Some("2030-01-01T00:00:00Z".to_owned()),
            timeout: Some("10m".to_owned()),
            ..TriggerFlags::default()
        })
        .is_err()
    );

    // Valid `--signal` + `--timeout` and `--cron` + `--tz` pass.
    let sig = parse_trigger_flags(&TriggerFlags {
        signal: Some("ci.build.finished".to_owned()),
        timeout: Some("5m".to_owned()),
        ..TriggerFlags::default()
    });
    assert!(matches!(
        sig,
        Ok(Some(TriggerInput::Signal {
            timeout_secs: Some(300),
            ..
        }))
    ));

    let cron = parse_trigger_flags(&TriggerFlags {
        cron: Some("0 9 * * *".to_owned()),
        tz: Some("Asia/Shanghai".to_owned()),
        ..TriggerFlags::default()
    });
    assert!(matches!(
        cron,
        Ok(Some(TriggerInput::Cron { tz: Some(ref tz), .. })) if tz == "Asia/Shanghai"
    ));
}

#[test]
fn ui_renderers_display_pending_when_idle_for_coalesced_jobs() {
    let coalesced = JobRecord {
        id: "job_coal_1".to_owned(),
        owner_scope: "bot:bot_1".to_owned(),
        created_by_actor: "bot:bot_1".to_owned(),
        key: Some("sleep".to_owned()),
        title: "Check sleep skip".to_owned(),
        status: JobStatus::Active,
        pause_reason: None,
        managed_by: None,
        trigger: TriggerSpec::At {
            at_ms: 1_800_000_000_000,
        },
        target: TargetSpec::Foreground {
            prompt: "check".to_owned(),
        },
        priority: Priority::Normal,
        quiet_policy: Some(QuietPolicy::Defer),
        overlap_policy: OverlapPolicy::Coalesce,
        misfire_policy: MisfirePolicy::RunOnce,
        tags: vec![],
        metadata: Map::new(),
        max_runs: None,
        expires_at_ms: None,
        next_fire_at_ms: None,
        next_fire_at: None,
        next_fire_in_secs: None,
        pending_coalesce: true,
        pending_delivery: None,
        active_ephemeral_bot_id: None,
        run_count: 0,
        consecutive_failures: 0,
        last_fired_at_ms: None,
        created_at_ms: 1,
        updated_at_ms: 1,
    };

    let list_out = ui::render_job_list(
        &JobListResponse {
            timezone: "Asia/Shanghai".to_owned(),
            jobs: vec![coalesced.clone()],
            has_more: false,
            next_cursor: None,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(list_out.contains("pending (when idle)"));

    let inspect_out = ui::render_job_inspect(
        &JobGetResponse {
            timezone: "Asia/Shanghai".to_owned(),
            job: coalesced.clone(),
            upcoming_fires: vec![],
            recent_runs: vec![],
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(inspect_out.contains("pending (when idle)"));

    let mut_out = ui::render_job_mutation("updated", &coalesced, ColorMode::Plain);
    assert!(mut_out.contains("pending (when idle)"));
}
