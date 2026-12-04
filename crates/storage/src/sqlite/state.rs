// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQLite-backed [`StateStore`] providing linearizable JSON-structural `compare_and_set`
//! inside `BEGIN IMMEDIATE` transactions and `O(log N)` binary B-Tree prefix scans (immune to
//! `LIKE` wildcard metacharacters `_` and `%`).

use async_trait::async_trait;
use kernel::Result;
use kernel::store::StateStore;
use proto::Value;
use rusqlite::{OptionalExtension as _, params};

use crate::sqlite::codec::{map_json_err, map_sqlite_err, prefix_upper_bound, usize_to_i64_sat};
use crate::sqlite::db::SqliteDb;

/// Durable SQLite implementation of [`StateStore`].
#[derive(Debug, Clone)]
pub struct SqliteStateStore {
    db: SqliteDb,
}

impl SqliteStateStore {
    /// Creates a [`SqliteStateStore`] sharing `db`.
    #[must_use]
    pub fn new(db: SqliteDb) -> Self {
        Self { db }
    }
}

#[async_trait]
impl StateStore for SqliteStateStore {
    async fn get(&self, key: &str) -> Result<Option<Value>> {
        let key = key.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached("SELECT value_json FROM state WHERE key = ?1")
                    .map_err(|err| map_sqlite_err("prepare state get", &err))?;
                let raw: Option<String> = stmt
                    .query_row(params![key], |row| row.get(0))
                    .optional()
                    .map_err(|err| map_sqlite_err("query state get", &err))?;
                raw.as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .map_err(|err| map_json_err("deserialize state value", &err))
            })
            .await
    }

    async fn set(&self, key: &str, value: Value) -> Result<()> {
        let key = key.to_owned();
        let value_json = serde_json::to_string(&value)
            .map_err(|err| map_json_err("serialize state value", &err))?;
        self.db
            .write_tx(move |tx| {
                tx.execute(
                    "INSERT INTO state (key, value_json) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                    params![key, value_json],
                )
                .map_err(|err| map_sqlite_err("upsert state key", &err))?;
                Ok(())
            })
            .await
    }

    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> Result<bool> {
        let key = key.to_owned();
        let expected = expected.cloned();
        let next_json = serde_json::to_string(&next)
            .map_err(|err| map_json_err("serialize state cas next", &err))?;

        self.db
            .write_tx(move |tx| {
                let raw_cur: Option<String> = tx
                    .query_row(
                        "SELECT value_json FROM state WHERE key = ?1",
                        params![key],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("read state for cas", &err))?;
                let current: Option<Value> = raw_cur
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .map_err(|err| map_json_err("deserialize state cas current", &err))?;

                // Exact JSON structural equality (independent of serialized key order / spacing).
                if current.as_ref() != expected.as_ref() {
                    return Ok(false);
                }

                tx.execute(
                    "INSERT INTO state (key, value_json) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                    params![key, next_json],
                )
                .map_err(|err| map_sqlite_err("write state cas", &err))?;
                Ok(true)
            })
            .await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let key = key.to_owned();
        self.db
            .write_tx(move |tx| {
                tx.execute("DELETE FROM state WHERE key = ?1", params![key])
                    .map_err(|err| map_sqlite_err("delete state key", &err))?;
                Ok(())
            })
            .await
    }

    async fn scan_after(
        &self,
        prefix: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Value)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let prefix = prefix.to_owned();
        let after_key = after_key.map(str::to_owned);
        let upper = prefix_upper_bound(&prefix);
        let lim = usize_to_i64_sat(limit);

        self.db
            .read(move |conn| {
                let raw_rows: Vec<(String, String)> = match (prefix.is_empty(), upper, after_key) {
                    (true, _, None) => {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT key, value_json FROM state ORDER BY key ASC LIMIT ?1",
                            )
                            .map_err(|err| map_sqlite_err("prepare state scan all", &err))?;
                        collect_raw_pairs(&mut stmt, params![lim])?
                    }
                    (true, _, Some(after)) => {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT key, value_json FROM state
                                 WHERE key > ?1
                                 ORDER BY key ASC
                                 LIMIT ?2",
                            )
                            .map_err(|err| map_sqlite_err("prepare state scan all after", &err))?;
                        collect_raw_pairs(&mut stmt, params![after, lim])?
                    }
                    (false, Some(upper_bound), None) => {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT key, value_json FROM state
                                 WHERE key >= ?1 AND key < ?2
                                 ORDER BY key ASC
                                 LIMIT ?3",
                            )
                            .map_err(|err| map_sqlite_err("prepare state scan bounded", &err))?;
                        collect_raw_pairs(&mut stmt, params![prefix, upper_bound, lim])?
                    }
                    (false, Some(upper_bound), Some(after)) => {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT key, value_json FROM state
                                 WHERE key >= ?1 AND key > ?2 AND key < ?3
                                 ORDER BY key ASC
                                 LIMIT ?4",
                            )
                            .map_err(|err| {
                                map_sqlite_err("prepare state scan bounded after", &err)
                            })?;
                        collect_raw_pairs(&mut stmt, params![prefix, after, upper_bound, lim])?
                    }
                    (false, None, None) => {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT key, value_json FROM state
                                 WHERE key >= ?1
                                 ORDER BY key ASC
                                 LIMIT ?2",
                            )
                            .map_err(|err| map_sqlite_err("prepare state scan open", &err))?;
                        collect_raw_pairs(&mut stmt, params![prefix, lim])?
                    }
                    (false, None, Some(after)) => {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT key, value_json FROM state
                                 WHERE key >= ?1 AND key > ?2
                                 ORDER BY key ASC
                                 LIMIT ?3",
                            )
                            .map_err(|err| map_sqlite_err("prepare state scan open after", &err))?;
                        collect_raw_pairs(&mut stmt, params![prefix, after, lim])?
                    }
                };

                let mut out = Vec::with_capacity(raw_rows.len());
                for (k, raw_val) in raw_rows {
                    let val: Value = serde_json::from_str(&raw_val)
                        .map_err(|err| map_json_err("deserialize scanned state value", &err))?;
                    out.push((k, val));
                }
                Ok(out)
            })
            .await
    }
}

fn collect_raw_pairs(
    stmt: &mut rusqlite::CachedStatement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<(String, String)>> {
    let rows = stmt
        .query_map(params, |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|err| map_sqlite_err("query state scan", &err))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|err| map_sqlite_err("read state scan row", &err))?);
    }
    Ok(out)
}
