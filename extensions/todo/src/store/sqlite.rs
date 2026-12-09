// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-Writer / Multiple-Reader (SWMR) WAL SQLite implementation of [`TodoStore`], mirroring
//! `extensions/scheduler/src/store/sqlite.rs`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use deadpool_sqlite::{Config as PoolConfig, Hook, HookError, Pool, Runtime};
use proto::BotId;
use rand::RngExt as _;
use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior, params};
use tokio_rusqlite::Connection as AsyncWriterConnection;

use crate::contract::{
    ArchiveReason, Result, TodoArchiveRecord, TodoCounts, TodoError, TodoHistoryRequest, TodoItem,
    TodoList, TodoListRequest, TodoListState, clamp_list_limit,
};
use crate::store::migrations::apply_migrations;
use crate::store::{
    ArchiveOutcome, SaveListOutcome, StoreDiagnostics, TodoHistoryPage, TodoListPage, TodoStore,
};

const DEFAULT_READ_POOL_SIZE: usize = 4;
const DEFAULT_BUSY_TIMEOUT_MS: u32 = 5_000;
const WRITER_CACHE_KB: i64 = -4_000;
const READER_CACHE_KB: i64 = -2_000;

/// SWMR WAL SQLite store persisting `todo_meta`, `bot_revisions`, `todo_lists`, and `todo_history`.
#[derive(Clone)]
pub struct SqliteTodoStore {
    db_path: PathBuf,
    writer: AsyncWriterConnection,
    readers: Pool,
    schema_version: u32,
}

impl std::fmt::Debug for SqliteTodoStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteTodoStore")
            .field("db_path", &self.db_path)
            .field("schema_version", &self.schema_version)
            .finish_non_exhaustive()
    }
}

impl SqliteTodoStore {
    /// Opens or creates `todo.db` at `db_path`, enforces `0700`/`0600` Unix permissions,
    /// applies V1 migrations, and constructs the WAL reader pool.
    pub async fn open(db_path: impl Into<PathBuf>) -> Result<Self> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }

        let writer = AsyncWriterConnection::open(&db_path).await.map_err(|err| {
            TodoError::Storage(format!("open sqlite writer '{}': {err}", db_path.display()))
        })?;

        let schema_version = writer
            .call(move |conn| -> Result<u32> {
                configure_writer_connection(conn)?;
                apply_migrations(conn)
            })
            .await
            .map_err(map_writer_err)?;

        enforce_file_0600(&db_path);

        let readers = PoolConfig::new(&db_path)
            .builder(Runtime::Tokio1)
            .map_err(|err| TodoError::Storage(format!("create sqlite read pool builder: {err}")))?
            .max_size(DEFAULT_READ_POOL_SIZE)
            .post_create(Hook::async_fn(|conn, _| {
                Box::pin(async move {
                    conn.interact(configure_reader_connection)
                        .await
                        .map_err(|err| HookError::message(format!("reader hook interact: {err}")))?
                        .map_err(|err| HookError::message(err.to_string()))
                })
            }))
            .build()
            .map_err(|err| TodoError::Storage(format!("build sqlite read pool: {err}")))?;

        Ok(Self {
            db_path,
            writer,
            readers,
            schema_version,
        })
    }

    /// Gracefully closes the reader pool and writer connection.
    pub async fn close(self) -> Result<()> {
        self.readers.close();
        self.writer
            .close()
            .await
            .map_err(|err| TodoError::Storage(format!("close sqlite writer: {err}")))
    }

    async fn read<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = self
            .readers
            .get()
            .await
            .map_err(|err| TodoError::Storage(format!("acquire sqlite reader: {err}")))?;
        conn.interact(f)
            .await
            .map_err(|err| TodoError::Storage(format!("sqlite reader interact: {err}")))?
    }
}

#[async_trait]
impl TodoStore for SqliteTodoStore {
    async fn load_all_live(&self) -> Result<Vec<TodoList>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT bot_id, goal, revision, state, next_item_id, items_json, created_at_ms, updated_at_ms
                     FROM todo_lists
                     ORDER BY updated_at_ms DESC, bot_id DESC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], row_to_todo_list)
                .map_err(map_sql_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            rows.into_iter().collect()
        })
        .await
    }

    async fn get_live(&self, bot_id: &BotId) -> Result<Option<TodoList>> {
        let bot_id_str = bot_id.as_str().to_owned();
        self.read(move |conn| load_live_row(conn, &bot_id_str))
            .await
    }

    async fn replace_live(&self, mut list: TodoList, now_ms: i64) -> Result<SaveListOutcome> {
        self.writer
            .call(move |conn| -> Result<SaveListOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let bot_id_str = list.bot_id.as_str().to_owned();

                let existing = load_live_row(&tx, &bot_id_str)?;
                let archived_previous = if let Some(prev) = existing {
                    let archive = build_archive_record(&prev, ArchiveReason::Replaced, now_ms);
                    insert_archive_row(&tx, &archive)?;
                    Some(archive)
                } else {
                    None
                };

                let next_rev = bump_bot_revision(&tx, &bot_id_str)?;
                list.revision = next_rev;
                upsert_live_row(&tx, &list)?;

                tx.commit().map_err(map_sql_err)?;
                Ok(SaveListOutcome {
                    list,
                    archived_previous,
                })
            })
            .await
            .map_err(map_writer_err)
    }

    async fn update_live(&self, mut list: TodoList) -> Result<TodoList> {
        self.writer
            .call(move |conn| -> Result<TodoList> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let bot_id_str = list.bot_id.as_str().to_owned();

                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM todo_lists WHERE bot_id = ?1",
                        params![bot_id_str],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                if exists.is_none() {
                    return Err(TodoError::NotFound(format!(
                        "no active todo list for bot '{}'",
                        list.bot_id
                    )));
                }

                let next_rev = bump_bot_revision(&tx, &bot_id_str)?;
                list.revision = next_rev;
                upsert_live_row(&tx, &list)?;

                tx.commit().map_err(map_sql_err)?;
                Ok(list)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn transition_live_state(
        &self,
        bot_id: &BotId,
        expected: TodoListState,
        next: TodoListState,
        now_ms: i64,
    ) -> Result<Option<TodoList>> {
        let bot_id_str = bot_id.as_str().to_owned();
        self.writer
            .call(move |conn| -> Result<Option<TodoList>> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let changed = tx
                    .execute(
                        "UPDATE todo_lists SET state = ?1, updated_at_ms = ?2
                         WHERE bot_id = ?3 AND state = ?4",
                        params![next.as_str(), now_ms, bot_id_str, expected.as_str()],
                    )
                    .map_err(map_sql_err)?;
                let updated = if changed > 0 {
                    load_live_row(&tx, &bot_id_str)?
                } else {
                    None
                };
                tx.commit().map_err(map_sql_err)?;
                Ok(updated)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn archive_and_delete_live(
        &self,
        bot_id: &BotId,
        reason: ArchiveReason,
        now_ms: i64,
    ) -> Result<ArchiveOutcome> {
        let bot_id_str = bot_id.as_str().to_owned();
        self.writer
            .call(move |conn| -> Result<ArchiveOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                let existing = load_live_row(&tx, &bot_id_str)?;
                let archived = if let Some(prev) = existing {
                    let archive = build_archive_record(&prev, reason, now_ms);
                    insert_archive_row(&tx, &archive)?;
                    tx.execute(
                        "DELETE FROM todo_lists WHERE bot_id = ?1",
                        params![bot_id_str],
                    )
                    .map_err(map_sql_err)?;
                    Some(archive)
                } else {
                    None
                };
                tx.commit().map_err(map_sql_err)?;
                Ok(ArchiveOutcome { archived })
            })
            .await
            .map_err(map_writer_err)
    }

    async fn list_live(&self, req: &TodoListRequest) -> Result<TodoListPage> {
        let state = req.state;
        let bot_id = req.bot_id.as_ref().map(|b| b.as_str().to_owned());
        let limit = clamp_list_limit(req.limit);
        let cursor = match req.cursor.as_deref() {
            Some(raw) => Some(decode_cursor(raw)?),
            None => None,
        };

        self.read(move |conn| {
            let mut sql = String::from(
                "SELECT bot_id, goal, revision, state, next_item_id, items_json, created_at_ms, updated_at_ms
                 FROM todo_lists WHERE 1=1",
            );
            let mut bind: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(st) = state {
                sql.push_str(" AND state = ?");
                bind.push(rusqlite::types::Value::Text(st.as_str().to_owned()));
            }
            if let Some(bid) = bot_id {
                sql.push_str(" AND bot_id = ?");
                bind.push(rusqlite::types::Value::Text(bid));
            }
            if let Some((cursor_ts, cursor_id)) = cursor {
                sql.push_str(
                    " AND (updated_at_ms < ? OR (updated_at_ms = ? AND bot_id < ?))",
                );
                bind.push(rusqlite::types::Value::Integer(cursor_ts));
                bind.push(rusqlite::types::Value::Integer(cursor_ts));
                bind.push(rusqlite::types::Value::Text(cursor_id));
            }
            let fetch_limit = i64::try_from(limit + 1).unwrap_or(i64::MAX);
            sql.push_str(" ORDER BY updated_at_ms DESC, bot_id DESC LIMIT ?");
            bind.push(rusqlite::types::Value::Integer(fetch_limit));

            let mut stmt = conn.prepare(&sql).map_err(map_sql_err)?;
            let mut rows = stmt
                .query_map(rusqlite::params_from_iter(bind), row_to_todo_list)
                .map_err(map_sql_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(map_sql_err)?
                .into_iter()
                .collect::<Result<Vec<_>>>()?;

            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last()
                    .map(|last| encode_cursor(last.updated_at_ms, last.bot_id.as_str()))
            } else {
                None
            };

            Ok(TodoListPage {
                items: rows,
                next_cursor,
            })
        })
        .await
    }

    async fn list_history(&self, req: &TodoHistoryRequest) -> Result<TodoHistoryPage> {
        let bot_id = req.bot_id.as_ref().map(|b| b.as_str().to_owned());
        let reason = req.reason;
        let limit = clamp_list_limit(req.limit);
        let cursor = match req.cursor.as_deref() {
            Some(raw) => Some(decode_cursor(raw)?),
            None => None,
        };

        self.read(move |conn| {
            let mut sql = String::from(
                "SELECT archive_id, bot_id, reason, goal, revision, items_json, created_at_ms, archived_at_ms
                 FROM todo_history WHERE 1=1",
            );
            let mut bind: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(bid) = bot_id {
                sql.push_str(" AND bot_id = ?");
                bind.push(rusqlite::types::Value::Text(bid));
            }
            if let Some(r) = reason {
                sql.push_str(" AND reason = ?");
                bind.push(rusqlite::types::Value::Text(r.as_str().to_owned()));
            }
            if let Some((cursor_ts, cursor_id)) = cursor {
                sql.push_str(
                    " AND (archived_at_ms < ? OR (archived_at_ms = ? AND archive_id < ?))",
                );
                bind.push(rusqlite::types::Value::Integer(cursor_ts));
                bind.push(rusqlite::types::Value::Integer(cursor_ts));
                bind.push(rusqlite::types::Value::Text(cursor_id));
            }
            let fetch_limit = i64::try_from(limit + 1).unwrap_or(i64::MAX);
            sql.push_str(" ORDER BY archived_at_ms DESC, archive_id DESC LIMIT ?");
            bind.push(rusqlite::types::Value::Integer(fetch_limit));

            let mut stmt = conn.prepare(&sql).map_err(map_sql_err)?;
            let mut rows = stmt
                .query_map(rusqlite::params_from_iter(bind), row_to_archive_record)
                .map_err(map_sql_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(map_sql_err)?
                .into_iter()
                .collect::<Result<Vec<_>>>()?;

            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last()
                    .map(|last| encode_cursor(last.archived_at_ms, &last.archive_id))
            } else {
                None
            };

            Ok(TodoHistoryPage {
                items: rows,
                next_cursor,
            })
        })
        .await
    }

    async fn counts(&self) -> Result<TodoCounts> {
        self.read(|conn| {
            let mut counts = TodoCounts::default();
            let mut stmt = conn
                .prepare("SELECT state, COUNT(*) FROM todo_lists GROUP BY state")
                .map_err(map_sql_err)?;
            let pairs = stmt
                .query_map([], |row| {
                    let st: String = row.get(0)?;
                    let cnt: i64 = row.get(1)?;
                    Ok((st, cnt))
                })
                .map_err(map_sql_err)?;
            for entry in pairs {
                let (state_str, cnt) = entry.map_err(map_sql_err)?;
                let cnt_u64 = u64::try_from(cnt).unwrap_or(0);
                match state_str.as_str() {
                    "active" => counts.active = cnt_u64,
                    "paused" => counts.paused = cnt_u64,
                    "completed" => counts.completed = cnt_u64,
                    _ => {}
                }
            }
            let archived: i64 = conn
                .query_row("SELECT COUNT(*) FROM todo_history", [], |row| row.get(0))
                .map_err(map_sql_err)?;
            counts.archived = u64::try_from(archived).unwrap_or(0);
            Ok(counts)
        })
        .await
    }

    async fn prune_history_before(&self, cutoff_ms: i64) -> Result<u64> {
        self.writer
            .call(move |conn| -> Result<u64> {
                let deleted = conn
                    .execute(
                        "DELETE FROM todo_history WHERE archived_at_ms < ?1",
                        params![cutoff_ms],
                    )
                    .map_err(map_sql_err)?;
                Ok(u64::try_from(deleted).unwrap_or(0))
            })
            .await
            .map_err(map_writer_err)
    }

    async fn diagnostics(&self) -> Result<StoreDiagnostics> {
        let schema_version = self.schema_version;
        let db_path = self.db_path.clone();
        self.read(move |conn| {
            let _: i64 = conn
                .query_row("SELECT 1", [], |row| row.get(0))
                .map_err(map_sql_err)?;
            let db_size_bytes = fs::metadata(&db_path).map_or(0, |m| m.len());
            Ok(StoreDiagnostics {
                schema_version,
                db_size_bytes,
            })
        })
        .await
    }
}

fn bump_bot_revision(conn: &Connection, bot_id: &str) -> Result<u64> {
    let current: Option<i64> = conn
        .query_row(
            "SELECT last_revision FROM bot_revisions WHERE bot_id = ?1",
            params![bot_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let next = current
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0)
        .saturating_add(1);
    let next_i64 = i64::try_from(next).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO bot_revisions (bot_id, last_revision) VALUES (?1, ?2)
         ON CONFLICT(bot_id) DO UPDATE SET last_revision = excluded.last_revision",
        params![bot_id, next_i64],
    )
    .map_err(map_sql_err)?;
    Ok(next)
}

fn upsert_live_row(conn: &Connection, list: &TodoList) -> Result<()> {
    let items_json = serde_json::to_string(&list.items)
        .map_err(|err| TodoError::Storage(format!("serialize todo items: {err}")))?;
    let rev_i64 = i64::try_from(list.revision).unwrap_or(i64::MAX);
    let next_id_i64 = i64::from(list.next_item_id);
    conn.execute(
        "INSERT INTO todo_lists (
            bot_id, goal, revision, state, next_item_id, items_json, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(bot_id) DO UPDATE SET
            goal = excluded.goal,
            revision = excluded.revision,
            state = excluded.state,
            next_item_id = excluded.next_item_id,
            items_json = excluded.items_json,
            created_at_ms = excluded.created_at_ms,
            updated_at_ms = excluded.updated_at_ms",
        params![
            list.bot_id.as_str(),
            list.goal.as_deref(),
            rev_i64,
            list.state.as_str(),
            next_id_i64,
            items_json,
            list.created_at_ms,
            list.updated_at_ms,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

fn insert_archive_row(conn: &Connection, record: &TodoArchiveRecord) -> Result<()> {
    let items_json = serde_json::to_string(&record.items)
        .map_err(|err| TodoError::Storage(format!("serialize archived todo items: {err}")))?;
    let rev_i64 = i64::try_from(record.revision).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO todo_history (
            archive_id, bot_id, reason, goal, revision, items_json, created_at_ms, archived_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            &record.archive_id,
            record.bot_id.as_str(),
            record.reason.as_str(),
            record.goal.as_deref(),
            rev_i64,
            items_json,
            record.created_at_ms,
            record.archived_at_ms,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

fn load_live_row(conn: &Connection, bot_id: &str) -> Result<Option<TodoList>> {
    let row = conn
        .query_row(
            "SELECT bot_id, goal, revision, state, next_item_id, items_json, created_at_ms, updated_at_ms
             FROM todo_lists WHERE bot_id = ?1",
            params![bot_id],
            row_to_todo_list,
        )
        .optional()
        .map_err(map_sql_err)?;
    row.transpose()
}

fn row_to_todo_list(row: &Row<'_>) -> rusqlite::Result<Result<TodoList>> {
    let bot_id_raw: String = row.get(0)?;
    let goal: Option<String> = row.get(1)?;
    let revision_raw: i64 = row.get(2)?;
    let state_raw: String = row.get(3)?;
    let next_item_id_raw: i64 = row.get(4)?;
    let items_json: String = row.get(5)?;
    let created_at_ms: i64 = row.get(6)?;
    let updated_at_ms: i64 = row.get(7)?;

    Ok((|| {
        let bot_id = BotId::new(bot_id_raw)
            .map_err(|err| TodoError::Storage(format!("corrupt bot_id in todo_lists: {err}")))?;
        let revision = u64::try_from(revision_raw).unwrap_or(1);
        let state = TodoListState::parse(&state_raw)?;
        let next_item_id = u32::try_from(next_item_id_raw).unwrap_or(1);
        let items: Vec<TodoItem> = serde_json::from_str(&items_json)
            .map_err(|err| TodoError::Storage(format!("corrupt items_json: {err}")))?;
        Ok(TodoList {
            bot_id,
            goal,
            revision,
            state,
            next_item_id,
            items,
            created_at_ms,
            updated_at_ms,
        })
    })())
}

fn row_to_archive_record(row: &Row<'_>) -> rusqlite::Result<Result<TodoArchiveRecord>> {
    let archive_id: String = row.get(0)?;
    let bot_id_raw: String = row.get(1)?;
    let reason_raw: String = row.get(2)?;
    let goal: Option<String> = row.get(3)?;
    let revision_raw: i64 = row.get(4)?;
    let items_json: String = row.get(5)?;
    let created_at_ms: i64 = row.get(6)?;
    let archived_at_ms: i64 = row.get(7)?;

    Ok((|| {
        let bot_id = BotId::new(bot_id_raw)
            .map_err(|err| TodoError::Storage(format!("corrupt bot_id in todo_history: {err}")))?;
        let reason = ArchiveReason::parse(&reason_raw)?;
        let revision = u64::try_from(revision_raw).unwrap_or(1);
        let items: Vec<TodoItem> = serde_json::from_str(&items_json)
            .map_err(|err| TodoError::Storage(format!("corrupt archive items_json: {err}")))?;
        Ok(TodoArchiveRecord {
            archive_id,
            bot_id,
            reason,
            goal,
            revision,
            items,
            created_at_ms,
            archived_at_ms,
        })
    })())
}

fn build_archive_record(
    list: &TodoList,
    reason: ArchiveReason,
    archived_at_ms: i64,
) -> TodoArchiveRecord {
    TodoArchiveRecord {
        archive_id: generate_archive_id(),
        bot_id: list.bot_id.clone(),
        reason,
        goal: list.goal.clone(),
        revision: list.revision,
        items: list.items.clone(),
        created_at_ms: list.created_at_ms,
        archived_at_ms,
    }
}

fn generate_archive_id() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill(&mut bytes);
    let mut out = String::with_capacity(20);
    out.push_str("tda_");
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn encode_cursor(ts_ms: i64, id: &str) -> String {
    format!("{ts_ms}:{id}")
}

fn decode_cursor(raw: &str) -> Result<(i64, String)> {
    let Some((ts_str, id)) = raw.split_once(':') else {
        return Err(TodoError::InvalidArgument(format!(
            "invalid pagination cursor '{raw}'"
        )));
    };
    let ts = ts_str.parse::<i64>().map_err(|_| {
        TodoError::InvalidArgument(format!("invalid timestamp in pagination cursor '{raw}'"))
    })?;
    if id.is_empty() {
        return Err(TodoError::InvalidArgument(format!(
            "invalid id in pagination cursor '{raw}'"
        )));
    }
    Ok((ts, id.to_owned()))
}

fn configure_writer_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS};
         PRAGMA cache_size = {WRITER_CACHE_KB};"
    ))
    .map_err(map_sql_err)
}

fn configure_reader_connection(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS};
         PRAGMA cache_size = {READER_CACHE_KB};"
    ))
    .map_err(map_sql_err)
}

fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|err| {
        TodoError::Storage(format!("create directory '{}': {err}", dir.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn enforce_file_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if path.exists() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[allow(clippy::needless_pass_by_value)]
fn map_sql_err(err: rusqlite::Error) -> TodoError {
    TodoError::Storage(err.to_string())
}

fn map_writer_err(err: tokio_rusqlite::Error<TodoError>) -> TodoError {
    match err {
        tokio_rusqlite::Error::Error(inner) => inner,
        other => TodoError::Storage(other.to_string()),
    }
}
