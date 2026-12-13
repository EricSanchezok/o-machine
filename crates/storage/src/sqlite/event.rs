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
    AppendOutcome, EventSearchFilter, EventStore, ForegroundCommit, ForegroundCommitFootprint,
    ForegroundCommitOutcome, ForegroundHead, NewEvent, PersistedChannelSummary, Timeline,
    matches_event_search_filter, summarize_passive_foreground_event,
};
use kernel::{KernelError, StoreErrorKind};
use proto::SourceId;
use proto::event::{Event, EventKind, EventStream, Source, expose_event_idempotency_key};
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
                let created = Event {
                    id,
                    stream: event.stream,
                    source: event.source,
                    kind: event.kind,
                    interrupted: event.interrupted,
                    idempotency_key,
                    reply_to: event.reply_to,
                    created_at,
                };
                if matches!(created.stream, EventStream::Foreground) {
                    let footprint = summarize_passive_foreground_event(&created);
                    let footprint_json = serde_json::to_string(&footprint)
                        .map_err(|err| map_json_err("serialize passive foreground footprint", &err))?;
                    let current_version = read_foreground_max_version(tx)?;
                    let next_version = current_version.checked_add(1).ok_or_else(|| {
                        KernelError::store(
                            StoreErrorKind::Internal,
                            "foreground commit version overflowed u64",
                        )
                    })?;
                    insert_foreground_commit_row(
                        tx,
                        next_version,
                        None,
                        id,
                        id,
                        &footprint_json,
                        created_at,
                    )?;
                }
                Ok(AppendOutcome::Created(created))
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

    async fn foreground_head(&self) -> Result<ForegroundHead> {
        self.db
            .read(|conn| {
                let row = conn
                    .query_row(
                        "SELECT version, last_event_id
                         FROM foreground_commits
                         ORDER BY version DESC
                         LIMIT 1",
                        [],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("query foreground_head", &err))?;
                Ok(match row {
                    Some((version, last_event_id)) => ForegroundHead {
                        version: i64_to_u64_sat(version),
                        last_event_id: i64_to_u64_sat(last_event_id),
                    },
                    None => ForegroundHead::default(),
                })
            })
            .await
    }

    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> Result<Vec<ForegroundCommit>> {
        if since_version >= i64::MAX.cast_unsigned() {
            return Ok(Vec::new());
        }
        let since = u64_to_i64_sat(since_version);
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT version, turn_id, first_event_id, last_event_id, footprint_json, committed_at
                         FROM foreground_commits
                         WHERE version > ?1
                         ORDER BY version ASC",
                    )
                    .map_err(|err| map_sqlite_err("prepare list_foreground_commits_since", &err))?;
                let rows = stmt
                    .query_map(params![since], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, i64>(5)?,
                        ))
                    })
                    .map_err(|err| map_sqlite_err("query list_foreground_commits_since", &err))?;
                let mut out = Vec::new();
                for item in rows {
                    let (version, turn_id, first_event_id, last_event_id, fp_json, committed_at) =
                        item.map_err(|err| map_sqlite_err("read foreground_commit row", &err))?;
                    let footprint: ForegroundCommitFootprint = serde_json::from_str(&fp_json)
                        .map_err(|err| map_json_err("deserialize foreground commit footprint", &err))?;
                    out.push(ForegroundCommit {
                        version: i64_to_u64_sat(version),
                        turn_id: turn_id.map(i64_to_u64_sat),
                        first_event_id: i64_to_u64_sat(first_event_id),
                        last_event_id: i64_to_u64_sat(last_event_id),
                        footprint,
                        committed_at,
                    });
                }
                Ok(out)
            })
            .await
    }

    async fn commit_foreground(
        &self,
        expected_version: u64,
        turn_id: Option<u64>,
        events: Vec<NewEvent>,
        footprint: ForegroundCommitFootprint,
    ) -> Result<ForegroundCommitOutcome> {
        if events.is_empty() {
            return Err(KernelError::InvalidArgument(
                "commit_foreground requires at least one Foreground event".to_owned(),
            ));
        }
        let mut prepared = Vec::with_capacity(events.len());
        for ev in events {
            if !matches!(ev.stream, EventStream::Foreground) {
                return Err(KernelError::InvalidArgument(
                    "commit_foreground only accepts EventStream::Foreground events".to_owned(),
                ));
            }
            let source_json = ev
                .source
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|err| map_json_err("serialize event source", &err))?;
            let kind_json = serde_json::to_string(&ev.kind)
                .map_err(|err| map_json_err("serialize event kind", &err))?;
            prepared.push((ev, source_json, kind_json));
        }
        let footprint_json = serde_json::to_string(&footprint)
            .map_err(|err| map_json_err("serialize foreground commit footprint", &err))?;
        let clock = Arc::clone(&self.clock);

        self.db
            .write_tx(move |tx| {
                let current_version = read_foreground_max_version(tx)?;
                if current_version != expected_version {
                    return Ok(ForegroundCommitOutcome::VersionConflict { current_version });
                }
                let next_version = expected_version.checked_add(1).ok_or_else(|| {
                    KernelError::store(
                        StoreErrorKind::Internal,
                        "foreground commit version overflowed u64",
                    )
                })?;

                let committed_at = clock.now_ms();
                let persisted = insert_foreground_event_batch(tx, prepared, committed_at)?;
                let first_event_id = persisted.first().map_or(0, |e| e.id);
                let last_event_id = persisted.last().map_or(0, |e| e.id);
                insert_foreground_commit_row(
                    tx,
                    next_version,
                    turn_id,
                    first_event_id,
                    last_event_id,
                    &footprint_json,
                    committed_at,
                )?;
                Ok(ForegroundCommitOutcome::Committed {
                    commit: ForegroundCommit {
                        version: next_version,
                        turn_id,
                        first_event_id,
                        last_event_id,
                        footprint,
                        committed_at,
                    },
                    events: persisted,
                })
            })
            .await
    }
}

fn insert_foreground_event_batch(
    tx: &rusqlite::Transaction<'_>,
    prepared: Vec<(NewEvent, Option<String>, String)>,
    committed_at: i64,
) -> Result<Vec<Event>> {
    let mut persisted = Vec::with_capacity(prepared.len());
    for (ev, source_json, kind_json) in prepared {
        let (stream_kind, stream_key) = encode_stream(&ev.stream);
        if let Some(idem_key) = ev.idempotency_key.as_deref() {
            let exists: i64 = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM events
                        WHERE stream_kind = ?1 AND stream_key = ?2 AND idempotency_key = ?3
                     )",
                    params![stream_kind, stream_key, idem_key],
                    |row| row.get(0),
                )
                .map_err(|err| map_sqlite_err("check commit_foreground idempotency", &err))?;
            if exists != 0 {
                return Err(KernelError::store(
                    StoreErrorKind::Conflict,
                    format!("duplicate foreground idempotency key '{idem_key}'"),
                ));
            }
        }

        let reply_to_i64 = ev.reply_to.map(u64_to_i64_sat);
        tx.execute(
            "INSERT INTO events
                (stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at, reply_to)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                stream_kind,
                stream_key,
                source_json,
                kind_json,
                i64::from(ev.interrupted),
                ev.idempotency_key.as_deref(),
                committed_at,
                reply_to_i64,
            ],
        )
        .map_err(|err| map_sqlite_err("insert foreground commit event", &err))?;

        let id = i64_to_u64_sat(tx.last_insert_rowid());
        let idempotency_key = expose_event_idempotency_key(
            &ev.stream,
            ev.source.as_ref(),
            ev.idempotency_key.as_deref(),
        );
        persisted.push(Event {
            id,
            stream: ev.stream,
            source: ev.source,
            kind: ev.kind,
            interrupted: ev.interrupted,
            idempotency_key,
            reply_to: ev.reply_to,
            created_at: committed_at,
        });
    }
    Ok(persisted)
}

fn read_foreground_max_version(tx: &rusqlite::Transaction<'_>) -> Result<u64> {
    let raw: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM foreground_commits",
            [],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("read foreground commit max version", &err))?;
    Ok(i64_to_u64_sat(raw))
}

fn insert_foreground_commit_row(
    tx: &rusqlite::Transaction<'_>,
    version: u64,
    turn_id: Option<u64>,
    first_event_id: u64,
    last_event_id: u64,
    footprint_json: &str,
    committed_at: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO foreground_commits
            (version, turn_id, first_event_id, last_event_id, footprint_json, committed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            u64_to_i64_sat(version),
            turn_id.map(u64_to_i64_sat),
            u64_to_i64_sat(first_event_id),
            u64_to_i64_sat(last_event_id),
            footprint_json,
            committed_at,
        ],
    )
    .map_err(|err| map_sqlite_err("insert foreground_commits row", &err))?;
    Ok(())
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
