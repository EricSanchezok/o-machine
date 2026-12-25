// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional SQLite schema migrations (`PRAGMA user_version`) powered by
//! `rusqlite_migration`, with consistent online SQLite pre-migration hot backups before upgrading
//! existing file-backed databases.
//!
//! - **v1**: Declares all 11 durable tables (`memory_meta`, `stream_cursors`, `episodes`, `entities`,
//!   `entity_aliases`, `memories`, `memories_fts`, `memory_evidence`, `memory_edges`,
//!   `bot_bank_acl`, `mental_models`).
//! - **v2**: Adds per-model `mental_models.max_bytes` (`INTEGER NOT NULL DEFAULT 2048`) and
//!   monotonic `mental_models.revision` (`INTEGER NOT NULL DEFAULT 0`), backfills default standing
//!   budgets (`self_private` `6 KiB`, `self_prefs` `2 KiB`), and performs one-time budget-guarded
//!   seeding of default standing models (`self_private`, `self_prefs`, `peer_profiles`).

use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{BuildHasher as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use rusqlite::backup::Backup;
use rusqlite_migration::{M, Migrations};
use tracing::info;

use crate::contract::{MemoryError, Result};

const BACKUP_PAGES_PER_STEP: i32 = 64;
const BACKUP_STEP_PAUSE: Duration = Duration::from_millis(2);
static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);

const MIGRATION_0001_INITIAL: &str = r"
CREATE TABLE memory_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE stream_cursors (
    stream_key        TEXT PRIMARY KEY,
    last_event_id     INTEGER NOT NULL,
    last_processed_ms INTEGER NOT NULL
);

CREATE TABLE episodes (
    id             TEXT PRIMARY KEY,
    stream_key     TEXT NOT NULL,
    bot_id         TEXT,
    channel_id     TEXT,
    start_event_id INTEGER NOT NULL,
    end_event_id   INTEGER NOT NULL,
    started_at_ms  INTEGER NOT NULL,
    ended_at_ms    INTEGER NOT NULL,
    summary        TEXT NOT NULL,
    tags_json      TEXT NOT NULL DEFAULT '[]',
    status         TEXT NOT NULL DEFAULT 'active',
    UNIQUE(stream_key, start_event_id, end_event_id)
);

CREATE INDEX idx_episodes_stream_span
    ON episodes(stream_key, start_event_id, end_event_id);

CREATE TABLE entities (
    id             TEXT PRIMARY KEY,
    canonical_name TEXT NOT NULL,
    kind           TEXT NOT NULL,
    summary        TEXT NOT NULL DEFAULT '',
    name_embedding BLOB,
    first_seen_ms  INTEGER NOT NULL,
    last_seen_ms   INTEGER NOT NULL,
    mention_count  INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX idx_entities_canonical
    ON entities(canonical_name, kind);

CREATE TABLE entity_aliases (
    alias_norm TEXT PRIMARY KEY,
    entity_id  TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
    raw_alias  TEXT NOT NULL
);

CREATE INDEX idx_entity_aliases_entity
    ON entity_aliases(entity_id);

CREATE TABLE memories (
    id               TEXT PRIMARY KEY,
    bank             TEXT NOT NULL,
    kind             TEXT NOT NULL,
    content          TEXT NOT NULL,
    content_norm     TEXT NOT NULL,
    tags_json        TEXT NOT NULL DEFAULT '[]',
    origin           TEXT NOT NULL,
    source_actor     TEXT NOT NULL,
    confidence       REAL NOT NULL DEFAULT 1.0,
    access_count     INTEGER NOT NULL DEFAULT 0,
    last_accessed_ms INTEGER,
    valid_from_ms    INTEGER,
    valid_to_ms      INTEGER,
    superseded_by    TEXT,
    ingested_at_ms   INTEGER NOT NULL,
    episode_id       TEXT REFERENCES episodes(id) ON DELETE SET NULL,
    stream_key       TEXT,
    start_event_id   INTEGER,
    end_event_id     INTEGER,
    embedding        BLOB
);

CREATE INDEX idx_memories_bank_active_ingested
    ON memories(bank, valid_to_ms, ingested_at_ms DESC);

CREATE INDEX idx_memories_bank_norm
    ON memories(bank, content_norm);

CREATE INDEX idx_memories_episode
    ON memories(episode_id);

CREATE INDEX idx_memories_stream_ingested
    ON memories(stream_key, ingested_at_ms DESC);

CREATE VIRTUAL TABLE memories_fts USING fts5(
    memory_id UNINDEXED,
    bank UNINDEXED,
    content_tokens,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE memory_entities (
    memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    entity_id TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
    PRIMARY KEY (memory_id, entity_id)
);

CREATE INDEX idx_memory_entities_entity
    ON memory_entities(entity_id);

CREATE TABLE memory_evidence (
    memory_id  TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    PRIMARY KEY (memory_id, episode_id)
);

CREATE TABLE memory_edges (
    src_id        TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    dst_id        TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    edge_kind     TEXT NOT NULL,
    weight        REAL NOT NULL DEFAULT 1.0,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (src_id, dst_id, edge_kind)
);

CREATE INDEX idx_memory_edges_dst
    ON memory_edges(dst_id, edge_kind);

CREATE TABLE bot_bank_acl (
    bot_id        TEXT NOT NULL,
    bank_pattern  TEXT NOT NULL,
    permission    TEXT NOT NULL,
    source        TEXT NOT NULL DEFAULT 'operator',
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (bot_id, bank_pattern)
);

CREATE TABLE mental_models (
    slug            TEXT PRIMARY KEY,
    bank_pattern    TEXT NOT NULL,
    exposure        TEXT NOT NULL,
    query_prompt    TEXT NOT NULL,
    compiled_md     TEXT NOT NULL DEFAULT '',
    content_sha256  TEXT NOT NULL DEFAULT '',
    source_ids_json TEXT NOT NULL DEFAULT '[]',
    dirty           INTEGER NOT NULL DEFAULT 1,
    updated_at_ms   INTEGER NOT NULL
);
";

const MIGRATION_0002_MENTAL_MODEL_BUDGETS_AND_PEERS: &str = r"
ALTER TABLE mental_models ADD COLUMN max_bytes INTEGER NOT NULL DEFAULT 2048;
ALTER TABLE mental_models ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;

UPDATE mental_models SET max_bytes = 6144 WHERE slug = 'self_private';
UPDATE mental_models SET max_bytes = 2048 WHERE slug = 'self_prefs';

INSERT OR IGNORE INTO mental_models
    (slug, bank_pattern, exposure, query_prompt, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms, max_bytes)
SELECT
    'self_private',
    'self/private',
    'foreground',
    'Synthesize a concise, factual personal profile and active project/life context for Foreground from private memories. Organize with short Markdown headings and bullet points; keep dates concrete and omit speculative chatter.',
    '',
    '',
    '[]',
    1,
    0,
    6144
WHERE (SELECT COALESCE(SUM(max_bytes), 0) FROM mental_models) + 6144 <= 16384;

INSERT OR IGNORE INTO mental_models
    (slug, bank_pattern, exposure, query_prompt, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms, max_bytes)
SELECT
    'self_prefs',
    'self/prefs',
    'both',
    'Synthesize concise standing user preferences, communication style, toolchain defaults, and workflow conventions shared across Foreground and specialist Bots. Use short Markdown bullets.',
    '',
    '',
    '[]',
    1,
    0,
    2048
WHERE (SELECT COALESCE(SUM(max_bytes), 0) FROM mental_models) + 2048 <= 16384;

INSERT OR IGNORE INTO mental_models
    (slug, bank_pattern, exposure, query_prompt, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms, max_bytes)
SELECT
    'peer_profiles',
    'peer/*',
    'foreground',
    'Synthesize concise, factual profiles of key people (such as family, friends, colleagues, and collaborators) grouped by person/bank from peer/* memories. Highlight each person''s role/relationship, preferences, active plans, upcoming dates/deadlines, and standing context; keep dates concrete and omit speculative chatter.',
    '',
    '',
    '[]',
    1,
    0,
    6144
WHERE (SELECT COALESCE(SUM(max_bytes), 0) FROM mental_models) + 6144 <= 16384;
";

const MIGRATION_LIST: &[M<'static>] = &[
    M::up(MIGRATION_0001_INITIAL),
    M::up(MIGRATION_0002_MENTAL_MODEL_BUDGETS_AND_PEERS),
];

/// Target SQLite `PRAGMA user_version` supported by this binary.
pub const TARGET_SCHEMA_VERSION: u32 = 2;

/// Returns the ordered schema migration catalog.
#[must_use]
pub const fn migrations() -> Migrations<'static> {
    Migrations::from_slice(MIGRATION_LIST)
}

/// Inspects `PRAGMA user_version`, rejects newer schemas to prevent corruption, creates a
/// consistent SQLite online hot backup before upgrading an existing file-backed database, and
/// applies all pending forward migrations atomically.
pub fn apply_migrations(conn: &mut Connection, db_path: &Path) -> Result<u32> {
    let current: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|err| MemoryError::Storage(format!("read PRAGMA user_version: {err}")))?;

    if current > TARGET_SCHEMA_VERSION {
        return Err(MemoryError::Storage(format!(
            "memory.db schema version {current} is newer than supported version {TARGET_SCHEMA_VERSION}"
        )));
    }

    let backup_path = if current > 0 && current < TARGET_SCHEMA_VERSION {
        create_pre_migration_backup(conn, db_path, current, TARGET_SCHEMA_VERSION)?
    } else {
        None
    };

    migrations().to_latest(conn).map_err(|err| {
        if let Some(ref backup) = backup_path {
            MemoryError::Storage(format!(
                "apply sqlite migrations (pre-migration backup preserved at '{}'): {err}",
                backup.display()
            ))
        } else {
            MemoryError::Storage(format!("apply sqlite migrations: {err}"))
        }
    })?;

    let applied: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|err| MemoryError::Storage(format!("verify PRAGMA user_version: {err}")))?;
    Ok(applied)
}

fn create_pre_migration_backup(
    src: &Connection,
    db_path: &Path,
    from_version: u32,
    to_version: u32,
) -> Result<Option<PathBuf>> {
    if db_path.as_os_str().is_empty() || db_path == Path::new(":memory:") {
        return Ok(None);
    }
    let Some(file_name) = db_path.file_name() else {
        return Err(MemoryError::Storage(format!(
            "cannot determine filename for pre-migration backup of '{}'",
            db_path.display()
        )));
    };
    if file_name.is_empty() || file_name == OsStr::new(":memory:") {
        return Ok(None);
    }

    let parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let pid = std::process::id();
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    hasher.write_u32(pid);
    let nonce = hasher.finish();

    let mut dest_name = OsString::from(file_name);
    dest_name.push(format!(
        ".pre-migrate-v{from_version}-to-v{to_version}-{ts_ms}-{pid}-{seq}.db"
    ));
    let dest = parent.join(dest_name);

    let mut staging_name = OsString::from(".");
    staging_name.push(file_name);
    staging_name.push(format!(
        ".pre-migrate-v{from_version}-to-v{to_version}-{ts_ms}.tmp.{pid}.{seq}.{nonce:016x}"
    ));
    let staging: PathBuf = parent.join(staging_name);

    let result = (|| -> Result<()> {
        let mut open_opts = fs::OpenOptions::new();
        open_opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            open_opts.mode(0o600);
        }
        open_opts.open(&staging).map_err(|err| {
            MemoryError::Storage(format!(
                "pre-create 0600 pre-migration backup staging '{}': {err}",
                staging.display()
            ))
        })?;

        let mut backup_conn = Connection::open(&staging).map_err(|err| {
            MemoryError::Storage(format!(
                "open pre-migration backup '{}': {err}",
                staging.display()
            ))
        })?;
        let backup = Backup::new(src, &mut backup_conn).map_err(|err| {
            MemoryError::Storage(format!("initialize pre-migration backup: {err}"))
        })?;
        backup
            .run_to_completion(BACKUP_PAGES_PER_STEP, BACKUP_STEP_PAUSE, None)
            .map_err(|err| MemoryError::Storage(format!("execute pre-migration backup: {err}")))?;
        drop(backup);
        drop(backup_conn);
        enforce_db_files_0600(&staging);
        fs::rename(&staging, &dest).map_err(|err| {
            MemoryError::Storage(format!(
                "commit pre-migration backup '{}' -> '{}': {err}",
                staging.display(),
                dest.display()
            ))
        })?;
        enforce_db_files_0600(&dest);
        Ok(())
    })();

    if result.is_err() {
        remove_sqlite_files(&staging);
    }
    result?;
    info!(
        from_version,
        to_version,
        backup_path = %dest.display(),
        "created pre-migration memory.db backup"
    );
    Ok(Some(dest))
}

fn remove_sqlite_files(base: &Path) {
    let _ = fs::remove_file(base);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = OsString::from(base.as_os_str());
        sidecar.push(suffix);
        let _ = fs::remove_file(PathBuf::from(sidecar));
    }
}

#[cfg(unix)]
fn enforce_db_files_0600(base: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    for suffix in ["", "-wal", "-shm"] {
        let mut path_os = OsString::from(base.as_os_str());
        path_os.push(suffix);
        let path = PathBuf::from(path_os);
        if path.exists() {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(not(unix))]
fn enforce_db_files_0600(_base: &Path) {}
