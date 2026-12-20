// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional SQLite schema migrations (`PRAGMA user_version`) powered by
//! `rusqlite_migration`.
//!
//! Declares the durable tables (`memory_meta`, `stream_cursors`, `episodes`, `entities`,
//! `entity_aliases`, `memories`, `memories_fts`, `memory_evidence`, `memory_edges`,
//! `bot_bank_acl`, `mental_models`, and `contact_memory_grants`) through ordered migrations.

use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::contract::{MemoryError, Result};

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

const MIGRATION_0002_CONTACT_MEMORY_GRANTS: &str = r"
CREATE TABLE contact_memory_grants (
    peer_machine_id TEXT NOT NULL,
    bank TEXT NOT NULL,
    available_from_relationship TEXT NOT NULL CHECK (available_from_relationship IN ('friend', 'family')),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (peer_machine_id, bank)
);

CREATE INDEX idx_contact_memory_grants_peer
    ON contact_memory_grants(peer_machine_id, bank);
";

const MIGRATION_LIST: &[M<'static>] = &[
    M::up(MIGRATION_0001_INITIAL),
    M::up(MIGRATION_0002_CONTACT_MEMORY_GRANTS),
];

/// Target SQLite `PRAGMA user_version` supported by this binary.
pub const TARGET_SCHEMA_VERSION: u32 = 2;

/// Returns the ordered schema migration catalog.
#[must_use]
pub const fn migrations() -> Migrations<'static> {
    Migrations::from_slice(MIGRATION_LIST)
}

/// Inspects `PRAGMA user_version`, rejects newer schemas to prevent corruption, and applies all
/// pending forward migrations atomically.
pub fn apply_migrations(conn: &mut Connection) -> Result<u32> {
    let current: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|err| MemoryError::Storage(format!("read PRAGMA user_version: {err}")))?;

    if current > TARGET_SCHEMA_VERSION {
        return Err(MemoryError::Storage(format!(
            "memory.db schema version {current} is newer than supported version {TARGET_SCHEMA_VERSION}"
        )));
    }

    migrations()
        .to_latest(conn)
        .map_err(|err| MemoryError::Storage(format!("apply sqlite migrations: {err}")))?;

    let applied: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|err| MemoryError::Storage(format!("verify PRAGMA user_version: {err}")))?;
    Ok(applied)
}
