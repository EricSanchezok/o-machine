// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional SQLite schema migrations (`rusqlite_migration` / `PRAGMA user_version`) for
//! `todo.db`.

use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::contract::{Result, TodoError};

/// Current SQLite schema version of `todo.db`.
pub(crate) const CURRENT_SCHEMA_VERSION: u32 = 1;

const MIGRATION_0001_INITIAL: &str = r"
CREATE TABLE IF NOT EXISTS todo_meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bot_revisions (
    bot_id        TEXT PRIMARY KEY NOT NULL,
    last_revision INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS todo_lists (
    bot_id        TEXT PRIMARY KEY NOT NULL,
    goal          TEXT,
    revision      INTEGER NOT NULL,
    state         TEXT NOT NULL,
    updated_by    TEXT NOT NULL,
    has_blocked   INTEGER NOT NULL DEFAULT 0,
    next_item_id  INTEGER NOT NULL,
    items_json    TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_todo_lists_state_updated
    ON todo_lists (state, updated_at_ms DESC, bot_id DESC);

CREATE INDEX IF NOT EXISTS idx_todo_lists_blocked_updated
    ON todo_lists (has_blocked, updated_at_ms DESC, bot_id DESC);

CREATE TABLE IF NOT EXISTS todo_history (
    archive_id     TEXT PRIMARY KEY NOT NULL,
    bot_id         TEXT NOT NULL,
    reason         TEXT NOT NULL,
    updated_by     TEXT NOT NULL,
    goal           TEXT,
    revision       INTEGER NOT NULL,
    items_json     TEXT NOT NULL,
    created_at_ms  INTEGER NOT NULL,
    archived_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_todo_history_bot_archived
    ON todo_history (bot_id, archived_at_ms DESC, archive_id DESC);

CREATE INDEX IF NOT EXISTS idx_todo_history_archived
    ON todo_history (archived_at_ms DESC, archive_id DESC);
";

/// Applies all embedded migrations transactionally and returns the active schema version.
pub(crate) fn apply_migrations(conn: &mut Connection) -> Result<u32> {
    let migrations = Migrations::new(vec![M::up(MIGRATION_0001_INITIAL)]);
    migrations
        .to_latest(conn)
        .map_err(|err| TodoError::Storage(format!("apply todo.db migrations: {err}")))?;
    Ok(CURRENT_SCHEMA_VERSION)
}
