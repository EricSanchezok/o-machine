// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative, transactional SQLite forward schema migrations powered by `rusqlite_migration`
//! (`PRAGMA user_version`), organized as standalone numbered `.sql` files under `sql/`.
//!
//! ## Evolution Discipline
//! - Fast O(1) DDL changes (`CREATE TABLE`, `ALTER TABLE ADD COLUMN ... DEFAULT <const>`, new
//!   targeted indexes on small tables) belong here as immutable numbered files (`0002_*.sql`, …).
//! - Slow O(N) data backfills or table rewrites MUST NOT block startup here: enqueue a resumable
//!   row in `background_migrations` and process it asynchronously via
//!   [`crate::sqlite::background::BackgroundMigrationRunner`].
//! - JSON payload changes (`events.kind_json`, `state.value_json`) belong to read-time upcasters
//!   in the domain crates (`proto::compat` / `kernel`) rather than rewriting historical rows.
//! - Opening a database with `PRAGMA user_version > TARGET_SCHEMA_VERSION` fails fast to prevent
//!   an older binary from corrupting a newer schema.
//! - Before upgrading an existing database (`0 < from < to`) when `backup_dir` is provided, a
//!   consistent SQLite online hot backup is written to `<backup_dir>/pre-migrate-v<from>-to-v<to>-<ms>.db`.

use std::path::{Path, PathBuf};

use kernel::{KernelError, Result, StoreErrorKind};
use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::sqlite::db::backup_connection_sync;

const MIGRATION_LIST: &[M<'static>] = &[
    M::up(include_str!("sql/0001_initial.sql")),
    M::up(include_str!("sql/0002_bot_labels_and_model.sql")),
    M::up(include_str!("sql/0003_event_reply_to.sql")),
];

/// Target SQLite `PRAGMA user_version` expected by this binary.
pub const TARGET_SCHEMA_VERSION: usize = MIGRATION_LIST.len();

/// Classification of an opened SQLite database's `PRAGMA user_version` relative to a target version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaVersionState {
    /// Brand-new database (`PRAGMA user_version = 0`) ready for initial schema creation.
    Fresh,
    /// Database already matches the target schema version.
    Current {
        /// Active `PRAGMA user_version`.
        version: usize,
    },
    /// Existing database requires forward migration from `from` to `to`.
    UpgradeNeeded {
        /// Existing on-disk `PRAGMA user_version` (`> 0`).
        from: usize,
        /// Target binary `PRAGMA user_version`.
        to: usize,
    },
    /// Database was created or upgraded by a newer binary than this process supports.
    TooNew {
        /// On-disk `PRAGMA user_version`.
        found: usize,
        /// Maximum version supported by this binary.
        supported: usize,
    },
}

/// Summary of the startup migration check/execution performed when opening a [`crate::sqlite::SqliteDb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOutcome {
    /// On-disk `PRAGMA user_version` observed before migration (`0` for a fresh database).
    pub from_version: usize,
    /// On-disk `PRAGMA user_version` after migration.
    pub to_version: usize,
    /// Path to the consistent pre-migration hot backup if an existing database was upgraded.
    pub backup_path: Option<PathBuf>,
}

impl MigrationOutcome {
    /// Returns `true` when an existing database (`from_version > 0`) was upgraded to a newer schema.
    #[inline]
    #[must_use]
    pub const fn upgraded_existing(&self) -> bool {
        self.from_version > 0 && self.to_version > self.from_version
    }
}

/// Returns the authoritative ordered SQLite schema migrations (`PRAGMA user_version`).
#[must_use]
pub const fn migrations() -> Migrations<'static> {
    Migrations::from_slice(MIGRATION_LIST)
}

/// Inspects `PRAGMA user_version` on `conn` relative to [`TARGET_SCHEMA_VERSION`].
pub fn inspect_schema_version(conn: &Connection) -> Result<SchemaVersionState> {
    inspect_schema_version_against(conn, TARGET_SCHEMA_VERSION)
}

/// Inspects `PRAGMA user_version` on `conn` relative to an explicit `target_version`.
pub fn inspect_schema_version_against(
    conn: &Connection,
    target_version: usize,
) -> Result<SchemaVersionState> {
    let raw: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("read sqlite PRAGMA user_version: {err}"),
            )
        })?;
    let current = usize::try_from(raw).map_err(|_| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("invalid negative sqlite PRAGMA user_version: {raw}"),
        )
    })?;
    Ok(if current == 0 {
        SchemaVersionState::Fresh
    } else if current == target_version {
        SchemaVersionState::Current { version: current }
    } else if current < target_version {
        SchemaVersionState::UpgradeNeeded {
            from: current,
            to: target_version,
        }
    } else {
        SchemaVersionState::TooNew {
            found: current,
            supported: target_version,
        }
    })
}

/// Enforces downgrade protection, creates a consistent online hot backup in `backup_dir` before
/// upgrading any existing database (`0 < from < to`), and applies [`migrations()`] transactionally.
pub fn apply_migrations_with_safety(
    conn: &mut Connection,
    backup_dir: Option<&Path>,
    now_ms: i64,
) -> Result<MigrationOutcome> {
    let migration_set = migrations();
    apply_migrations_with_safety_for(
        conn,
        &migration_set,
        TARGET_SCHEMA_VERSION,
        backup_dir,
        now_ms,
    )
}

/// Parameterized variant of [`apply_migrations_with_safety`] accepting an explicit migration set
/// and target version (used both internally and by deterministic cross-version upgrade tests).
pub fn apply_migrations_with_safety_for(
    conn: &mut Connection,
    migration_set: &Migrations<'_>,
    target_version: usize,
    backup_dir: Option<&Path>,
    now_ms: i64,
) -> Result<MigrationOutcome> {
    let state = inspect_schema_version_against(conn, target_version)?;
    let (from_version, backup_path) = match state {
        SchemaVersionState::TooNew { found, supported } => {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                format!(
                    "SQLite schema version v{found} is newer than this binary supports \
                     (v{supported}); refusing to open database to prevent corruption — please upgrade oms"
                ),
            ));
        }
        SchemaVersionState::Current { version } => {
            return Ok(MigrationOutcome {
                from_version: version,
                to_version: version,
                backup_path: None,
            });
        }
        SchemaVersionState::Fresh => (0, None),
        SchemaVersionState::UpgradeNeeded { from, to } => {
            let backup_path = if let Some(dir) = backup_dir {
                let ts = now_ms.max(0);
                let filename = format!("pre-migrate-v{from}-to-v{to}-{ts}.db");
                let dest = dir.join(filename);
                backup_connection_sync(conn, &dest)?;
                Some(dest)
            } else {
                None
            };
            (from, backup_path)
        }
    };

    migration_set.to_latest(conn).map_err(|err| {
        let backup_hint = backup_path.as_ref().map_or_else(String::new, |path| {
            format!(" (pre-migration backup preserved at '{}')", path.display())
        });
        KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "apply sqlite migrations v{from_version} -> v{target_version}: {err}{backup_hint}"
            ),
        )
    })?;

    Ok(MigrationOutcome {
        from_version,
        to_version: target_version,
        backup_path,
    })
}
