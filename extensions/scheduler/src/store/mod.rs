// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durable storage abstraction (`SchedulerStore`) and SWMR WAL SQLite implementation
//! (`SqliteSchedulerStore`) for `om-ext-scheduler`.

pub(crate) mod migrations;
pub mod sqlite;

use async_trait::async_trait;
use proto::BotId;

use crate::contract::{
    JobListRequest, JobRecord, JobRunRecord, JobStatusCounts, Result, RunListRequest,
    RunOutcomeCounts,
};

pub use sqlite::SqliteSchedulerStore;

/// Paginated list result returned by [`SchedulerStore::list_jobs`].
#[derive(Debug, Clone)]
pub struct JobPage {
    /// Matching jobs in deterministic order.
    pub jobs: Vec<JobRecord>,
    /// `true` when additional rows exist past `next_cursor`.
    pub has_more: bool,
    /// Opaque offset cursor for the next page.
    pub next_cursor: Option<String>,
}

/// Paginated list result returned by [`SchedulerStore::list_runs`].
#[derive(Debug, Clone)]
pub struct RunPage {
    /// Audit rows ordered newest-first.
    pub runs: Vec<JobRunRecord>,
    /// `true` when additional rows exist past `next_cursor`.
    pub has_more: bool,
    /// Opaque offset cursor for the next page.
    pub next_cursor: Option<String>,
}

/// Outcome of an atomic create-or-upsert-by-key write.
#[derive(Debug, Clone)]
pub struct UpsertJobOutcome {
    /// `"created"` or `"replaced"`.
    pub action: String,
    /// Persisted job record.
    pub job: JobRecord,
}

/// Filter passed to [`SchedulerStore::cancel_jobs_batch`].
#[derive(Debug, Default, Clone)]
pub struct BatchCancelFilter {
    /// Match jobs targeting this persistent Bot ID.
    pub bot_id: Option<BotId>,
    /// Match jobs carrying this exact tag.
    pub tag: Option<String>,
    /// Match jobs whose `key` starts with this prefix.
    pub key_prefix: Option<String>,
    /// Match jobs owned by this `owner_scope`.
    pub owner_scope: Option<String>,
}

/// Aggregate counters and storage diagnostics used by `scheduler.status` and `scheduler.stats`.
#[derive(Debug, Clone)]
pub struct StoreDiagnostics {
    /// Active SQLite schema version.
    pub schema_version: u32,
    /// On-disk size of `scheduler.db` in bytes.
    pub db_size_bytes: u64,
    /// Counts grouped by status.
    pub counts: JobStatusCounts,
}

/// Pluggable persistence boundary isolating the scheduling engine from SQLite internals.
#[async_trait]
pub trait SchedulerStore: Send + Sync {
    /// Inserts a new job or atomically replaces an existing live `(owner_scope, key)` job while
    /// enforcing `quota_limit` on active/paused jobs in `job.owner_scope`.
    async fn upsert_job(
        &self,
        job: JobRecord,
        quota_limit: Option<usize>,
    ) -> Result<UpsertJobOutcome>;

    /// Replaces an existing job's mutable columns atomically.
    async fn update_job(&self, job: JobRecord) -> Result<JobRecord>;

    /// Fetches a job by immutable `job_id`.
    async fn get_job(&self, job_id: &str) -> Result<Option<JobRecord>>;

    /// Fetches the live (`active` or `paused`) job matching `(owner_scope, key)`.
    async fn get_live_job_by_key(&self, owner_scope: &str, key: &str) -> Result<Option<JobRecord>>;

    /// Lists jobs matching filters with pagination.
    async fn list_jobs(&self, req: &JobListRequest) -> Result<JobPage>;

    /// Returns all currently `active` jobs (for engine wake loop, calendar projection, signal
    /// matching, and `AwarenessCache` hydration).
    async fn list_active_jobs(&self) -> Result<Vec<JobRecord>>;

    /// Returns all currently `paused` jobs with `pause_reason = 'circuit_open'` (for `Zone 3A` alerts).
    async fn list_circuit_open_jobs(&self) -> Result<Vec<JobRecord>>;

    /// Returns all live jobs currently holding an `active_ephemeral_bot_id` (for startup reaping).
    async fn list_jobs_with_active_ephemeral_bot(&self) -> Result<Vec<JobRecord>>;

    /// Returns all active jobs currently marked `pending_coalesce = true` (for idle/reconnect drain).
    async fn list_pending_coalesce_jobs(&self) -> Result<Vec<JobRecord>>;

    /// Returns all live (`active` or `paused`) jobs targeting a persistent Bot (for reconnect reaping).
    async fn list_live_bot_target_jobs(&self) -> Result<Vec<JobRecord>>;

    /// Returns all live jobs targeting `bot_id` (for `BotStatus::Closed` auto-reaping).
    async fn list_live_jobs_for_bot(&self, bot_id: &BotId) -> Result<Vec<JobRecord>>;

    /// Atomically cancels all live non-managed jobs matching `filter` and returns their IDs.
    async fn cancel_jobs_batch(
        &self,
        filter: &BatchCancelFilter,
        now_ms: i64,
    ) -> Result<Vec<String>>;

    /// Atomically persists one execution audit row in `job_runs` alongside the resulting `jobs`
    /// state transition inside a single SQLite `IMMEDIATE` transaction, so concurrent readers and
    /// crash recovery never observe a recorded run paired with stale job status or schedule state.
    async fn record_run_and_update_job(
        &self,
        run: &JobRunRecord,
        job: JobRecord,
    ) -> Result<JobRecord>;

    /// Fetches one run row by `run_id`.
    async fn get_run(&self, run_id: &str) -> Result<Option<JobRunRecord>>;

    /// Lists audit rows newest-first with pagination.
    async fn list_runs(&self, req: &RunListRequest) -> Result<RunPage>;

    /// Fetches the most recent `limit` runs for one `job_id`.
    async fn list_recent_runs_for_job(
        &self,
        job_id: &str,
        limit: usize,
    ) -> Result<Vec<JobRunRecord>>;

    /// Aggregates run outcome counters inside `[since_ms, until_ms)`.
    async fn count_runs_by_outcome(&self, since_ms: i64, until_ms: i64)
    -> Result<RunOutcomeCounts>;

    /// Reads an arbitrary `scheduler_meta` key.
    async fn get_meta(&self, key: &str) -> Result<Option<String>>;

    /// Writes an arbitrary `scheduler_meta` key.
    async fn set_meta(&self, key: &str, value: &str) -> Result<()>;

    /// Prunes `job_runs` and terminal (`completed`/`cancelled`) jobs older than `cutoff_ms`.
    async fn prune_expired(&self, cutoff_ms: i64) -> Result<(u64, u64)>;

    /// Runs a lightweight storage health probe and returns counts + DB metrics.
    async fn diagnostics(&self) -> Result<StoreDiagnostics>;
}
