// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQLite-backed [`EventStore`] providing strictly monotonic global IDs across all three
//! timelines (`Foreground`, `Bot`, `Channel`) and atomic per-stream idempotency deduplication.

use std::sync::Arc;

use async_trait::async_trait;
use kernel::Clock;
use kernel::Result;
use kernel::store::{
    AppendOutcome, EventSearchFilter, EventStore, NewEvent, PersistedChannelSummary, Timeline,
    matches_event_search_filter,
};
use kernel::{KernelError, StoreErrorKind};
use proto::SourceId;
use proto::event::{Event, EventKind, Source, expose_event_idempotency_key};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::sqlite::codec::{
    STREAM_CHANNEL, decode_stream, encode_stream, encode_timeline, i64_to_u64_sat, map_json_err,
    map_sqlite_err, u64_to_i64_sat, usize_to_i64_sat,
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
                            "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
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
                let reply_to_i64 = event.reply_to.map(u64_to_i64_sat);
                tx.execute(
                    "INSERT INTO events
                        (stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        stream_kind,
                        stream_key,
                        source_json,
                        kind_json,
                        i64::from(event.interrupted),
                        event.idempotency_key.as_deref(),
                        created_at,
                        reply_to_i64,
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
                    reply_to: event.reply_to,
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
                        "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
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
                            "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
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
                            "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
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
                        "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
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

    async fn search(
        &self,
        timeline: Timeline<'_>,
        filter: &EventSearchFilter,
    ) -> Result<Vec<Event>> {
        const SEARCH_BATCH_SIZE: i64 = 256;

        if filter.limit == 0 || filter.before_id == Some(0) {
            return Ok(Vec::new());
        }
        if let (Some(since), Some(until)) = (filter.since_ms, filter.until_ms)
            && since > until
        {
            return Ok(Vec::new());
        }
        let (stream_kind, stream_key) = encode_timeline(timeline);
        let stream_key = stream_key.to_owned();
        let filter_owned = filter.clone();
        let since_ms = filter.since_ms.unwrap_or(i64::MIN);
        let until_ms = filter.until_ms.unwrap_or(i64::MAX);
        let initial_before = filter
            .before_id
            .filter(|&id| id <= i64::MAX.cast_unsigned())
            .map(u64_to_i64_sat);

        self.db
            .read(move |conn| {
                let mut cursor_before = initial_before;
                let mut matched = Vec::with_capacity(filter_owned.limit.min(256));
                loop {
                    let batch = if let Some(bound) = cursor_before {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
                                 FROM events
                                 WHERE stream_kind = ?1 AND stream_key = ?2 AND id < ?3 AND created_at >= ?4 AND created_at <= ?5
                                 ORDER BY id DESC
                                 LIMIT ?6",
                            )
                            .map_err(|err| map_sqlite_err("prepare search bounded", &err))?;
                        collect_events(
                            &mut stmt,
                            params![
                                stream_kind,
                                stream_key,
                                bound,
                                since_ms,
                                until_ms,
                                SEARCH_BATCH_SIZE
                            ],
                        )?
                    } else {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to
                                 FROM events
                                 WHERE stream_kind = ?1 AND stream_key = ?2 AND created_at >= ?3 AND created_at <= ?4
                                 ORDER BY id DESC
                                 LIMIT ?5",
                            )
                            .map_err(|err| map_sqlite_err("prepare search latest", &err))?;
                        collect_events(
                            &mut stmt,
                            params![
                                stream_kind,
                                stream_key,
                                since_ms,
                                until_ms,
                                SEARCH_BATCH_SIZE
                            ],
                        )?
                    };

                    let batch_len = batch.len();
                    let oldest_id = batch.last().map(|ev| ev.id);
                    for ev in batch {
                        if matches_event_search_filter(&ev, &filter_owned) {
                            matched.push(ev);
                            if matched.len() >= filter_owned.limit {
                                break;
                            }
                        }
                    }
                    if matched.len() >= filter_owned.limit
                        || i64::try_from(batch_len).unwrap_or(0) < SEARCH_BATCH_SIZE
                    {
                        break;
                    }
                    let Some(next_bound) = oldest_id.filter(|&id| id > 0) else {
                        break;
                    };
                    cursor_before = Some(u64_to_i64_sat(next_bound));
                }
                matched.reverse();
                Ok(matched)
            })
            .await
    }

    async fn list_channels(&self, limit: usize) -> Result<Vec<PersistedChannelSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = usize_to_i64_sat(limit);
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT agg.stream_key, e.id, e.created_at, agg.cnt
                         FROM (
                             SELECT stream_key, MAX(id) AS last_id, COUNT(*) AS cnt
                             FROM events
                             WHERE stream_kind = ?1
                             GROUP BY stream_key
                         ) agg
                         JOIN events e ON e.id = agg.last_id
                         ORDER BY agg.last_id DESC, agg.stream_key ASC
                         LIMIT ?2",
                    )
                    .map_err(|err| map_sqlite_err("prepare list_channels", &err))?;
                let rows = stmt
                    .query_map(params![STREAM_CHANNEL, lim], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    })
                    .map_err(|err| map_sqlite_err("query list_channels", &err))?;
                let mut out = Vec::new();
                for item in rows {
                    let (raw_key, last_id, last_at, count) =
                        item.map_err(|err| map_sqlite_err("read list_channels row", &err))?;
                    let source_id = SourceId::new(raw_key.as_str()).map_err(|err| {
                        KernelError::store(
                            StoreErrorKind::Serialization,
                            format!("corrupt channel stream_key '{raw_key}': {err}"),
                        )
                    })?;
                    out.push(PersistedChannelSummary {
                        source_id,
                        last_event_id: i64_to_u64_sat(last_id),
                        last_event_at_ms: last_at,
                        event_count: i64_to_u64_sat(count),
                    });
                }
                Ok(out)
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
    reply_to: Option<i64>,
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
            reply_to: self.reply_to.map(i64_to_u64_sat),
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
        reply_to: row.get(8)?,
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
