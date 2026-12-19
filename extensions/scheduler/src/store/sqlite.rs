// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-Writer / Multiple-Reader (SWMR) WAL SQLite implementation of [`SchedulerStore`],
//! mirroring `extensions/memory/src/backend/sqlite.rs`.

use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use deadpool_sqlite::{Config as PoolConfig, Hook, HookError, Pool, Runtime};
use proto::event::Priority;
use proto::{BotId, Map, Value};
use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior, params};
use tokio_rusqlite::Connection as AsyncWriterConnection;

use crate::contract::{
    FiredReason, JobListRequest, JobRecord, JobRunRecord, JobStatus, JobStatusCounts,
    JobStatusFilter, MisfirePolicy, OverlapPolicy, PendingDeliveryContext, QuietPolicy, Result,
    RunListRequest, RunOutcome, RunOutcomeCounts, SchedulerError, TargetSpec, TriggerSpec,
};
use crate::store::migrations::apply_migrations;
use crate::store::{
    BatchCancelFilter, JobPage, RunPage, SchedulerStore, StoreDiagnostics, UpsertJobOutcome,
};

const DEFAULT_READ_POOL_SIZE: usize = 4;
const DEFAULT_BUSY_TIMEOUT_MS: u32 = 5_000;
const WRITER_CACHE_KB: i64 = -8_000;
const READER_CACHE_KB: i64 = -4_000;

/// SWMR WAL SQLite store persisting `scheduler_meta`, `jobs`, and `job_runs`.
#[derive(Clone)]
pub struct SqliteSchedulerStore {
    db_path: PathBuf,
    writer: AsyncWriterConnection,
    readers: Pool,
    schema_version: u32,
}

impl std::fmt::Debug for SqliteSchedulerStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteSchedulerStore")
            .field("db_path", &self.db_path)
            .field("schema_version", &self.schema_version)
            .finish_non_exhaustive()
    }
}

impl SqliteSchedulerStore {
    /// Opens or creates `scheduler.db` at `db_path`, enforces `0700`/`0600` Unix permissions,
    /// applies V1 migrations, and constructs the WAL reader pool.
    pub async fn open(db_path: impl Into<PathBuf>) -> Result<Self> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }

        let writer = AsyncWriterConnection::open(&db_path).await.map_err(|err| {
            SchedulerError::Storage(format!("open sqlite writer '{}': {err}", db_path.display()))
        })?;

        let schema_version = writer
            .call(move |conn| -> Result<u32> {
                configure_writer_connection(conn)?;
                apply_migrations(conn)
            })
            .await
            .map_err(map_writer_err)?;

        enforce_file_0600(&db_path);

        let readers = PoolConfig::new(db_path.clone())
            .builder(Runtime::Tokio1)
            .map_err(|err| SchedulerError::Storage(format!("configure sqlite reader pool: {err}")))?
            .max_size(DEFAULT_READ_POOL_SIZE)
            .post_create(Hook::async_fn(|conn, _| {
                Box::pin(async move {
                    conn.interact(configure_reader_connection)
                        .await
                        .map_err(|err| HookError::message(format!("reader hook interact: {err}")))?
                        .map_err(|err| HookError::message(err.to_string()))
                })
            }))
            .build()
            .map_err(|err| SchedulerError::Storage(format!("build sqlite reader pool: {err}")))?;

        Ok(Self {
            db_path,
            writer,
            readers,
            schema_version,
        })
    }

    /// Closes the reader pool and writer connection cleanly on daemon shutdown.
    pub async fn close(self) -> Result<()> {
        self.readers.close();
        self.writer
            .close()
            .await
            .map_err(|err| SchedulerError::Storage(format!("close scheduler.db writer: {err}")))
    }

    async fn read<T, F>(&self, op: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        let conn = self
            .readers
            .get()
            .await
            .map_err(|err| SchedulerError::Storage(format!("acquire sqlite reader: {err}")))?;
        conn.interact(move |c| op(c))
            .await
            .map_err(|err| SchedulerError::Storage(format!("sqlite reader interact: {err}")))?
    }
}

#[async_trait]
impl SchedulerStore for SqliteSchedulerStore {
    async fn upsert_job(
        &self,
        job: JobRecord,
        quota_limit: Option<usize>,
    ) -> Result<UpsertJobOutcome> {
        self.writer
            .call(move |conn| -> Result<UpsertJobOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;

                let existing: Option<(String, i64, u64, Option<String>)> =
                    if let Some(ref key) = job.key {
                        tx.query_row(
                            "SELECT id, created_at_ms, run_count, active_ephemeral_bot_id FROM jobs \
                             WHERE owner_scope = ?1 AND key = ?2 AND status IN ('active', 'paused')",
                            params![job.owner_scope, key],
                            |row| {
                                Ok((
                                    row.get(0)?,
                                    row.get(1)?,
                                    row.get::<_, i64>(2)?,
                                    row.get::<_, Option<String>>(3)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(map_sql_err)?
                        .map(|(id, created, runs, eph)| {
                            (id, created, u64::try_from(runs).unwrap_or(0), eph)
                        })
                    } else {
                        None
                    };

                let (action, final_job) = if let Some((
                    existing_id,
                    created_at_ms,
                    run_count,
                    existing_eph_raw,
                )) = existing
                {
                    let existing_eph = existing_eph_raw
                        .map(BotId::new)
                        .transpose()
                        .map_err(|e| {
                            SchedulerError::Storage(format!("corrupt ephemeral bot_id: {e}"))
                        })?;
                    let mut updated = job;
                    updated.id = existing_id;
                    updated.created_at_ms = created_at_ms;
                    updated.run_count = run_count;
                    if matches!(updated.target, TargetSpec::EphemeralBot { .. }) {
                        if updated.active_ephemeral_bot_id.is_none() {
                            updated.active_ephemeral_bot_id = existing_eph;
                        }
                    } else {
                        updated.active_ephemeral_bot_id = None;
                    }
                    update_job_row(&tx, &updated)?;
                    ("replaced".to_owned(), updated)
                } else {
                    if let Some(limit) = quota_limit {
                        let count: i64 = tx
                            .query_row(
                                "SELECT COUNT(*) FROM jobs \
                                 WHERE owner_scope = ?1 AND status IN ('active', 'paused')",
                                params![job.owner_scope],
                                |row| row.get(0),
                            )
                            .map_err(map_sql_err)?;
                        if usize::try_from(count).unwrap_or(usize::MAX) >= limit {
                            return Err(SchedulerError::QuotaExceeded(format!(
                                "owner_scope '{}' reached active job quota ({limit})",
                                job.owner_scope
                            )));
                        }
                    }
                    insert_job_row(&tx, &job)?;
                    ("created".to_owned(), job)
                };

                tx.commit().map_err(map_sql_err)?;
                Ok(UpsertJobOutcome {
                    action,
                    job: final_job,
                })
            })
            .await
            .map_err(map_writer_err)
    }

    async fn update_job(&self, job: JobRecord) -> Result<JobRecord> {
        self.writer
            .call(move |conn| -> Result<JobRecord> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let changed = update_job_row(&tx, &job)?;
                if changed == 0 {
                    return Err(SchedulerError::NotFound(format!("job '{}'", job.id)));
                }
                tx.commit().map_err(map_sql_err)?;
                Ok(job)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn get_job(&self, job_id: &str) -> Result<Option<JobRecord>> {
        let id = job_id.to_owned();
        self.read(move |conn| {
            conn.query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1"),
                params![id],
                row_to_job,
            )
            .optional()
            .map_err(map_sql_err)?
            .transpose()
        })
        .await
    }

    async fn get_live_job_by_key(&self, owner_scope: &str, key: &str) -> Result<Option<JobRecord>> {
        let scope = owner_scope.to_owned();
        let k = key.to_owned();
        self.read(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {JOB_COLUMNS} FROM jobs \
                     WHERE owner_scope = ?1 AND key = ?2 AND status IN ('active', 'paused')"
                ),
                params![scope, k],
                row_to_job,
            )
            .optional()
            .map_err(map_sql_err)?
            .transpose()
        })
        .await
    }

    async fn list_jobs(&self, req: &JobListRequest) -> Result<JobPage> {
        let req = req.clone();
        self.read(move |conn| {
            let limit = req.limit.unwrap_or(20).clamp(1, 100);
            let offset = req
                .cursor
                .as_deref()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);

            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {JOB_COLUMNS} FROM jobs \
                     ORDER BY CASE WHEN next_fire_at_ms IS NULL THEN 1 ELSE 0 END ASC, \
                              next_fire_at_ms ASC, created_at_ms DESC"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt.query_map([], row_to_job).map_err(map_sql_err)?;

            let search_lc = req
                .search
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);

            let mut filtered = Vec::new();
            for row in rows {
                let job = row.map_err(map_sql_err)??;
                if !matches_job_filter(&job, &req, search_lc.as_deref()) {
                    continue;
                }
                filtered.push(job);
            }

            let total = filtered.len();
            let jobs: Vec<JobRecord> = filtered.into_iter().skip(offset).take(limit).collect();
            let next_offset = offset.saturating_add(jobs.len());
            let has_more = next_offset < total;
            Ok(JobPage {
                jobs,
                has_more,
                next_cursor: has_more.then(|| next_offset.to_string()),
            })
        })
        .await
    }

    async fn list_active_jobs(&self) -> Result<Vec<JobRecord>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {JOB_COLUMNS} FROM jobs WHERE status = 'active' \
                     ORDER BY CASE WHEN next_fire_at_ms IS NULL THEN 1 ELSE 0 END ASC, \
                              next_fire_at_ms ASC, created_at_ms ASC"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt.query_map([], row_to_job).map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn list_circuit_open_jobs(&self) -> Result<Vec<JobRecord>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {JOB_COLUMNS} FROM jobs \
                     WHERE status = 'paused' AND pause_reason = 'circuit_open' \
                     ORDER BY updated_at_ms DESC"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt.query_map([], row_to_job).map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn list_jobs_with_active_ephemeral_bot(&self) -> Result<Vec<JobRecord>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {JOB_COLUMNS} FROM jobs \
                     WHERE active_ephemeral_bot_id IS NOT NULL"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt.query_map([], row_to_job).map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn list_live_jobs_for_bot(&self, bot_id: &BotId) -> Result<Vec<JobRecord>> {
        let raw_id = bot_id.as_str().to_owned();
        self.read(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {JOB_COLUMNS} FROM jobs \
                     WHERE target_bot_id = ?1 AND status IN ('active', 'paused')"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![raw_id], row_to_job)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn cancel_jobs_batch(
        &self,
        filter: &BatchCancelFilter,
        now_ms: i64,
    ) -> Result<Vec<String>> {
        let filter = filter.clone();
        self.writer
            .call(move |conn| -> Result<Vec<String>> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let mut stmt = tx
                    .prepare(&format!(
                        "SELECT {JOB_COLUMNS} FROM jobs \
                         WHERE status IN ('active', 'paused') AND managed_by IS NULL"
                    ))
                    .map_err(map_sql_err)?;
                let candidates: Vec<JobRecord> = stmt
                    .query_map([], row_to_job)
                    .map_err(map_sql_err)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
                    .into_iter()
                    .collect::<Result<Vec<_>>>()?;
                drop(stmt);

                let mut cancelled_ids = Vec::new();
                for job in candidates {
                    if let Some(ref bot_id) = filter.bot_id
                        && job.target.target_bot_id() != Some(bot_id)
                    {
                        continue;
                    }
                    if let Some(ref tag) = filter.tag
                        && !job.tags.iter().any(|t| t == tag)
                    {
                        continue;
                    }
                    if let Some(ref prefix) = filter.key_prefix
                        && !job.key.as_deref().is_some_and(|k| k.starts_with(prefix))
                    {
                        continue;
                    }
                    if let Some(ref scope) = filter.owner_scope
                        && job.owner_scope != *scope
                    {
                        continue;
                    }
                    tx.execute(
                        "UPDATE jobs SET status = 'cancelled', next_fire_at_ms = NULL, \
                         pending_coalesce = 0, pending_delivery_json = NULL, updated_at_ms = ?2 \
                         WHERE id = ?1",
                        params![job.id, now_ms],
                    )
                    .map_err(map_sql_err)?;
                    cancelled_ids.push(job.id);
                }

                tx.commit().map_err(map_sql_err)?;
                Ok(cancelled_ids)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn record_run_and_update_job(
        &self,
        run: &JobRunRecord,
        job: JobRecord,
    ) -> Result<JobRecord> {
        let run = run.clone();
        self.writer
            .call(move |conn| -> Result<JobRecord> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let changed = update_job_row(&tx, &job)?;
                if changed == 0 {
                    return Err(SchedulerError::NotFound(format!("job '{}'", job.id)));
                }
                insert_run_row(&tx, &run)?;
                tx.commit().map_err(map_sql_err)?;
                Ok(job)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn get_run(&self, run_id: &str) -> Result<Option<JobRunRecord>> {
        let id = run_id.to_owned();
        self.read(move |conn| {
            conn.query_row(
                &format!("SELECT {RUN_COLUMNS} FROM job_runs WHERE run_id = ?1"),
                params![id],
                row_to_run,
            )
            .optional()
            .map_err(map_sql_err)?
            .transpose()
        })
        .await
    }

    async fn list_runs(&self, req: &RunListRequest) -> Result<RunPage> {
        let req = req.clone();
        self.read(move |conn| {
            let limit = req.limit.unwrap_or(20).clamp(1, 100);
            let offset = req
                .cursor
                .as_deref()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);

            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {RUN_COLUMNS} FROM job_runs ORDER BY fired_at_ms DESC, run_id DESC"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt.query_map([], row_to_run).map_err(map_sql_err)?;
            let mut filtered = Vec::new();
            for row in rows {
                let run = row.map_err(map_sql_err)??;
                if let Some(ref job_id) = req.job_id
                    && run.job_id != *job_id
                {
                    continue;
                }
                if let Some(outcome) = req.outcome
                    && run.outcome != outcome
                {
                    continue;
                }
                if let Some(since) = req.since_ms
                    && run.fired_at_ms < since
                {
                    continue;
                }
                if let Some(until) = req.until_ms
                    && run.fired_at_ms >= until
                {
                    continue;
                }
                filtered.push(run);
            }

            let total = filtered.len();
            let runs: Vec<JobRunRecord> = filtered.into_iter().skip(offset).take(limit).collect();
            let next_offset = offset.saturating_add(runs.len());
            let has_more = next_offset < total;
            Ok(RunPage {
                runs,
                has_more,
                next_cursor: has_more.then(|| next_offset.to_string()),
            })
        })
        .await
    }

    async fn list_recent_runs_for_job(
        &self,
        job_id: &str,
        limit: usize,
    ) -> Result<Vec<JobRunRecord>> {
        let id = job_id.to_owned();
        let lim = i64::try_from(limit.clamp(1, 100)).unwrap_or(20);
        self.read(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {RUN_COLUMNS} FROM job_runs \
                     WHERE job_id = ?1 ORDER BY fired_at_ms DESC, run_id DESC LIMIT ?2"
                ))
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![id, lim], row_to_run)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn count_runs_by_outcome(
        &self,
        since_ms: i64,
        until_ms: i64,
    ) -> Result<RunOutcomeCounts> {
        self.read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT outcome, COUNT(*) FROM job_runs \
                     WHERE fired_at_ms >= ?1 AND fired_at_ms < ?2 GROUP BY outcome",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![since_ms, until_ms], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(map_sql_err)?;
            let mut counts = RunOutcomeCounts::default();
            for row in rows {
                let (outcome_str, cnt) = row.map_err(map_sql_err)?;
                let n = u64::try_from(cnt).unwrap_or(0);
                match RunOutcome::parse(&outcome_str) {
                    Ok(RunOutcome::Dispatched) => counts.dispatched = n,
                    Ok(RunOutcome::SkippedOverlap) => counts.skipped_overlap = n,
                    Ok(RunOutcome::DeferredQuiet) => counts.deferred_quiet = n,
                    Ok(RunOutcome::SkippedMisfire) => counts.skipped_misfire = n,
                    Ok(RunOutcome::SkippedIdleInactive) => counts.skipped_idle_inactive = n,
                    Ok(RunOutcome::Failed) => counts.failed = n,
                    Err(_) => {}
                }
            }
            Ok(counts)
        })
        .await
    }

    async fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let k = key.to_owned();
        self.read(move |conn| {
            conn.query_row(
                "SELECT value FROM scheduler_meta WHERE key = ?1",
                params![k],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)
        })
        .await
    }

    async fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let k = key.to_owned();
        let v = value.to_owned();
        self.writer
            .call(move |conn| -> Result<()> {
                conn.execute(
                    "INSERT INTO scheduler_meta (key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, v],
                )
                .map_err(map_sql_err)?;
                Ok(())
            })
            .await
            .map_err(map_writer_err)
    }

    async fn prune_expired(&self, cutoff_ms: i64) -> Result<(u64, u64)> {
        self.writer
            .call(move |conn| -> Result<(u64, u64)> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let pruned_runs = tx
                    .execute(
                        "DELETE FROM job_runs WHERE fired_at_ms < ?1",
                        params![cutoff_ms],
                    )
                    .map_err(map_sql_err)?;
                let pruned_jobs = tx
                    .execute(
                        "DELETE FROM jobs \
                         WHERE status IN ('completed', 'cancelled') AND updated_at_ms < ?1 \
                           AND managed_by IS NULL",
                        params![cutoff_ms],
                    )
                    .map_err(map_sql_err)?;
                tx.commit().map_err(map_sql_err)?;
                Ok((
                    u64::try_from(pruned_runs).unwrap_or(0),
                    u64::try_from(pruned_jobs).unwrap_or(0),
                ))
            })
            .await
            .map_err(map_writer_err)
    }

    async fn diagnostics(&self) -> Result<StoreDiagnostics> {
        let db_path = self.db_path.clone();
        let schema_version = self.schema_version;
        self.read(move |conn| {
            let mut counts = JobStatusCounts::default();
            let mut stmt = conn
                .prepare("SELECT status, pause_reason, trigger_json FROM jobs")
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(map_sql_err)?;
            for row in rows {
                let (status_s, pause_reason, trigger_json) = row.map_err(map_sql_err)?;
                match JobStatus::parse(&status_s) {
                    Ok(JobStatus::Active) => {
                        counts.active += 1;
                        if trigger_json.contains("\"kind\":\"signal\"") {
                            counts.signal_watches += 1;
                        }
                    }
                    Ok(JobStatus::Paused) => {
                        counts.paused += 1;
                        if pause_reason.as_deref() == Some("circuit_open") {
                            counts.circuit_open += 1;
                        }
                    }
                    Ok(JobStatus::Completed) => counts.completed += 1,
                    Ok(JobStatus::Cancelled) => counts.cancelled += 1,
                    Err(_) => {}
                }
            }
            let db_size_bytes = fs::metadata(&db_path).map_or(0, |m| m.len());
            Ok(StoreDiagnostics {
                schema_version,
                db_size_bytes,
                counts,
            })
        })
        .await
    }
}

// ---------------------------------------------------------------------------
// SQL helpers & row mapping
// ---------------------------------------------------------------------------

const JOB_COLUMNS: &str = "\
    id, owner_scope, created_by_actor, key, title, status, pause_reason, managed_by, \
    trigger_json, target_json, priority, quiet_policy, overlap_policy, misfire_policy, \
    tags_json, metadata_json, max_runs, expires_at_ms, next_fire_at_ms, pending_coalesce, \
    active_ephemeral_bot_id, run_count, consecutive_failures, last_fired_at_ms, \
    created_at_ms, updated_at_ms, pending_delivery_json";

const RUN_COLUMNS: &str = "\
    run_id, job_id, scheduled_for_ms, fired_at_ms, outcome, fired_reason, idempotency_key, \
    receipt_json, signal_summary_json, error_message, duration_ms";

struct SerializedJobJson {
    trigger: String,
    target: String,
    tags: String,
    metadata: String,
    pending_delivery: Option<String>,
}

fn insert_job_row(conn: &Connection, job: &JobRecord) -> Result<()> {
    let serialized = serialize_job_json(job)?;
    conn.execute(
        "INSERT INTO jobs (\
            id, owner_scope, created_by_actor, key, title, status, pause_reason, managed_by, \
            trigger_json, target_json, target_kind, target_bot_id, priority, quiet_policy, \
            overlap_policy, misfire_policy, tags_json, metadata_json, max_runs, expires_at_ms, \
            next_fire_at_ms, pending_coalesce, active_ephemeral_bot_id, run_count, \
            consecutive_failures, last_fired_at_ms, created_at_ms, updated_at_ms, \
            pending_delivery_json\
        ) VALUES (\
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, \
            ?9, ?10, ?11, ?12, ?13, ?14, \
            ?15, ?16, ?17, ?18, ?19, ?20, \
            ?21, ?22, ?23, ?24, \
            ?25, ?26, ?27, ?28, ?29\
        )",
        params![
            job.id,
            job.owner_scope,
            job.created_by_actor,
            job.key,
            job.title,
            job.status.as_str(),
            job.pause_reason,
            job.managed_by,
            serialized.trigger,
            serialized.target,
            job.target.kind_str(),
            job.target.target_bot_id().map(BotId::as_str),
            priority_to_str(job.priority),
            job.quiet_policy.map(QuietPolicy::as_str),
            job.overlap_policy.as_str(),
            job.misfire_policy.as_str(),
            serialized.tags,
            serialized.metadata,
            job.max_runs.map(i64::from),
            job.expires_at_ms,
            job.next_fire_at_ms,
            i64::from(job.pending_coalesce),
            job.active_ephemeral_bot_id.as_ref().map(BotId::as_str),
            i64::try_from(job.run_count).unwrap_or(i64::MAX),
            i64::from(job.consecutive_failures),
            job.last_fired_at_ms,
            job.created_at_ms,
            job.updated_at_ms,
            serialized.pending_delivery,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

fn update_job_row(conn: &Connection, job: &JobRecord) -> Result<usize> {
    let serialized = serialize_job_json(job)?;
    conn.execute(
        "UPDATE jobs SET \
            owner_scope = ?2, created_by_actor = ?3, key = ?4, title = ?5, status = ?6, \
            pause_reason = ?7, managed_by = ?8, trigger_json = ?9, target_json = ?10, \
            target_kind = ?11, target_bot_id = ?12, priority = ?13, quiet_policy = ?14, \
            overlap_policy = ?15, misfire_policy = ?16, tags_json = ?17, metadata_json = ?18, \
            max_runs = ?19, expires_at_ms = ?20, next_fire_at_ms = ?21, pending_coalesce = ?22, \
            active_ephemeral_bot_id = ?23, run_count = ?24, consecutive_failures = ?25, \
            last_fired_at_ms = ?26, updated_at_ms = ?27, pending_delivery_json = ?28 \
         WHERE id = ?1",
        params![
            job.id,
            job.owner_scope,
            job.created_by_actor,
            job.key,
            job.title,
            job.status.as_str(),
            job.pause_reason,
            job.managed_by,
            serialized.trigger,
            serialized.target,
            job.target.kind_str(),
            job.target.target_bot_id().map(BotId::as_str),
            priority_to_str(job.priority),
            job.quiet_policy.map(QuietPolicy::as_str),
            job.overlap_policy.as_str(),
            job.misfire_policy.as_str(),
            serialized.tags,
            serialized.metadata,
            job.max_runs.map(i64::from),
            job.expires_at_ms,
            job.next_fire_at_ms,
            i64::from(job.pending_coalesce),
            job.active_ephemeral_bot_id.as_ref().map(BotId::as_str),
            i64::try_from(job.run_count).unwrap_or(i64::MAX),
            i64::from(job.consecutive_failures),
            job.last_fired_at_ms,
            job.updated_at_ms,
            serialized.pending_delivery,
        ],
    )
    .map_err(map_sql_err)
}

fn insert_run_row(conn: &Connection, run: &JobRunRecord) -> Result<()> {
    let receipt_json = run
        .receipt
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|err| SchedulerError::Storage(err.to_string()))?;
    let signal_json = run
        .signal_summary
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|err| SchedulerError::Storage(err.to_string()))?;
    let duration_i64 = i64::try_from(run.duration_ms).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO job_runs (\
            run_id, job_id, scheduled_for_ms, fired_at_ms, outcome, fired_reason, \
            idempotency_key, receipt_json, signal_summary_json, error_message, duration_ms\
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            run.run_id,
            run.job_id,
            run.scheduled_for_ms,
            run.fired_at_ms,
            run.outcome.as_str(),
            run.fired_reason.as_str(),
            run.idempotency_key,
            receipt_json,
            signal_json,
            run.error_message,
            duration_i64,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

fn serialize_job_json(job: &JobRecord) -> Result<SerializedJobJson> {
    let trigger =
        serde_json::to_string(&job.trigger).map_err(|e| SchedulerError::Storage(e.to_string()))?;
    let target =
        serde_json::to_string(&job.target).map_err(|e| SchedulerError::Storage(e.to_string()))?;
    let tags =
        serde_json::to_string(&job.tags).map_err(|e| SchedulerError::Storage(e.to_string()))?;
    let metadata =
        serde_json::to_string(&job.metadata).map_err(|e| SchedulerError::Storage(e.to_string()))?;
    let pending_delivery = job
        .pending_delivery
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| SchedulerError::Storage(e.to_string()))?;
    Ok(SerializedJobJson {
        trigger,
        target,
        tags,
        metadata,
        pending_delivery,
    })
}

fn row_to_job(row: &Row<'_>) -> rusqlite::Result<Result<JobRecord>> {
    let id: String = row.get(0)?;
    let owner_scope: String = row.get(1)?;
    let created_by_actor: String = row.get(2)?;
    let key: Option<String> = row.get(3)?;
    let title: String = row.get(4)?;
    let status_s: String = row.get(5)?;
    let pause_reason: Option<String> = row.get(6)?;
    let managed_by: Option<String> = row.get(7)?;
    let trigger_json: String = row.get(8)?;
    let target_json: String = row.get(9)?;
    let priority_s: String = row.get(10)?;
    let quiet_s: Option<String> = row.get(11)?;
    let overlap_s: String = row.get(12)?;
    let misfire_s: String = row.get(13)?;
    let tags_json: String = row.get(14)?;
    let metadata_json: String = row.get(15)?;
    let max_runs: Option<i64> = row.get(16)?;
    let expires_at_ms: Option<i64> = row.get(17)?;
    let next_fire_at_ms: Option<i64> = row.get(18)?;
    let pending_coalesce: i64 = row.get(19)?;
    let active_eph: Option<String> = row.get(20)?;
    let run_count: i64 = row.get(21)?;
    let consecutive_failures: i64 = row.get(22)?;
    let last_fired_at_ms: Option<i64> = row.get(23)?;
    let created_at_ms: i64 = row.get(24)?;
    let updated_at_ms: i64 = row.get(25)?;
    let pending_delivery_json: Option<String> = row.get(26)?;

    let parsed = (|| -> Result<JobRecord> {
        let status = JobStatus::parse(&status_s)?;
        let trigger: TriggerSpec = serde_json::from_str(&trigger_json)
            .map_err(|e| SchedulerError::Storage(format!("corrupt trigger_json: {e}")))?;
        let target: TargetSpec = serde_json::from_str(&target_json)
            .map_err(|e| SchedulerError::Storage(format!("corrupt target_json: {e}")))?;
        let priority = parse_priority(&priority_s)?;
        let quiet_policy = quiet_s.as_deref().map(QuietPolicy::parse).transpose()?;
        let overlap_policy = OverlapPolicy::parse(&overlap_s)?;
        let misfire_policy = MisfirePolicy::parse(&misfire_s)?;
        let tags: Vec<String> = serde_json::from_str(&tags_json)
            .map_err(|e| SchedulerError::Storage(format!("corrupt tags_json: {e}")))?;
        let metadata: Map<String, Value> = serde_json::from_str(&metadata_json)
            .map_err(|e| SchedulerError::Storage(format!("corrupt metadata_json: {e}")))?;
        let active_ephemeral_bot_id = active_eph
            .map(BotId::new)
            .transpose()
            .map_err(|e| SchedulerError::Storage(format!("corrupt ephemeral bot_id: {e}")))?;
        let pending_delivery: Option<PendingDeliveryContext> = pending_delivery_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| SchedulerError::Storage(format!("corrupt pending_delivery_json: {e}")))?;
        Ok(JobRecord {
            id,
            owner_scope,
            created_by_actor,
            key,
            title,
            status,
            pause_reason,
            managed_by,
            trigger,
            target,
            priority,
            quiet_policy,
            overlap_policy,
            misfire_policy,
            tags,
            metadata,
            max_runs: max_runs.and_then(|v| u32::try_from(v).ok()),
            expires_at_ms,
            next_fire_at_ms,
            next_fire_at: None,
            next_fire_in_secs: None,
            pending_coalesce: pending_coalesce != 0,
            pending_delivery,
            active_ephemeral_bot_id,
            run_count: u64::try_from(run_count).unwrap_or(0),
            consecutive_failures: u32::try_from(consecutive_failures).unwrap_or(0),
            last_fired_at_ms,
            created_at_ms,
            updated_at_ms,
        })
    })();
    Ok(parsed)
}

fn row_to_run(row: &Row<'_>) -> rusqlite::Result<Result<JobRunRecord>> {
    let run_id: String = row.get(0)?;
    let job_id: String = row.get(1)?;
    let scheduled_for_ms: i64 = row.get(2)?;
    let fired_at_ms: i64 = row.get(3)?;
    let outcome_s: String = row.get(4)?;
    let reason_s: String = row.get(5)?;
    let idempotency_key: String = row.get(6)?;
    let receipt_json: Option<String> = row.get(7)?;
    let signal_json: Option<String> = row.get(8)?;
    let error_message: Option<String> = row.get(9)?;
    let duration_ms: i64 = row.get(10)?;

    let parsed = (|| -> Result<JobRunRecord> {
        let outcome = RunOutcome::parse(&outcome_s)?;
        let fired_reason = FiredReason::parse(&reason_s)?;
        let receipt = receipt_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| SchedulerError::Storage(format!("corrupt receipt_json: {e}")))?;
        let signal_summary = signal_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| SchedulerError::Storage(format!("corrupt signal_summary_json: {e}")))?;
        Ok(JobRunRecord {
            run_id,
            job_id,
            scheduled_for_ms,
            fired_at_ms,
            outcome,
            fired_reason,
            idempotency_key,
            receipt,
            signal_summary,
            error_message,
            duration_ms: u64::try_from(duration_ms).unwrap_or(0),
        })
    })();
    Ok(parsed)
}

fn matches_job_filter(job: &JobRecord, req: &JobListRequest, search_lc: Option<&str>) -> bool {
    let status_ok = match req.status {
        JobStatusFilter::Active => job.status == JobStatus::Active,
        JobStatusFilter::Paused => job.status == JobStatus::Paused,
        JobStatusFilter::ActiveOrPaused => job.status.is_live(),
        JobStatusFilter::Completed => job.status == JobStatus::Completed,
        JobStatusFilter::Cancelled => job.status == JobStatus::Cancelled,
        JobStatusFilter::All => true,
    };
    if !status_ok {
        return false;
    }
    if !req.include_managed && job.managed_by.is_some() {
        return false;
    }
    if let Some(ref tk) = req.target_kind
        && job.target.kind_str() != tk.trim()
    {
        return false;
    }
    if let Some(ref trig) = req.trigger_kind
        && job.trigger.kind_str() != trig.trim()
    {
        return false;
    }
    if let Some(ref bot_id) = req.bot_id
        && job.target.target_bot_id() != Some(bot_id)
    {
        return false;
    }
    if let Some(ref scope) = req.owner_scope
        && job.owner_scope != scope.trim()
    {
        return false;
    }
    if let Some(ref tag) = req.tag
        && !job.tags.iter().any(|t| t == tag.trim())
    {
        return false;
    }
    if let Some(needle) = search_lc {
        let title_hit = job.title.to_ascii_lowercase().contains(needle);
        let key_hit = job
            .key
            .as_deref()
            .is_some_and(|k| k.to_ascii_lowercase().contains(needle));
        if !title_hit && !key_hit {
            return false;
        }
    }
    true
}

const fn priority_to_str(priority: Priority) -> &'static str {
    match priority {
        Priority::Low => "low",
        Priority::Normal => "normal",
        Priority::High => "high",
        Priority::Urgent => "urgent",
    }
}

fn parse_priority(raw: &str) -> Result<Priority> {
    match raw.trim() {
        "low" => Ok(Priority::Low),
        "normal" => Ok(Priority::Normal),
        "high" => Ok(Priority::High),
        "urgent" => Ok(Priority::Urgent),
        other => Err(SchedulerError::Storage(format!(
            "corrupt priority '{other}'"
        ))),
    }
}

fn configure_writer_connection(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "busy_timeout", DEFAULT_BUSY_TIMEOUT_MS)
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "cache_size", WRITER_CACHE_KB)
        .map_err(map_sql_err)?;
    Ok(())
}

fn configure_reader_connection(conn: &mut Connection) -> Result<()> {
    conn.pragma_update(None, "query_only", "ON")
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "busy_timeout", DEFAULT_BUSY_TIMEOUT_MS)
        .map_err(map_sql_err)?;
    conn.pragma_update(None, "cache_size", READER_CACHE_KB)
        .map_err(map_sql_err)?;
    Ok(())
}

#[allow(clippy::needless_pass_by_value)]
fn map_sql_err(err: rusqlite::Error) -> SchedulerError {
    SchedulerError::Storage(err.to_string())
}

fn map_writer_err(err: tokio_rusqlite::Error<SchedulerError>) -> SchedulerError {
    match err {
        tokio_rusqlite::Error::Error(e) => e,
        other => SchedulerError::Storage(other.to_string()),
    }
}

fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn enforce_file_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}
