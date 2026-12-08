// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQLite-backed [`EventStore`] providing strictly monotonic global IDs across all three
//! timelines (`Foreground`, `Bot`, `Channel`) and atomic per-stream idempotency deduplication.

use std::sync::Arc;

use async_trait::async_trait;
use kernel::Clock;
use kernel::Result;
use kernel::store::{AppendOutcome, EventStore, NewEvent, Timeline};
use proto::event::{Event, EventKind, Source, expose_event_idempotency_key};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::sqlite::codec::{
    decode_stream, encode_stream, encode_timeline, i64_to_u64_sat, map_json_err, map_sqlite_err,
    u64_to_i64_sat, usize_to_i64_sat,
};
use crate::sqlite::db::SqliteDb;

/// Durable SQLite implementation of [`EventStore`].
#[derive(Clone)]
pub struct SqliteEventStore {
    db: SqliteDb,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for SqliteEventStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteEventStore")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

impl SqliteEventStore {
    /// Creates a [`SqliteEventStore`] sharing `db` and stamping events with `clock`.
    #[must_use]
    pub fn new(db: SqliteDb, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }
}

#[async_trait]
impl EventStore for SqliteEventStore {
    async fn append(&self, event: NewEvent) -> Result<AppendOutcome> {
        let clock = Arc::clone(&self.clock);
        let source_json = event
            .source
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|err| map_json_err("serialize event source", &err))?;
        let kind_json = serde_json::to_string(&event.kind)
            .map_err(|err| map_json_err("serialize event kind", &err))?;

        self.db
            .write_tx(move |tx| {
                let (stream_kind, stream_key) = encode_stream(&event.stream);
                if let Some(idem_key) = event.idempotency_key.as_deref() {
                    let existing = tx
                        .query_row(
                            "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at
                             FROM events
                             WHERE stream_kind = ?1 AND stream_key = ?2 AND idempotency_key = ?3",
                            params![stream_kind, stream_key, idem_key],
                            read_event_row,
                        )
                        .optional()
                        .map_err(|err| map_sqlite_err("lookup event idempotency key", &err))?;
                    if let Some(raw) = existing {
                        return Ok(AppendOutcome::Duplicate(raw.into_event()?));
                    }
                }

                let created_at = clock.now_ms();
                tx.execute(
                    "INSERT INTO events
                        (stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        stream_kind,
                        stream_key,
                        source_json,
                        kind_json,
                        i64::from(event.interrupted),
                        event.idempotency_key.as_deref(),
                        created_at,
                    ],
                )
                .map_err(|err| map_sqlite_err("insert event", &err))?;

                let id = i64_to_u64_sat(tx.last_insert_rowid());
                let idempotency_key = expose_event_idempotency_key(
                    &event.stream,
                    event.source.as_ref(),
                    event.idempotency_key.as_deref(),
                );
                Ok(AppendOutcome::Created(Event {
                    id,
                    stream: event.stream,
                    source: event.source,
                    kind: event.kind,
                    interrupted: event.interrupted,
                    idempotency_key,
                    created_at,
                }))
            })
            .await
    }

    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> Result<bool> {
        let (stream_kind, stream_key) = encode_timeline(timeline);
        let stream_key = stream_key.to_owned();
        let key = idempotency_key.to_owned();
        self.db
            .read(move |conn| {
                let exists: i64 = conn
                    .query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM events
                            WHERE stream_kind = ?1 AND stream_key = ?2 AND idempotency_key = ?3
                         )",
                        params![stream_kind, stream_key, key],
                        |row| row.get(0),
                    )
                    .map_err(|err| map_sqlite_err("check event idempotency key", &err))?;
                Ok(exists != 0)
            })
            .await
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> Result<Vec<Event>> {
        if limit == 0 || since_id >= i64::MAX.cast_unsigned() {
            return Ok(Vec::new());
        }
        let (stream_kind, stream_key) = encode_timeline(timeline);
        let stream_key = stream_key.to_owned();
        let since = u64_to_i64_sat(since_id);
        let lim = usize_to_i64_sat(limit);

        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at
                         FROM events
                         WHERE stream_kind = ?1 AND stream_key = ?2 AND id > ?3
                         ORDER BY id ASC
                         LIMIT ?4",
                    )
                    .map_err(|err| map_sqlite_err("prepare list_since", &err))?;
                collect_events(&mut stmt, params![stream_kind, stream_key, since, lim])
            })
            .await
    }

    async fn list_before(
        &self,
        timeline: Timeline<'_>,
        before_id: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Event>> {
        if limit == 0 || before_id == Some(0) {
            return Ok(Vec::new());
        }
        let (stream_kind, stream_key) = encode_timeline(timeline);
        let stream_key = stream_key.to_owned();
        let lim = usize_to_i64_sat(limit);
        let bounded = before_id.filter(|&id| id <= i64::MAX.cast_unsigned());

        self.db
            .read(move |conn| {
                let mut events = if let Some(bound) = bounded {
                    let before = u64_to_i64_sat(bound);
                    let mut stmt = conn
                        .prepare_cached(
                            "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at
                             FROM events
                             WHERE stream_kind = ?1 AND stream_key = ?2 AND id < ?3
                             ORDER BY id DESC
                             LIMIT ?4",
                        )
                        .map_err(|err| map_sqlite_err("prepare list_before", &err))?;
                    collect_events(&mut stmt, params![stream_kind, stream_key, before, lim])?
                } else {
                    let mut stmt = conn
                        .prepare_cached(
                            "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at
                             FROM events
                             WHERE stream_kind = ?1 AND stream_key = ?2
                             ORDER BY id DESC
                             LIMIT ?3",
                        )
                        .map_err(|err| map_sqlite_err("prepare list_before latest", &err))?;
                    collect_events(&mut stmt, params![stream_kind, stream_key, lim])?
                };
                events.reverse();
                Ok(events)
            })
            .await
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> Result<Vec<Event>> {
        if limit == 0 || start_id > end_id || start_id > i64::MAX.cast_unsigned() {
            return Ok(Vec::new());
        }
        let (stream_kind, stream_key) = encode_timeline(timeline);
        let stream_key = stream_key.to_owned();
        let start = u64_to_i64_sat(start_id);
        let end = u64_to_i64_sat(end_id);
        let lim = usize_to_i64_sat(limit);

        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at
                         FROM events
                         WHERE stream_kind = ?1 AND stream_key = ?2 AND id >= ?3 AND id <= ?4
                         ORDER BY id ASC
                         LIMIT ?5",
                    )
                    .map_err(|err| map_sqlite_err("prepare range", &err))?;
                collect_events(&mut stmt, params![stream_kind, stream_key, start, end, lim])
            })
            .await
    }
}

struct RawEventRow {
    id: i64,
    stream_kind: i64,
    stream_key: String,
    source_json: Option<String>,
    kind_json: String,
    interrupted: i64,
    idempotency_key: Option<String>,
    created_at: i64,
}

impl RawEventRow {
    fn into_event(self) -> Result<Event> {
        let stream = decode_stream(self.stream_kind, &self.stream_key)?;
        let source: Option<Source> = self
            .source_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|err| map_json_err("deserialize event source", &err))?;
        let kind: EventKind = serde_json::from_str(&self.kind_json)
            .map_err(|err| map_json_err("deserialize event kind", &err))?;
        let idempotency_key =
            expose_event_idempotency_key(&stream, source.as_ref(), self.idempotency_key.as_deref());
        Ok(Event {
            id: i64_to_u64_sat(self.id),
            stream,
            source,
            kind,
            interrupted: self.interrupted != 0,
            idempotency_key,
            created_at: self.created_at,
        })
    }
}

fn read_event_row(row: &Row<'_>) -> rusqlite::Result<RawEventRow> {
    Ok(RawEventRow {
        id: row.get(0)?,
        stream_kind: row.get(1)?,
        stream_key: row.get(2)?,
        source_json: row.get(3)?,
        kind_json: row.get(4)?,
        interrupted: row.get(5)?,
        idempotency_key: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn collect_events(
    stmt: &mut rusqlite::CachedStatement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<Event>> {
    let rows = stmt
        .query_map(params, read_event_row)
        .map_err(|err| map_sqlite_err("query events", &err))?;
    let mut out = Vec::new();
    for item in rows {
        let raw = item.map_err(|err| map_sqlite_err("read event row", &err))?;
        out.push(raw.into_event()?);
    }
    Ok(out)
}
