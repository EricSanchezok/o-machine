// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resumable, cursor-based background migration engine for O(N) data backfills and maintenance.
//!
//! Fast O(1) DDL changes run synchronously in [`crate::sqlite::migrations`]. Heavy data backfills
//! enqueue a row in `background_migrations` and execute here in bounded `BEGIN IMMEDIATE` batches
//! after startup so `oms` serves traffic immediately, yields the SQLite writer between batches,
//! and resumes cleanly from its last committed cursor after any crash or restart.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kernel::{Clock, KernelError, Result, StoreErrorKind};
use rusqlite::{OptionalExtension as _, Transaction, params};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::sqlite::codec::{i64_to_u64_sat, map_sqlite_err, u64_to_i64_sat};
use crate::sqlite::db::SqliteDb;

/// Default maximum rows processed per atomic background migration batch.
pub const DEFAULT_BACKGROUND_BATCH_SIZE: usize = 500;
/// Default pause between batches to let foreground writers acquire the SQLite writer thread.
pub const DEFAULT_BACKGROUND_YIELD_PAUSE: Duration = Duration::from_millis(25);

/// Persisted lifecycle state of one row in `background_migrations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundMigrationStatus {
    /// Queued and awaiting its first batch.
    Pending,
    /// Actively advancing through batches; resumes from `cursor` on restart.
    Running,
    /// Finished processing all rows.
    Completed,
    /// Halted on an unrecoverable error; `cursor` remains at the last committed batch.
    Failed,
}

impl BackgroundMigrationStatus {
    /// Canonical SQLite text encoding stored in `background_migrations.status`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(KernelError::store(
                StoreErrorKind::Internal,
                format!("unknown background_migrations status '{other}'"),
            )),
        }
    }
}

/// Snapshot of one persisted job row in `background_migrations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundMigrationRecord {
    /// Unique stable job identifier (e.g. `"j0001_backfill_event_tags"`).
    pub job_id: String,
    /// Current lifecycle state.
    pub status: BackgroundMigrationStatus,
    /// Opaque resume cursor committed atomically alongside the last batch.
    pub cursor: Option<String>,
    /// Cumulative number of rows processed across all committed batches.
    pub processed_rows: u64,
    /// Diagnostic error message recorded when `status == Failed`.
    pub last_error: Option<String>,
    /// Unix timestamp in milliseconds when the job was first enqueued.
    pub created_at: i64,
    /// Unix timestamp in milliseconds of the last committed progress update.
    pub updated_at: i64,
}

/// Output produced by one atomic batch execution of a [`BackgroundMigrationJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchStep {
    /// Cursor passed into the next batch (persisted atomically inside the same transaction).
    pub next_cursor: Option<String>,
    /// Number of rows processed during this batch.
    pub rows_processed: u64,
    /// `true` when no further rows remain and the job should transition to `Completed`.
    pub done: bool,
}

/// Contract implemented by O(N) post-startup background data migrations.
pub trait BackgroundMigrationJob: Send + Sync {
    /// Stable job identifier matching `background_migrations.job_id`.
    fn id(&self) -> &'static str;

    /// Executes at most `batch_size` units of work starting after `cursor` inside an exclusive
    /// SQLite `BEGIN IMMEDIATE` transaction.
    ///
    /// Returning `Ok(step)` commits both the job's data mutations and the updated cursor in the
    /// exact same transaction. Returning `Err` rolls back the batch cleanly while preserving the
    /// prior committed cursor.
    fn step(
        &self,
        tx: &Transaction<'_>,
        cursor: Option<&str>,
        batch_size: usize,
    ) -> Result<BatchStep>;
}

/// Tuning parameters controlling batch size and writer-lock yielding for [`BackgroundMigrationRunner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundMigrationConfig {
    /// Maximum rows processed per transaction (`>= 1`, default `500`).
    pub batch_size: usize,
    /// Delay inserted between batches to prevent starving foreground writers (default `25ms`).
    pub yield_pause: Duration,
}

impl Default for BackgroundMigrationConfig {
    fn default() -> Self {
        Self {
            batch_size: DEFAULT_BACKGROUND_BATCH_SIZE,
            yield_pause: DEFAULT_BACKGROUND_YIELD_PAUSE,
        }
    }
}

/// Aggregate execution telemetry returned by [`BackgroundMigrationRunner::run_until_idle`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundRunSummary {
    /// Total atomic batches committed during this run.
    pub batches_executed: u64,
    /// Cumulative rows processed across all batches in this run.
    pub rows_processed: u64,
    /// Number of jobs that transitioned to [`BackgroundMigrationStatus::Completed`].
    pub jobs_completed: usize,
    /// `true` if execution stopped early due to a graceful shutdown signal.
    pub interrupted: bool,
}

/// Returns the authoritative list of registered O(N) background migration jobs for this binary.
///
/// Post-v1.0 heavy data backfills register here while their triggering SQL migration inserts a
/// `pending` row in `background_migrations`.
#[must_use]
pub fn registered_background_jobs() -> Vec<Arc<dyn BackgroundMigrationJob>> {
    Vec::new()
}

/// Cooperative shutdown handle guarding an optional spawned background migration task.
#[derive(Clone, Default)]
pub struct BackgroundMigrationHandle {
    shutdown: Arc<AtomicBool>,
    task: Arc<Mutex<Option<JoinHandle<Result<BackgroundRunSummary>>>>>,
}

impl std::fmt::Debug for BackgroundMigrationHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundMigrationHandle")
            .field("shutdown_signaled", &self.shutdown.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl BackgroundMigrationHandle {
    /// Signals cooperative interruption and waits for any active background migration task to
    /// finish its current atomic batch before shutdown proceeds to WAL checkpointing.
    pub async fn shutdown(&self) -> Result<()> {
        self.shutdown.store(true, Ordering::Release);
        let handle = self.task.lock().await.take();
        if let Some(join_handle) = handle {
            match join_handle.await {
                Ok(Ok(_summary)) => {}
                Ok(Err(err)) => {
                    warn!(error = %err, "background migration stopped with error during shutdown");
                }
                Err(err) => {
                    warn!(error = %err, "background migration task join error during shutdown");
                }
            }
        }
        Ok(())
    }
}

/// Stateless coordinator driving resumable cursor-based jobs stored in `background_migrations`.
pub struct BackgroundMigrationRunner;

impl BackgroundMigrationRunner {
    /// Idempotently inserts a `pending` row for `job_id` when not already recorded.
    ///
    /// Returns `true` if a new row was inserted or `false` if the job already existed.
    pub async fn enqueue_if_absent(db: &SqliteDb, job_id: &str, now_ms: i64) -> Result<bool> {
        let id = job_id.to_owned();
        db.write_tx(move |tx| {
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO background_migrations
                        (job_id, status, cursor, processed_rows, last_error, created_at, updated_at)
                     VALUES (?1, 'pending', NULL, 0, NULL, ?2, ?2)",
                    params![id, now_ms],
                )
                .map_err(|err| map_sqlite_err("enqueue background migration", &err))?;
            Ok(inserted > 0)
        })
        .await
    }

    /// Lists all persisted rows in `background_migrations` ordered deterministically by `job_id`.
    pub async fn list_jobs(db: &SqliteDb) -> Result<Vec<BackgroundMigrationRecord>> {
        db.read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT job_id, status, cursor, processed_rows, last_error, created_at, updated_at
                     FROM background_migrations
                     ORDER BY job_id ASC",
                )
                .map_err(|err| map_sqlite_err("prepare list background_migrations", &err))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                })
                .map_err(|err| map_sqlite_err("query background_migrations", &err))?;

            let mut out = Vec::new();
            for row in rows {
                let (job_id, status_raw, cursor, processed, last_error, created_at, updated_at) =
                    row.map_err(|err| map_sqlite_err("read background_migrations row", &err))?;
                out.push(BackgroundMigrationRecord {
                    job_id,
                    status: BackgroundMigrationStatus::parse(&status_raw)?,
                    cursor,
                    processed_rows: i64_to_u64_sat(processed),
                    last_error,
                    created_at,
                    updated_at,
                });
            }
            Ok(out)
        })
        .await
    }

    /// Runs every `pending` or `running` registered job in bounded atomic batches until all finish
    /// or `shutdown` is raised.
    pub async fn run_until_idle(
        db: &SqliteDb,
        jobs: &[Arc<dyn BackgroundMigrationJob>],
        clock: &Arc<dyn Clock>,
        config: BackgroundMigrationConfig,
        shutdown: &AtomicBool,
    ) -> Result<BackgroundRunSummary> {
        let batch_size = config.batch_size.max(1);
        let mut summary = BackgroundRunSummary::default();

        for job in jobs {
            let mut job_rows: u64 = 0;
            loop {
                if shutdown.load(Ordering::Acquire) {
                    summary.interrupted = true;
                    return Ok(summary);
                }

                let now_ms = clock.now_ms();
                match execute_single_batch(db, Arc::clone(job), batch_size, now_ms).await {
                    Ok(BatchOutcome::NotRunnable) => break,
                    Ok(BatchOutcome::Advanced {
                        rows_processed,
                        done,
                    }) => {
                        summary.batches_executed = summary.batches_executed.saturating_add(1);
                        summary.rows_processed =
                            summary.rows_processed.saturating_add(rows_processed);
                        job_rows = job_rows.saturating_add(rows_processed);
                        if done {
                            summary.jobs_completed = summary.jobs_completed.saturating_add(1);
                            info!(
                                job_id = job.id(),
                                rows = job_rows,
                                "background migration completed"
                            );
                            break;
                        }
                        if !config.yield_pause.is_zero() {
                            tokio::time::sleep(config.yield_pause).await;
                        }
                    }
                    Err(err) => {
                        warn!(
                            job_id = job.id(),
                            error = %err,
                            "background migration job halted; continuing remaining jobs"
                        );
                        break;
                    }
                }
            }
        }

        Ok(summary)
    }

    /// Spawns a background task only when at least one job is registered; returns a zero-overhead
    /// idle handle when `jobs` is empty.
    #[must_use]
    pub fn spawn_if_needed(
        db: SqliteDb,
        jobs: Vec<Arc<dyn BackgroundMigrationJob>>,
        clock: Arc<dyn Clock>,
        config: BackgroundMigrationConfig,
    ) -> BackgroundMigrationHandle {
        if jobs.is_empty() {
            return BackgroundMigrationHandle::default();
        }
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let join =
            tokio::spawn(
                async move { Self::run_until_idle(&db, &jobs, &clock, config, &flag).await },
            );
        BackgroundMigrationHandle {
            shutdown,
            task: Arc::new(Mutex::new(Some(join))),
        }
    }
}

enum BatchOutcome {
    NotRunnable,
    Advanced { rows_processed: u64, done: bool },
}

async fn execute_single_batch(
    db: &SqliteDb,
    job: Arc<dyn BackgroundMigrationJob>,
    batch_size: usize,
    now_ms: i64,
) -> Result<BatchOutcome> {
    let job_id_static = job.id();
    let job_id = job_id_static.to_owned();
    let step_result: Result<BatchOutcome> = db
        .write_tx(move |tx| {
            let current: Option<(String, Option<String>, i64)> = tx
                .query_row(
                    "SELECT status, cursor, processed_rows
                     FROM background_migrations
                     WHERE job_id = ?1",
                    params![job_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|err| map_sqlite_err("select background migration state", &err))?;

            let Some((status_raw, cursor, prev_processed)) = current else {
                return Ok(BatchOutcome::NotRunnable);
            };
            let status = BackgroundMigrationStatus::parse(&status_raw)?;
            if !matches!(
                status,
                BackgroundMigrationStatus::Pending | BackgroundMigrationStatus::Running
            ) {
                return Ok(BatchOutcome::NotRunnable);
            }

            let step = job.step(tx, cursor.as_deref(), batch_size)?;
            let next_status = if step.done {
                BackgroundMigrationStatus::Completed
            } else {
                BackgroundMigrationStatus::Running
            };
            let total_processed =
                i64_to_u64_sat(prev_processed).saturating_add(step.rows_processed);

            tx.execute(
                "UPDATE background_migrations
                 SET status = ?2,
                     cursor = ?3,
                     processed_rows = ?4,
                     last_error = NULL,
                     updated_at = ?5
                 WHERE job_id = ?1",
                params![
                    job_id,
                    next_status.as_str(),
                    step.next_cursor,
                    u64_to_i64_sat(total_processed),
                    now_ms,
                ],
            )
            .map_err(|err| map_sqlite_err("update background migration progress", &err))?;

            Ok(BatchOutcome::Advanced {
                rows_processed: step.rows_processed,
                done: step.done,
            })
        })
        .await;

    if let Err(err) = step_result {
        let is_transient = matches!(
            err,
            KernelError::Store {
                kind: StoreErrorKind::Unavailable,
                ..
            }
        );
        if !is_transient {
            let err_msg = err.to_string();
            let failed_id = job_id_static.to_owned();
            if let Err(mark_err) = db
                .write_tx(move |tx| {
                    tx.execute(
                        "UPDATE background_migrations
                         SET status = 'failed', last_error = ?2, updated_at = ?3
                         WHERE job_id = ?1",
                        params![failed_id, err_msg, now_ms],
                    )
                    .map_err(|e| map_sqlite_err("mark background migration failed", &e))?;
                    Ok(())
                })
                .await
            {
                warn!(
                    job_id = job_id_static,
                    error = %mark_err,
                    "failed to persist background migration failure state"
                );
            }
        }
        return Err(err);
    }

    step_result
}
