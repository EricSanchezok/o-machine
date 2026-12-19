// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional SQLite schema migrations (`rusqlite_migration` / `PRAGMA user_version`) for
//! `scheduler.db`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use rusqlite::backup::Backup;
use rusqlite_migration::{M, Migrations};

use crate::contract::{Result, SchedulerError};

/// Current SQLite schema version of `scheduler.db`.
pub(crate) const CURRENT_SCHEMA_VERSION: u32 = 3;

const BACKUP_PAGES_PER_STEP: i32 = 64;
const BACKUP_STEP_PAUSE: Duration = Duration::from_millis(2);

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

const MIGRATION_0003_QUERY_INDEXES: &str = r"
CREATE INDEX IF NOT EXISTS idx_job_runs_outcome_time
    ON job_runs (outcome, fired_at_ms DESC, run_id DESC);

CREATE INDEX IF NOT EXISTS idx_jobs_pending_coalesce
    ON jobs (status, pending_coalesce)
    WHERE status = 'active' AND pending_coalesce = 1;

CREATE INDEX IF NOT EXISTS idx_jobs_status_scope_target
    ON jobs (status, owner_scope, target_kind);
";

/// Validates `PRAGMA user_version`, creates a consistent SQLite online hot backup before upgrading
/// an existing file-backed database, applies all forward-only migrations transactionally, and
/// returns the active schema version.
pub(crate) fn apply_migrations(conn: &mut Connection, db_path: &Path) -> Result<u32> {
    let current_version: u32 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|err| SchedulerError::Storage(format!("read scheduler.db user_version: {err}")))?;

    if current_version > CURRENT_SCHEMA_VERSION {
        return Err(SchedulerError::Storage(format!(
            "scheduler.db schema version v{current_version} is newer than supported v{CURRENT_SCHEMA_VERSION}; upgrade oms-ext-scheduler before opening this database"
        )));
    }

    if current_version > 0 && current_version < CURRENT_SCHEMA_VERSION {
        create_pre_migration_backup(conn, db_path, current_version, CURRENT_SCHEMA_VERSION)?;
    }

    let migrations = Migrations::new(vec![
        M::up(MIGRATION_0001_INITIAL),
        M::up(MIGRATION_0002_PENDING_DELIVERY),
        M::up(MIGRATION_0003_QUERY_INDEXES),
    ]);
    migrations
        .to_latest(conn)
        .map_err(|err| SchedulerError::Storage(format!("apply scheduler.db migrations: {err}")))?;
    Ok(CURRENT_SCHEMA_VERSION)
}

fn create_pre_migration_backup(
    src: &Connection,
    db_path: &Path,
    from_version: u32,
    to_version: u32,
) -> Result<()> {
    let Some(file_name) = db_path.file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    if file_name.is_empty() || file_name == ":memory:" {
        return Ok(());
    }
    let parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let dest = parent.join(format!(
        "{file_name}.pre-migrate-v{from_version}-to-v{to_version}-{ts_ms}.db"
    ));
    let staging: PathBuf = parent.join(format!(
        ".{file_name}.pre-migrate-v{from_version}-to-v{to_version}-{ts_ms}.tmp"
    ));

    let result = (|| -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&staging)
                .map_err(|err| {
                    SchedulerError::Storage(format!(
                        "create pre-migration backup '{}': {err}",
                        staging.display()
                    ))
                })?;
        }
        let mut backup_conn = Connection::open(&staging).map_err(|err| {
            SchedulerError::Storage(format!(
                "open pre-migration backup '{}': {err}",
                staging.display()
            ))
        })?;
        let backup = Backup::new(src, &mut backup_conn).map_err(|err| {
            SchedulerError::Storage(format!("initialize pre-migration backup: {err}"))
        })?;
        backup
            .run_to_completion(BACKUP_PAGES_PER_STEP, BACKUP_STEP_PAUSE, None)
            .map_err(|err| {
                SchedulerError::Storage(format!("execute pre-migration backup: {err}"))
            })?;
        drop(backup);
        drop(backup_conn);
        fs::rename(&staging, &dest).map_err(|err| {
            SchedulerError::Storage(format!(
                "commit pre-migration backup '{}' -> '{}': {err}",
                staging.display(),
                dest.display()
            ))
        })?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result
}
