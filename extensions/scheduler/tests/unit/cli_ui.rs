// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `om-scheduler` CLI parsing and pure width-injectable terminal UI formatters.

use std::error::Error;

use clap::Parser as _;
use host::theme::ColorMode;
use om_ext_scheduler::cli::{HeartbeatCommand, SchedulerCli, SchedulerCommand, ui};
use om_ext_scheduler::{
    CalendarOccurrence, CalendarResponse, FiredReason, HeartbeatStatusView, JobGetResponse,
    JobListResponse, JobPreviewResponse, JobRecord, JobRunRecord, JobStatus, JobStatusCounts,
    MisfirePolicy, OverlapPolicy, PreviewFire, QuietPolicy, RunOutcome, RunOutcomeCounts,
    SchedulerStatsReport, SchedulerStatusReport, TargetSpec, TriggerSpec, parse_duration_secs,
};
use proto::Map;
use proto::event::Priority;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn cli_parses_all_core_subcommands_and_durations() -> TestResult {
    assert_eq!(parse_duration_secs("45s")?, 45);
    assert_eq!(parse_duration_secs("15m")?, 900);
    assert_eq!(parse_duration_secs("2h10m")?, 7_800);
    assert_eq!(parse_duration_secs("1w")?, 604_800);
    assert!(parse_duration_secs("bad").is_err());

    let parsed_add = SchedulerCli::try_parse_from([
        "om-scheduler",
        "add",
        "--title",
        "Daily standup",
        "--key",
        "standup",
        "--cron",
        "0 9 * * 1-5",
        "--prompt",
        "Review today's schedule",
        "--tag",
        "work",
    ])?;
    assert!(matches!(parsed_add.command, SchedulerCommand::Add(_)));

    let parsed_hb =
        SchedulerCli::try_parse_from(["om-scheduler", "heartbeat", "trigger", "--dry-run"])?;
    assert!(matches!(
        parsed_hb.command,
        SchedulerCommand::Heartbeat {
            action: HeartbeatCommand::Trigger { dry_run: true, .. }
        }
    ));

    let parsed_cal = SchedulerCli::try_parse_from([
        "om-scheduler",
        "calendar",
        "--days",
        "14",
        "--tz",
        "Asia/Shanghai",
    ])?;
    assert!(matches!(parsed_cal.command, SchedulerCommand::Calendar(_)));

    let parsed_batch =
        SchedulerCli::try_parse_from(["om-scheduler", "cancel-batch", "--tag", "temp"])?;
    assert!(matches!(
        parsed_batch.command,
        SchedulerCommand::CancelBatch(_)
    ));
    Ok(())
}

#[test]
fn ui_renderers_status_stats_and_calendar_work_in_color_and_plain_modes() {
    let status = SchedulerStatusReport {
        timezone: "Asia/Shanghai".to_owned(),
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
