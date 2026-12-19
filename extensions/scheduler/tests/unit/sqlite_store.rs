// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `SqliteSchedulerStore` migrations, atomic upsert by `(owner_scope, key)`,
//! per-scope quotas, filtered pagination, batch cancel (skipping managed jobs), audit runs, and
//! retention pruning.

use std::error::Error;

use om_ext_scheduler::{
    BatchCancelFilter, FiredReason, HEARTBEAT_JOB_KEY, HEARTBEAT_MANAGED_BY, JobListRequest,
    JobRecord, JobRunRecord, JobStatus, JobStatusFilter, MisfirePolicy, OWNER_SCOPE_SYSTEM,
    OWNER_SCOPE_USER, OverlapPolicy, PendingDeliveryContext, QuietPolicy, RunListRequest,
    RunOutcome, SchedulerError, SchedulerStore as _, SqliteSchedulerStore, TargetSpec, TriggerSpec,
};
use proto::event::Priority;
use proto::{BotId, Map};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

fn make_job(
    id: &str,
    scope: &str,
    key: Option<&str>,
    title: &str,
    managed_by: Option<&str>,
) -> JobRecord {
    JobRecord {
        id: id.to_owned(),
        owner_scope: scope.to_owned(),
        created_by_actor: "foreground".to_owned(),
        key: key.map(str::to_owned),
        title: title.to_owned(),
        status: JobStatus::Active,
        pause_reason: None,
        managed_by: managed_by.map(str::to_owned),
        trigger: TriggerSpec::At { at_ms: 2_000_000 },
        target: TargetSpec::Foreground {
            prompt: format!("Prompt for {title}"),
        },
        priority: Priority::Normal,
        quiet_policy: Some(QuietPolicy::Defer),
        overlap_policy: OverlapPolicy::Queue,
        misfire_policy: MisfirePolicy::RunOnce,
        tags: vec!["reminder".to_owned()],
        metadata: Map::new(),
        max_runs: None,
        expires_at_ms: None,
        next_fire_at_ms: Some(2_000_000),
        next_fire_at: None,
        next_fire_in_secs: None,
        pending_coalesce: false,
        pending_delivery: None,
        active_ephemeral_bot_id: None,
        run_count: 0,
        consecutive_failures: 0,
        last_fired_at_ms: None,
        created_at_ms: 1_000_000,
        updated_at_ms: 1_000_000,
    }
}

#[tokio::test]
async fn sqlite_store_upsert_quota_and_batch_cancel_skips_managed() -> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("scheduler.db");
    let store = SqliteSchedulerStore::open(&db_path).await?;

    // Create + upsert by (owner_scope, key) preserves original ID and reactivates paused job.
    let mut job1 = make_job(
        "job_000000000001",
        OWNER_SCOPE_USER,
        Some("water"),
        "Drink water",
        None,
    );
    let out1 = store.upsert_job(job1.clone(), Some(2)).await?;
    assert_eq!(out1.action, "created");

    job1.status = JobStatus::Paused;
    job1.pause_reason = Some("circuit_open".to_owned());
    job1.consecutive_failures = 5;
    store.update_job(job1).await?;

    let replacement = make_job(
        "job_000000000099",
        OWNER_SCOPE_USER,
        Some("water"),
        "Drink warm water",
        None,
    );
    let out2 = store.upsert_job(replacement, Some(2)).await?;
    assert_eq!(out2.action, "replaced");
    assert_eq!(out2.job.id, "job_000000000001");
    assert_eq!(out2.job.title, "Drink warm water");
    assert_eq!(out2.job.status, JobStatus::Active);
    assert_eq!(out2.job.consecutive_failures, 0);

    // Quota enforcement (limit = 2 in OWNER_SCOPE_USER)
    let job2 = make_job(
        "job_000000000002",
        OWNER_SCOPE_USER,
        Some("stretch"),
        "Stretch",
        None,
    );
    store.upsert_job(job2, Some(2)).await?;
    let job3 = make_job(
        "job_000000000003",
        OWNER_SCOPE_USER,
        Some("walk"),
        "Walk",
        None,
    );
    assert!(matches!(
        store.upsert_job(job3, Some(2)).await,
        Err(SchedulerError::QuotaExceeded(_))
    ));

    // Managed Heartbeat job is skipped by batch cancel!
    let hb = make_job(
        "job_0000000000hb",
        OWNER_SCOPE_SYSTEM,
        Some(HEARTBEAT_JOB_KEY),
        "Proactive Heartbeat",
        Some(HEARTBEAT_MANAGED_BY),
    );
    store.upsert_job(hb, None).await?;

    let cancelled_ids = store
        .cancel_jobs_batch(
            &BatchCancelFilter {
                tag: Some("reminder".to_owned()),
                ..BatchCancelFilter::default()
            },
            1_500_000,
        )
        .await?;
    assert_eq!(cancelled_ids.len(), 2);
    let hb_live = store
        .get_live_job_by_key(OWNER_SCOPE_SYSTEM, HEARTBEAT_JOB_KEY)
        .await?;
    assert!(hb_live.is_some());

    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_store_runs_meta_diagnostics_and_prune() -> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("scheduler.db");
    let store = SqliteSchedulerStore::open(&db_path).await?;

    let job1 = make_job(
        "job_000000000001",
        OWNER_SCOPE_USER,
        Some("water"),
        "Drink water",
        None,
    );
    let job2 = make_job(
        "job_000000000002",
        OWNER_SCOPE_USER,
        Some("stretch"),
        "Stretch",
        None,
    );
    let hb = make_job(
        "job_0000000000hb",
        OWNER_SCOPE_SYSTEM,
        Some(HEARTBEAT_JOB_KEY),
        "Proactive Heartbeat",
        Some(HEARTBEAT_MANAGED_BY),
    );
    store.upsert_job(job1, None).await?;
    store.upsert_job(job2, None).await?;
    store.upsert_job(hb, None).await?;
    store
        .cancel_jobs_batch(
            &BatchCancelFilter {
                tag: Some("reminder".to_owned()),
                ..BatchCancelFilter::default()
            },
            1_500_000,
        )
        .await?;

    let mut job_for_run = store
        .get_job("job_000000000001")
        .await?
        .ok_or("expected job_000000000001")?;
    job_for_run.run_count = 1;
    job_for_run.last_fired_at_ms = Some(2_000_100);
    let run = JobRunRecord {
        run_id: "run_000000000001".to_owned(),
        job_id: "job_000000000001".to_owned(),
        scheduled_for_ms: 2_000_000,
        fired_at_ms: 2_000_100,
        outcome: RunOutcome::Dispatched,
        fired_reason: FiredReason::TimerElapsed,
        idempotency_key: "sched:job_000000000001:2000000".to_owned(),
        receipt: Some(serde_json::json!({"event_id": 42})),
        signal_summary: None,
        error_message: None,
        duration_ms: 12,
    };
    let persisted = store.record_run_and_update_job(&run, job_for_run).await?;
    assert_eq!(persisted.run_count, 1);
    let loaded = store
        .get_run("run_000000000001")
        .await?
        .ok_or("expected inserted run")?;
    assert_eq!(loaded.duration_ms, 12);

    let run_page = store
        .list_runs(&RunListRequest {
            job_id: Some("job_000000000001".to_owned()),
            ..RunListRequest::default()
        })
        .await?;
    assert_eq!(run_page.runs.len(), 1);
    let counts = store.count_runs_by_outcome(0, 3_000_000).await?;
    assert_eq!(counts.dispatched, 1);

    store
        .set_meta("last_external_fg_activity_ms", "1234567")
        .await?;
    assert_eq!(
        store
            .get_meta("last_external_fg_activity_ms")
            .await?
            .as_deref(),
        Some("1234567")
    );
    let diag = store.diagnostics().await?;
    assert_eq!(diag.schema_version, 3);
    assert_eq!(diag.counts.active, 1);
    assert_eq!(diag.counts.cancelled, 2);

    let (runs_pruned, jobs_pruned) = store.prune_expired(3_000_000).await?;
    assert_eq!(runs_pruned, 1);
    assert_eq!(jobs_pruned, 2);

    let all_left = store
        .list_jobs(&JobListRequest {
            status: JobStatusFilter::All,
            ..JobListRequest::default()
        })
        .await?;
    assert_eq!(all_left.jobs.len(), 1);

    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_store_record_run_and_update_job_rolls_back_on_missing_job() -> TestResult {
    let tmp = tempdir()?;
    let store = SqliteSchedulerStore::open(&tmp.path().join("scheduler.db")).await?;

    let mut missing_job = make_job(
        "job_missing_0001",
        "owner:missing",
        Some("missing"),
        "Missing Job",
        None,
    );
    missing_job.updated_at_ms = 2_000_100;
    let orphan_run = JobRunRecord {
        run_id: "run_orphan_0001".to_owned(),
        job_id: missing_job.id.clone(),
        scheduled_for_ms: 2_000_000,
        fired_at_ms: 2_000_100,
        outcome: RunOutcome::Dispatched,
        fired_reason: FiredReason::TimerElapsed,
        idempotency_key: "sched:job_missing_0001:2000000".to_owned(),
        receipt: None,
        signal_summary: None,
        error_message: None,
        duration_ms: 5,
    };
    assert!(
        store
            .record_run_and_update_job(&orphan_run, missing_job)
            .await
            .is_err(),
        "atomic run+job commit must reject unknown job_id"
    );
    assert!(
        store.get_run("run_orphan_0001").await?.is_none(),
        "rejected atomic commit must not leave an orphan job_runs row"
    );

    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_store_persists_pending_delivery_and_clears_on_cancel() -> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("scheduler.db");
    let store = SqliteSchedulerStore::open(&db_path).await?;

    let pending = PendingDeliveryContext {
        fired_reason: FiredReason::SignalMatched,
        scheduled_for_ms: Some(2_000_000),
        signal_summary: Some(serde_json::json!({
            "id": "sig_42",
            "name": "ci.build.finished",
            "payload": { "ok": true }
        })),
        parent_signal_id: Some("sig_42".to_owned()),
    };
    let mut sig_job = make_job(
        "job_0000000000s1",
        OWNER_SCOPE_USER,
        Some("sig-pending"),
        "Deferred signal",
        None,
    );
    sig_job.trigger = TriggerSpec::Signal {
        pattern: "ci.build.finished".to_owned(),
        payload_match: None,
        one_shot: true,
        timeout_at_ms: Some(3_000_000),
        cooldown_secs: None,
    };
    sig_job.pending_delivery = Some(pending.clone());
    store.upsert_job(sig_job, None).await?;

    let loaded = store
        .get_job("job_0000000000s1")
        .await?
        .ok_or("expected signal job")?;
    assert_eq!(loaded.pending_delivery, Some(pending));

    let cancelled = store
        .cancel_jobs_batch(
            &BatchCancelFilter {
                key_prefix: Some("sig-".to_owned()),
                ..BatchCancelFilter::default()
            },
            2_500_000,
        )
        .await?;
    assert_eq!(cancelled, vec!["job_0000000000s1".to_owned()]);
    let after_cancel = store
        .get_job("job_0000000000s1")
        .await?
        .ok_or("expected cancelled signal job")?;
    assert!(after_cancel.pending_delivery.is_none());

    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_store_preserves_or_clears_ephemeral_bot_on_keyed_upsert() -> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("scheduler.db");
    let store = SqliteSchedulerStore::open(&db_path).await?;

    let eph_bot = BotId::new("bot_eph_active_1")?;
    let mut eph_job = make_job(
        "job_0000000000e1",
        OWNER_SCOPE_USER,
        Some("eph-upsert"),
        "Nightly worker",
        None,
    );
    eph_job.target = TargetSpec::EphemeralBot {
        name: "worker".to_owned(),
        role: "Run batch".to_owned(),
        instructions: None,
        prompt: "v1".to_owned(),
        groups: None,
        skills: None,
    };
    eph_job.quiet_policy = None;
    eph_job.active_ephemeral_bot_id = Some(eph_bot.clone());
    store.upsert_job(eph_job, None).await?;

    let mut replacement_eph = make_job(
        "job_0000000000e2",
        OWNER_SCOPE_USER,
        Some("eph-upsert"),
        "Nightly worker v2",
        None,
    );
    replacement_eph.target = TargetSpec::EphemeralBot {
        name: "worker".to_owned(),
        role: "Run batch v2".to_owned(),
        instructions: None,
        prompt: "v2".to_owned(),
        groups: None,
        skills: None,
    };
    replacement_eph.quiet_policy = None;
    let out_same = store.upsert_job(replacement_eph, None).await?;
    assert_eq!(out_same.action, "replaced");
    assert_eq!(out_same.job.active_ephemeral_bot_id, Some(eph_bot));

    let replacement_fg = make_job(
        "job_0000000000e3",
        OWNER_SCOPE_USER,
        Some("eph-upsert"),
        "Foreground replacement",
        None,
    );
    let out_changed = store.upsert_job(replacement_fg, None).await?;
    assert_eq!(out_changed.action, "replaced");
    assert!(out_changed.job.active_ephemeral_bot_id.is_none());

    store.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_store_v2_to_v3_migration_creates_backup_and_rejects_future_schema() -> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("scheduler.db");

    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.execute_batch(
            "CREATE TABLE scheduler_meta (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
             CREATE TABLE jobs (
                id TEXT PRIMARY KEY NOT NULL,
                owner_scope TEXT NOT NULL,
                created_by_actor TEXT NOT NULL,
                key TEXT,
                title TEXT NOT NULL,
                status TEXT NOT NULL,
                pause_reason TEXT,
                managed_by TEXT,
                trigger_json TEXT NOT NULL,
                target_json TEXT NOT NULL,
                target_kind TEXT NOT NULL,
                target_bot_id TEXT,
                priority TEXT NOT NULL,
                quiet_policy TEXT,
                overlap_policy TEXT NOT NULL,
                misfire_policy TEXT NOT NULL,
                tags_json TEXT NOT NULL DEFAULT '[]',
                metadata_json TEXT NOT NULL DEFAULT '{}',
                max_runs INTEGER,
                expires_at_ms INTEGER,
                next_fire_at_ms INTEGER,
                pending_coalesce INTEGER NOT NULL DEFAULT 0,
                active_ephemeral_bot_id TEXT,
                run_count INTEGER NOT NULL DEFAULT 0,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                last_fired_at_ms INTEGER,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                pending_delivery_json TEXT
             );
             CREATE TABLE job_runs (
                run_id TEXT PRIMARY KEY NOT NULL,
                job_id TEXT NOT NULL,
                scheduled_for_ms INTEGER NOT NULL,
                fired_at_ms INTEGER NOT NULL,
                outcome TEXT NOT NULL,
                fired_reason TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                receipt_json TEXT,
                signal_summary_json TEXT,
                error_message TEXT,
                duration_ms INTEGER NOT NULL DEFAULT 0
             );
             PRAGMA user_version = 2;",
        )?;
    }

    let store = SqliteSchedulerStore::open(&db_path).await?;
    let diag = store.diagnostics().await?;
    assert_eq!(diag.schema_version, 3);
    store.close().await?;

    let backups: Vec<_> = std::fs::read_dir(tmp.path())?
        .filter_map(std::result::Result::ok)
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("scheduler.db.pre-migrate-v2-to-v3-"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "expected exactly one v2->v3 backup file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(backups[0].path())?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "pre-migration backup must be owner-only 0600");
    }

    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.pragma_update(None, "user_version", 99)?;
    }
    let err = SqliteSchedulerStore::open(&db_path).await;
    assert!(
        matches!(err, Err(SchedulerError::Storage(ref m)) if m.contains("v99")),
        "expected fail-fast error for future schema version, got {err:?}"
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn sqlite_store_upsert_resets_caller_run_count_and_sql_pushdown_filters_accurately()
-> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("scheduler.db");
    let store = SqliteSchedulerStore::open(&db_path).await?;

    let mut user_job = make_job("job_u1", OWNER_SCOPE_USER, Some("daily"), "Daily v1", None);
    user_job.run_count = 5;
    store.upsert_job(user_job, None).await?;
    let mut user_replacement = make_job(
        "job_u2",
        OWNER_SCOPE_USER,
        Some("daily"),
        "Daily v2 100% check",
        None,
    );
    user_replacement.max_runs = Some(2);
    user_replacement.tags = vec!["alpha".to_owned(), "ops".to_owned()];
    let out_user = store.upsert_job(user_replacement, None).await?;
    assert_eq!(out_user.action, "replaced");
    assert_eq!(out_user.job.run_count, 0);

    let mut hb_job = make_job(
        "job_hb1",
        OWNER_SCOPE_SYSTEM,
        Some(HEARTBEAT_JOB_KEY),
        "Proactive Heartbeat",
        Some(HEARTBEAT_MANAGED_BY),
    );
    hb_job.run_count = 7;
    store.upsert_job(hb_job, None).await?;
    let hb_replace = make_job(
        "job_hb2",
        OWNER_SCOPE_SYSTEM,
        Some(HEARTBEAT_JOB_KEY),
        "Proactive Heartbeat",
        Some(HEARTBEAT_MANAGED_BY),
    );
    let out_hb = store.upsert_job(hb_replace, None).await?;
    assert_eq!(out_hb.job.run_count, 7);

    let bot_id = BotId::new("bot_sql_1")?;
    let mut bot_job = make_job(
        "job_b1",
        "bot:bot_sql_1",
        Some("wake-check"),
        "Bot Wake",
        None,
    );
    bot_job.target = TargetSpec::Bot {
        bot_id: bot_id.clone(),
        prompt: "wake".to_owned(),
        on_bot_close: om_ext_scheduler::OnBotClose::Cancel,
    };
    bot_job.quiet_policy = None;
    bot_job.pending_coalesce = true;
    bot_job.next_fire_at_ms = None;
    bot_job.tags = vec!["bot-wake".to_owned()];
    store.upsert_job(bot_job, None).await?;

    let mut paused_bot_job = make_job(
        "job_b2",
        OWNER_SCOPE_USER,
        Some("paused-bot"),
        "Paused Bot Signal",
        None,
    );
    paused_bot_job.status = JobStatus::Paused;
    paused_bot_job.pause_reason = Some("circuit_open".to_owned());
    paused_bot_job.trigger = TriggerSpec::Signal {
        pattern: "ci.done".to_owned(),
        payload_match: None,
        one_shot: true,
        timeout_at_ms: None,
        cooldown_secs: None,
    };
    paused_bot_job.target = TargetSpec::Bot {
        bot_id: bot_id.clone(),
        prompt: "paused".to_owned(),
        on_bot_close: om_ext_scheduler::OnBotClose::Pause,
    };
    paused_bot_job.quiet_policy = None;
    paused_bot_job.next_fire_at_ms = None;
    store.upsert_job(paused_bot_job, None).await?;

    assert_eq!(store.list_pending_coalesce_jobs().await?.len(), 1);
    assert_eq!(store.list_live_bot_target_jobs().await?.len(), 2);

    let pct_hits = store
        .list_jobs(&JobListRequest {
            search: Some("100%".to_owned()),
            include_managed: false,
            tag: Some("alpha".to_owned()),
            trigger_kind: Some("at".to_owned()),
            ..JobListRequest::default()
        })
        .await?;
    assert_eq!(pct_hits.jobs.len(), 1);
    assert_eq!(pct_hits.jobs[0].id, "job_u1");
    assert!(!pct_hits.has_more);

    let sig_hits = store
        .list_jobs(&JobListRequest {
            status: JobStatusFilter::Paused,
            trigger_kind: Some("signal".to_owned()),
            bot_id: Some(bot_id.clone()),
            ..JobListRequest::default()
        })
        .await?;
    assert_eq!(sig_hits.jobs.len(), 1);
    assert_eq!(sig_hits.jobs[0].id, "job_b2");

    let p1 = store
        .list_jobs(&JobListRequest {
            status: JobStatusFilter::All,
            limit: Some(2),
            ..JobListRequest::default()
        })
        .await?;
    assert_eq!(p1.jobs.len(), 2);
    assert!(p1.has_more);
    let p2 = store
        .list_jobs(&JobListRequest {
            status: JobStatusFilter::All,
            limit: Some(2),
            cursor: p1.next_cursor,
            ..JobListRequest::default()
        })
        .await?;
    assert_eq!(p2.jobs.len(), 2);
    assert!(!p2.has_more);

    let diag = store.diagnostics().await?;
    assert_eq!(diag.counts.active, 3);
    assert_eq!(diag.counts.paused, 1);
    assert_eq!(diag.counts.circuit_open, 1);
    assert_eq!(diag.counts.signal_watches, 0);

    for i in 0_i64..5 {
        store
            .record_run_and_update_job(
                &JobRunRecord {
                    run_id: format!("run_push_{i}"),
                    job_id: "job_u1".to_owned(),
                    scheduled_for_ms: 10_000 + i * 1_000,
                    fired_at_ms: 10_000 + i * 1_000,
                    outcome: if i % 2 == 0 {
                        RunOutcome::Dispatched
                    } else {
                        RunOutcome::SkippedOverlap
                    },
                    fired_reason: FiredReason::TimerElapsed,
                    idempotency_key: format!("sched:job_u1:{i}"),
                    receipt: None,
                    signal_summary: None,
                    error_message: None,
                    duration_ms: 1,
                },
                out_user.job.clone(),
            )
            .await?;
    }
    let rpage = store
        .list_runs(&RunListRequest {
            job_id: Some("job_u1".to_owned()),
            outcome: Some(RunOutcome::Dispatched),
            since_ms: Some(11_000),
            until_ms: Some(15_000),
            limit: Some(1),
            cursor: None,
        })
        .await?;
    assert_eq!(rpage.runs.len(), 1);
    assert_eq!(rpage.runs[0].run_id, "run_push_4");
    assert!(rpage.has_more);
    let rpage2 = store
        .list_runs(&RunListRequest {
            job_id: Some("job_u1".to_owned()),
            outcome: Some(RunOutcome::Dispatched),
            since_ms: Some(11_000),
            until_ms: Some(15_000),
            limit: Some(1),
            cursor: rpage.next_cursor,
        })
        .await?;
    assert_eq!(rpage2.runs.len(), 1);
    assert_eq!(rpage2.runs[0].run_id, "run_push_2");
    assert!(!rpage2.has_more);

    store.close().await?;
    Ok(())
}
