// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative, transactional SQLite schema migrations powered by `rusqlite_migration`
//! (`PRAGMA user_version`), using `STRICT` tables and targeted indexes for all five stores.

use rusqlite_migration::{M, Migrations};

const MIGRATION_001_INITIAL: &str = r"
CREATE TABLE events (
    id              INTEGER PRIMARY KEY,
    stream_kind     INTEGER NOT NULL,
    stream_key      TEXT    NOT NULL,
    source_json     TEXT,
    kind_json       TEXT    NOT NULL,
    interrupted     INTEGER NOT NULL DEFAULT 0,
    idempotency_key TEXT,
    created_at      INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_events_stream_id
    ON events (stream_kind, stream_key, id);

CREATE UNIQUE INDEX idx_events_stream_idem
    ON events (stream_kind, stream_key, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE bots (
    id                      TEXT    PRIMARY KEY,
    name                    TEXT    NOT NULL,
    role                    TEXT    NOT NULL,
    instructions            TEXT,
    status                  TEXT    NOT NULL,
    status_note             TEXT,
    compacted_through_id    INTEGER NOT NULL DEFAULT 0,
    compacted_summary       TEXT,
    anchor_event_id         INTEGER,
    anchor_json             TEXT,
    usage_calls             INTEGER NOT NULL DEFAULT 0,
    usage_input_tokens      INTEGER NOT NULL DEFAULT 0,
    usage_cached_read       INTEGER NOT NULL DEFAULT 0,
    usage_cached_write      INTEGER NOT NULL DEFAULT 0,
    usage_output_tokens     INTEGER NOT NULL DEFAULT 0,
    usage_reasoning_tokens  INTEGER NOT NULL DEFAULT 0,
    usage_cost_usd          REAL    NOT NULL DEFAULT 0.0,
    created_at              INTEGER NOT NULL,
    updated_at              INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_bots_updated_id
    ON bots (updated_at DESC, id DESC);

CREATE INDEX idx_bots_active_status_updated
    ON bots (status, updated_at DESC, id DESC)
    WHERE status != 'closed';

CREATE TABLE state (
    key        TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
) STRICT;

CREATE TABLE blobs (
    id              TEXT    PRIMARY KEY,
    mime            TEXT    NOT NULL,
    name            TEXT,
    size_bytes      INTEGER NOT NULL,
    pinned          INTEGER NOT NULL DEFAULT 0,
    last_touched_at INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_blobs_ephemeral_touched
    ON blobs (last_touched_at)
    WHERE pinned = 0;

CREATE TABLE telemetry_metrics (
    seq           INTEGER PRIMARY KEY,
    created_at    INTEGER NOT NULL,
    snapshot_json TEXT    NOT NULL
) STRICT;

CREATE INDEX idx_telemetry_metrics_time
    ON telemetry_metrics (created_at, seq);

CREATE TABLE telemetry_usage (
    seq                 INTEGER PRIMARY KEY,
    created_at          INTEGER NOT NULL,
    caller              TEXT    NOT NULL,
    model               TEXT    NOT NULL,
    vendor              TEXT    NOT NULL,
    input_tokens        INTEGER NOT NULL,
    cached_read_tokens  INTEGER NOT NULL,
    cached_write_tokens INTEGER NOT NULL,
    output_tokens       INTEGER NOT NULL,
    reasoning_tokens    INTEGER NOT NULL,
    cost_usd            REAL,
    cost_usd_sanitized  REAL    NOT NULL,
    ttft_ms             INTEGER,
    latency_ms          INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_telemetry_usage_time
    ON telemetry_usage (created_at, seq);

CREATE INDEX idx_telemetry_usage_caller_time
    ON telemetry_usage (caller, created_at, seq);

CREATE TABLE telemetry_traces (
    seq          INTEGER PRIMARY KEY,
    created_at   INTEGER NOT NULL,
    kind         TEXT    NOT NULL,
    payload_json TEXT    NOT NULL
) STRICT;

CREATE INDEX idx_telemetry_traces_time
    ON telemetry_traces (created_at, seq);

CREATE INDEX idx_telemetry_traces_kind_time
    ON telemetry_traces (kind, created_at, seq);
";

const MIGRATION_LIST: &[M<'static>] = &[M::up(MIGRATION_001_INITIAL)];

/// Returns the authoritative ordered SQLite schema migrations (`PRAGMA user_version`).
#[must_use]
pub const fn migrations() -> Migrations<'static> {
    Migrations::from_slice(MIGRATION_LIST)
}
