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
    OWNER_SCOPE_USER, OverlapPolicy, QuietPolicy, RunListRequest, RunOutcome, SchedulerError,
    SchedulerStore as _, SqliteSchedulerStore, TargetSpec, TriggerSpec,
};
use proto::Map;
use proto::event::Priority;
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
    store.insert_run(&run).await?;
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
    assert_eq!(diag.schema_version, 1);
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
