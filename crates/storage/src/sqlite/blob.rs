// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! TOCTOU-free [`BlobStore`] composing SQLite ACID metadata (`blobs` table) with local sharded
//! content-addressed filesystem payloads ([`FsBlobCas`]).
//!
//! # Crash & Concurrency Invariants
//! - **Data-first writes**: `put` writes payload bytes off the writer thread via [`FsBlobCas`],
//!   then verifies file presence on the single writer thread before committing SQLite metadata
//!   (re-materializing only in the rare race where a concurrent `sweep_expired` removed the exact
//!   same digest in the microsecond window between disk write and SQLite commit).
//! - **Metadata-first sweeps**: `sweep_expired` deletes expired unpinned rows inside `BEGIN
//!   IMMEDIATE`, commits, and removes the returned files while still serialized on the single
//!   writer thread — preventing any concurrent `put`/`pin` from creating a dangling blob row.
//! - **True bounded range reads**: `get_range` verifies metadata in SQLite and reads only the
//!   requested `[offset, offset + limit)` window via `seek + take`.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use kernel::Clock;
use kernel::store::{BlobMeta, BlobStore, BlobWriter};
use kernel::{KernelError, Result, StoreErrorKind};
use proto::event::BlobData;
use proto::{BlobId, Bytes};
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};

use crate::digest::content_blob_id;
use crate::fs::{FsBlobCas, StagedBlobWrite};
use crate::sqlite::codec::{i64_to_u64_sat, map_sqlite_err, prefix_upper_bound, u64_to_i64_sat};
use crate::sqlite::db::SqliteDb;

/// Durable `sqlite + fs` implementation of [`BlobStore`].
#[derive(Clone)]
pub struct SqliteFsBlobStore {
    db: SqliteDb,
    cas: FsBlobCas,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for SqliteFsBlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteFsBlobStore")
            .field("db", &self.db)
            .field("cas", &self.cas)
            .finish_non_exhaustive()
    }
}

impl SqliteFsBlobStore {
    /// Creates a [`SqliteFsBlobStore`] coordinating SQLite metadata in `db` with disk payloads in `cas`.
    #[must_use]
    pub fn new(db: SqliteDb, cas: FsBlobCas, clock: Arc<dyn Clock>) -> Self {
        Self { db, cas, clock }
    }
}

fn validate_pin_owner(owner: &str) -> Result<String> {
    let trimmed = owner.trim();
    if trimmed.is_empty() {
        return Err(KernelError::InvalidArgument(
            "blob pin owner must not be empty".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

#[async_trait]
impl BlobStore for SqliteFsBlobStore {
    async fn put(&self, data: BlobData) -> Result<BlobId> {
        let id = content_blob_id(&data.bytes);
        let size_bytes = u64::try_from(data.bytes.len()).unwrap_or(u64::MAX);
        let bytes = data.bytes;

        // Stage and persist immutable payload bytes off the SQLite writer thread first.
        self.cas.write_if_absent(id.clone(), bytes.clone()).await?;

        let now_ms = self.clock.now_ms();
        let cas = self.cas.clone();
        let ret_id = id.clone();
        self.db
            .write_conn(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| map_sqlite_err("begin blob put transaction", &err))?;

                // Close the rare TOCTOU window if `sweep_expired` deleted this exact digest
                // between the off-thread write above and acquiring the serialized writer turn.
                if !cas.exists_sync(&id)? {
                    cas.write_if_absent_sync(&id, &bytes)?;
                }

                tx.execute(
                    "INSERT INTO blobs (id, mime, name, size_bytes, pinned, last_touched_at)
                     VALUES (?1, ?2, ?3, ?4, 0, ?5)
                     ON CONFLICT(id) DO UPDATE SET
                         last_touched_at = MAX(last_touched_at, excluded.last_touched_at)",
                    params![
                        id.as_str(),
                        data.mime,
                        data.name,
                        u64_to_i64_sat(size_bytes),
                        now_ms,
                    ],
                )
                .map_err(|err| map_sqlite_err("upsert blob metadata", &err))?;

                tx.commit()
                    .map_err(|err| map_sqlite_err("commit blob put", &err))?;
                Ok(())
            })
            .await?;

        Ok(ret_id)
    }

    async fn begin_put(
        &self,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> Result<Box<dyn BlobWriter>> {
        let cas = self.cas.clone();
        let staged = tokio::task::spawn_blocking(move || cas.begin_staged_write_sync(max_bytes))
            .await
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("blob staging open task panicked: {err}"),
                )
            })??;
        Ok(Box::new(SqliteFsBlobWriter {
            db: self.db.clone(),
            cas: self.cas.clone(),
            clock: Arc::clone(&self.clock),
            mime,
            name,
            staged: Some(staged),
        }))
    }

    async fn get(&self, id: &BlobId) -> Result<BlobData> {
        let meta = self.head(id).await?;
        let bytes = self.cas.read_all(id.clone()).await?;
        Ok(BlobData {
            mime: meta.mime,
            name: meta.name,
            bytes,
        })
    }

    async fn head(&self, id: &BlobId) -> Result<BlobMeta> {
        let target = id.clone();
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT mime, name, size_bytes, pinned FROM blobs WHERE id = ?1",
                    )
                    .map_err(|err| map_sqlite_err("prepare blob head", &err))?;
                let row: Option<(String, Option<String>, i64, i64)> = stmt
                    .query_row(params![target.as_str()], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })
                    .optional()
                    .map_err(|err| map_sqlite_err("query blob head", &err))?;
                let Some((mime, name, size_bytes, pinned)) = row else {
                    return Err(KernelError::BlobNotFound(target));
                };
                Ok(BlobMeta {
                    id: target,
                    mime,
                    name,
                    size_bytes: i64_to_u64_sat(size_bytes),
                    pinned: pinned != 0,
                })
            })
            .await
    }

    async fn get_range(&self, id: &BlobId, offset: u64, limit: usize) -> Result<Bytes> {
        let _ = self.head(id).await?;
        self.cas.read_range(id.clone(), offset, limit).await
    }

    async fn pin(&self, owner: &str, ids: &[BlobId]) -> Result<()> {
        let owner = validate_pin_owner(owner)?;
        if ids.is_empty() {
            return Ok(());
        }
        let unique: Vec<BlobId> = ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        self.db
            .write_tx(move |tx| {
                // Validate every ID exists first so the batch is strictly all-or-nothing.
                {
                    let mut check = tx
                        .prepare_cached("SELECT 1 FROM blobs WHERE id = ?1")
                        .map_err(|err| map_sqlite_err("prepare blob pin check", &err))?;
                    for id in &unique {
                        let exists: Option<i64> = check
                            .query_row(params![id.as_str()], |row| row.get(0))
                            .optional()
                            .map_err(|err| map_sqlite_err("check blob pin existence", &err))?;
                        if exists.is_none() {
                            return Err(KernelError::BlobNotFound(id.clone()));
                        }
                    }
                }
                {
                    let mut insert_pin = tx
                        .prepare_cached(
                            "INSERT OR IGNORE INTO blob_pins (blob_id, owner) VALUES (?1, ?2)",
                        )
                        .map_err(|err| map_sqlite_err("prepare blob_pins insert", &err))?;
                    let mut update = tx
                        .prepare_cached("UPDATE blobs SET pinned = 1 WHERE id = ?1")
                        .map_err(|err| map_sqlite_err("prepare blob pin update", &err))?;
                    for id in &unique {
                        insert_pin
                            .execute(params![id.as_str(), owner.as_str()])
                            .map_err(|err| map_sqlite_err("insert blob_pins row", &err))?;
                        update
                            .execute(params![id.as_str()])
                            .map_err(|err| map_sqlite_err("pin blob", &err))?;
                    }
                }
                Ok(())
            })
            .await
    }

    async fn unpin(&self, owner: &str, ids: &[BlobId]) -> Result<u64> {
        let owner = validate_pin_owner(owner)?;
        if ids.is_empty() {
            return Ok(0);
        }
        let unique: Vec<BlobId> = ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let now_ms = self.clock.now_ms();

        self.db
            .write_tx(move |tx| {
                let mut del_pin = tx
                    .prepare_cached("DELETE FROM blob_pins WHERE blob_id = ?1 AND owner = ?2")
                    .map_err(|err| map_sqlite_err("prepare blob_pins delete", &err))?;
                let mut refresh = tx
                    .prepare_cached(
                        "UPDATE blobs
                         SET pinned = 0, last_touched_at = MAX(last_touched_at, ?2)
                         WHERE id = ?1
                           AND NOT EXISTS (SELECT 1 FROM blob_pins WHERE blob_id = ?1)",
                    )
                    .map_err(|err| map_sqlite_err("prepare blob unpin refresh", &err))?;
                let mut removed = 0_u64;
                for id in &unique {
                    let count = del_pin
                        .execute(params![id.as_str(), owner.as_str()])
                        .map_err(|err| map_sqlite_err("delete blob_pins row", &err))?;
                    if count > 0 {
                        removed = removed.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
                        refresh
                            .execute(params![id.as_str(), now_ms])
                            .map_err(|err| map_sqlite_err("refresh unpinned blob", &err))?;
                    }
                }
                Ok(removed)
            })
            .await
    }

    async fn clear_pins(&self, owner: &str) -> Result<u64> {
        let owner = validate_pin_owner(owner)?;
        let now_ms = self.clock.now_ms();

        self.db
            .write_tx(move |tx| {
                let affected: Vec<String> = {
                    let mut select = tx
                        .prepare_cached("SELECT blob_id FROM blob_pins WHERE owner = ?1")
                        .map_err(|err| map_sqlite_err("prepare clear_pins select", &err))?;
                    let rows = select
                        .query_map(params![owner.as_str()], |row| row.get::<_, String>(0))
                        .map_err(|err| map_sqlite_err("select owner blob pins", &err))?;
                    let mut ids = Vec::new();
                    for item in rows {
                        ids.push(item.map_err(|err| map_sqlite_err("read owner blob pin", &err))?);
                    }
                    ids
                };
                if affected.is_empty() {
                    return Ok(0);
                }
                let removed = tx
                    .execute(
                        "DELETE FROM blob_pins WHERE owner = ?1",
                        params![owner.as_str()],
                    )
                    .map_err(|err| map_sqlite_err("delete owner blob_pins", &err))?;
                let mut refresh = tx
                    .prepare_cached(
                        "UPDATE blobs
                         SET pinned = 0, last_touched_at = MAX(last_touched_at, ?2)
                         WHERE id = ?1
                           AND NOT EXISTS (SELECT 1 FROM blob_pins WHERE blob_id = ?1)",
                    )
                    .map_err(|err| map_sqlite_err("prepare clear_pins refresh", &err))?;
                for id in &affected {
                    refresh
                        .execute(params![id.as_str(), now_ms])
                        .map_err(|err| map_sqlite_err("refresh cleared blob pin", &err))?;
                }
                Ok(u64::try_from(removed).unwrap_or(u64::MAX))
            })
            .await
    }

    async fn clear_pins_by_prefix(&self, owner_prefix: &str) -> Result<u64> {
        let prefix = validate_pin_owner(owner_prefix)?;
        let upper = prefix_upper_bound(&prefix);
        let now_ms = self.clock.now_ms();

        self.db
            .write_tx(move |tx| {
                let affected = select_prefix_pinned_blobs(tx, &prefix, upper.as_deref())?;
                if affected.is_empty() {
                    return Ok(0);
                }
                let removed = if let Some(upper_bound) = upper.as_deref() {
                    tx.execute(
                        "DELETE FROM blob_pins WHERE owner >= ?1 AND owner < ?2",
                        params![prefix.as_str(), upper_bound],
                    )
                    .map_err(|err| map_sqlite_err("delete prefix blob_pins", &err))?
                } else {
                    tx.execute(
                        "DELETE FROM blob_pins WHERE owner >= ?1",
                        params![prefix.as_str()],
                    )
                    .map_err(|err| map_sqlite_err("delete prefix blob_pins", &err))?
                };
                let mut refresh = tx
                    .prepare_cached(
                        "UPDATE blobs
                         SET pinned = 0, last_touched_at = MAX(last_touched_at, ?2)
                         WHERE id = ?1
                           AND NOT EXISTS (SELECT 1 FROM blob_pins WHERE blob_id = ?1)",
                    )
                    .map_err(|err| map_sqlite_err("prepare clear_pins_by_prefix refresh", &err))?;
                for id in &affected {
                    refresh
                        .execute(params![id.as_str(), now_ms])
                        .map_err(|err| map_sqlite_err("refresh prefix cleared blob pin", &err))?;
                }
                Ok(u64::try_from(removed).unwrap_or(u64::MAX))
            })
            .await
    }

    async fn delete_unpinned(&self, id: &BlobId) -> Result<bool> {
        let target = id.clone();
        let cas = self.cas.clone();
        self.db
            .write_conn(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| map_sqlite_err("begin blob delete transaction", &err))?;
                let removed = tx
                    .execute(
                        "DELETE FROM blobs WHERE id = ?1 AND pinned = 0",
                        params![target.as_str()],
                    )
                    .map_err(|err| map_sqlite_err("delete unpinned blob", &err))?;
                tx.commit()
                    .map_err(|err| map_sqlite_err("commit blob delete", &err))?;
                if removed > 0
                    && let Err(err) = cas.remove_if_exists_sync(&target)
                {
                    tracing::warn!(
                        blob_id = %target,
                        error = %err,
                        "failed to unlink deleted unpinned blob file after metadata deletion"
                    );
                }
                Ok(removed > 0)
            })
            .await
    }

    async fn sweep_expired(&self, cutoff_ms: i64) -> Result<u64> {
        let cas = self.cas.clone();
        self.db
            .write_conn(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| map_sqlite_err("begin blob sweep transaction", &err))?;

                let expired_ids: Vec<BlobId> = {
                    let mut stmt = tx
                        .prepare_cached(
                            "SELECT id FROM blobs WHERE pinned = 0 AND last_touched_at < ?1",
                        )
                        .map_err(|err| map_sqlite_err("prepare blob sweep select", &err))?;
                    let rows = stmt
                        .query_map(params![cutoff_ms], |row| row.get::<_, String>(0))
                        .map_err(|err| map_sqlite_err("select expired blobs", &err))?;
                    let mut ids = Vec::new();
                    for item in rows {
                        let raw =
                            item.map_err(|err| map_sqlite_err("read expired blob id", &err))?;
                        if let Ok(id) = BlobId::new(raw) {
                            ids.push(id);
                        }
                    }
                    ids
                };

                let removed = tx
                    .execute(
                        "DELETE FROM blobs WHERE pinned = 0 AND last_touched_at < ?1",
                        params![cutoff_ms],
                    )
                    .map_err(|err| map_sqlite_err("delete expired blobs", &err))?;
                tx.commit()
                    .map_err(|err| map_sqlite_err("commit blob sweep", &err))?;

                // Unlink payload files while still serialized on the writer thread so no concurrent
                // `put` can race against file removal for the same content digest. Log individual
                // unlink failures without aborting the loop so remaining files are still reclaimed.
                for id in &expired_ids {
                    if let Err(err) = cas.remove_if_exists_sync(id) {
                        tracing::warn!(
                            blob_id = %id,
                            error = %err,
                            "failed to unlink expired blob file after metadata deletion"
                        );
                    }
                }

                Ok(u64::try_from(removed).unwrap_or(u64::MAX))
            })
            .await
    }
}

fn select_prefix_pinned_blobs(
    tx: &rusqlite::Transaction<'_>,
    prefix: &str,
    upper: Option<&str>,
) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    if let Some(upper_bound) = upper {
        let mut select = tx
            .prepare_cached(
                "SELECT DISTINCT blob_id FROM blob_pins WHERE owner >= ?1 AND owner < ?2",
            )
            .map_err(|err| map_sqlite_err("prepare clear_pins_by_prefix select", &err))?;
        let rows = select
            .query_map(params![prefix, upper_bound], |row| row.get::<_, String>(0))
            .map_err(|err| map_sqlite_err("select prefix owner blob pins", &err))?;
        for item in rows {
            ids.push(item.map_err(|err| map_sqlite_err("read prefix owner blob pin", &err))?);
        }
    } else {
        let mut select = tx
            .prepare_cached("SELECT DISTINCT blob_id FROM blob_pins WHERE owner >= ?1")
            .map_err(|err| map_sqlite_err("prepare clear_pins_by_prefix select", &err))?;
        let rows = select
            .query_map(params![prefix], |row| row.get::<_, String>(0))
            .map_err(|err| map_sqlite_err("select prefix owner blob pins", &err))?;
        for item in rows {
            ids.push(item.map_err(|err| map_sqlite_err("read prefix owner blob pin", &err))?);
        }
    }
    Ok(ids)
}

struct SqliteFsBlobWriter {
    db: SqliteDb,
    cas: FsBlobCas,
    clock: Arc<dyn Clock>,
    mime: String,
    name: Option<String>,
    staged: Option<StagedBlobWrite>,
}

#[async_trait]
impl BlobWriter for SqliteFsBlobWriter {
    async fn write_chunk(&mut self, chunk: Bytes) -> Result<()> {
        let Some(mut staged) = self.staged.take() else {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                "blob writer is already aborted or finalized",
            ));
        };
        if chunk.is_empty() {
            self.staged = Some(staged);
            return Ok(());
        }
        let (staged, res) = tokio::task::spawn_blocking(move || {
            let res = staged.write_chunk_sync(&chunk);
            (staged, res)
        })
        .await
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("blob write chunk task panicked: {err}"),
            )
        })?;
        match res {
            Ok(()) => {
                self.staged = Some(staged);
                Ok(())
            }
            Err(err) => {
                drop(staged);
                Err(err)
            }
        }
    }

    async fn finish(mut self: Box<Self>) -> Result<BlobMeta> {
        let Some(staged) = self.staged.take() else {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                "blob writer is already aborted or finalized",
            ));
        };
        let finalized = tokio::task::spawn_blocking(move || staged.finalize_sync())
            .await
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("blob finalize task panicked: {err}"),
                )
            })??;
        let id = finalized.id().clone();
        let size_bytes = finalized.size_bytes();
        let now_ms = self.clock.now_ms();
        let cas = self.cas.clone();
        let mime = self.mime;
        let name = self.name;

        self.db
            .write_conn(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| map_sqlite_err("begin blob stream commit transaction", &err))?;

                // Commit the fsynced temp file into sharded CAS while serialized on the writer
                // thread so `sweep_expired` can never unlink this digest before SQLite commits.
                cas.commit_staged_sync(finalized)?;

                let (stored_mime, stored_name, stored_size, stored_pinned): (
                    String,
                    Option<String>,
                    i64,
                    i64,
                ) = tx
                    .query_row(
                        "INSERT INTO blobs (id, mime, name, size_bytes, pinned, last_touched_at)
                         VALUES (?1, ?2, ?3, ?4, 0, ?5)
                         ON CONFLICT(id) DO UPDATE SET
                             last_touched_at = MAX(last_touched_at, excluded.last_touched_at)
                         RETURNING mime, name, size_bytes, pinned",
                        params![id.as_str(), mime, name, u64_to_i64_sat(size_bytes), now_ms,],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .map_err(|err| map_sqlite_err("upsert streamed blob metadata", &err))?;

                tx.commit()
                    .map_err(|err| map_sqlite_err("commit streamed blob put", &err))?;

                Ok(BlobMeta {
                    id,
                    mime: stored_mime,
                    name: stored_name,
                    size_bytes: i64_to_u64_sat(stored_size),
                    pinned: stored_pinned != 0,
                })
            })
            .await
    }
}
