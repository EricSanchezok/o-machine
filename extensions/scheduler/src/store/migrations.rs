// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional SQLite schema migrations (`rusqlite_migration` / `PRAGMA user_version`) for
//! `scheduler.db`.

use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::contract::{Result, SchedulerError};

/// Current SQLite schema version of `scheduler.db`.
pub(crate) const CURRENT_SCHEMA_VERSION: u32 = 2;

const MIGRATION_0001_INITIAL: &str = r"
CREATE TABLE IF NOT EXISTS scheduler_meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS jobs (
    id                      TEXT PRIMARY KEY NOT NULL,
    owner_scope             TEXT NOT NULL,
    created_by_actor        TEXT NOT NULL,
    key                     TEXT,
    title                   TEXT NOT NULL,
    status                  TEXT NOT NULL,
    pause_reason            TEXT,
    managed_by              TEXT,
    trigger_json            TEXT NOT NULL,
    target_json             TEXT NOT NULL,
    target_kind             TEXT NOT NULL,
    target_bot_id           TEXT,
    priority                TEXT NOT NULL,
    quiet_policy            TEXT,
    overlap_policy          TEXT NOT NULL,
    misfire_policy          TEXT NOT NULL,
    tags_json               TEXT NOT NULL DEFAULT '[]',
    metadata_json           TEXT NOT NULL DEFAULT '{}',
    max_runs                INTEGER,
    expires_at_ms           INTEGER,
    next_fire_at_ms         INTEGER,
    pending_coalesce        INTEGER NOT NULL DEFAULT 0,
    active_ephemeral_bot_id TEXT,
    run_count               INTEGER NOT NULL DEFAULT 0,
    consecutive_failures    INTEGER NOT NULL DEFAULT 0,
    last_fired_at_ms        INTEGER,
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_jobs_next_fire
    ON jobs (status, next_fire_at_ms);

CREATE UNIQUE INDEX IF NOT EXISTS idx_jobs_scope_key
    ON jobs (owner_scope, key)
    WHERE key IS NOT NULL AND status IN ('active', 'paused');

CREATE INDEX IF NOT EXISTS idx_jobs_target_bot
    ON jobs (target_bot_id, status)
    WHERE target_bot_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS job_runs (
    run_id              TEXT PRIMARY KEY NOT NULL,
    job_id              TEXT NOT NULL,
    scheduled_for_ms    INTEGER NOT NULL,
    fired_at_ms         INTEGER NOT NULL,
    outcome             TEXT NOT NULL,
    fired_reason        TEXT NOT NULL,
    idempotency_key     TEXT NOT NULL,
    receipt_json        TEXT,
    signal_summary_json TEXT,
    error_message       TEXT,
    duration_ms         INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_job_runs_job_time
    ON job_runs (job_id, fired_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_job_runs_time
    ON job_runs (fired_at_ms DESC);
";

const MIGRATION_0002_PENDING_DELIVERY: &str = r"
ALTER TABLE jobs ADD COLUMN pending_delivery_json TEXT;
";

/// Applies all embedded migrations transactionally and returns the active schema version.
pub(crate) fn apply_migrations(conn: &mut Connection) -> Result<u32> {
    let migrations = Migrations::new(vec![
        M::up(MIGRATION_0001_INITIAL),
        M::up(MIGRATION_0002_PENDING_DELIVERY),
    ]);
    migrations
        .to_latest(conn)
        .map_err(|err| SchedulerError::Storage(format!("apply scheduler.db migrations: {err}")))?;
    Ok(CURRENT_SCHEMA_VERSION)
}
