// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rebuildable downloads. Cache transactions acquire their own writer slot
//! before checking the durable pairing so retirement cannot race a late insert.

use proto::BlobId;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::{LocalStore, Pairing, StorageError, StorageResult};

impl LocalStore {
    /// Evict the oldest writes until the per-pairing byte budget is met.
    pub fn cache_media(
        &mut self,
        pairing: &Pairing,
        blob_id: &BlobId,
        content: &[u8],
        byte_budget: usize,
    ) -> StorageResult<()> {
        pairing.require_current(&self.connection)?;
        if content.is_empty()
            || content.len() > byte_budget.min(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
        {
            return Err(StorageError::MediaTooLarge);
        }
        self.retry_media_cleanup()?;
        self.with_media_database(|database| {
            let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            pairing.require_current(&self.connection)?;
            transaction.execute(
                "INSERT OR REPLACE INTO media_cache(pairing_id, blob_id, content) VALUES (?1, ?2, ?3)",
                params![pairing.id, blob_id.as_str(), content],
            )?;
            transaction.execute(
                "DELETE FROM media_cache WHERE sequence IN (
                    SELECT sequence FROM (
                        SELECT sequence, sum(length(content)) OVER (ORDER BY sequence DESC) AS used
                        FROM media_cache WHERE pairing_id=?1
                    ) WHERE used>?2
                 )",
                params![pairing.id, i64::try_from(byte_budget).unwrap_or(i64::MAX)],
            )?;
            transaction.commit()?;
            Ok(())
        })
    }

    pub fn cached_media(
        &self,
        pairing: &Pairing,
        blob_id: &BlobId,
    ) -> StorageResult<Option<Vec<u8>>> {
        self.cached_media_with_limit(pairing, blob_id, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
    }

    /// Skip large originals in SQLite before allocating a preview buffer.
    pub(crate) fn cached_media_with_limit(
        &self,
        pairing: &Pairing,
        blob_id: &BlobId,
        max_bytes: usize,
    ) -> StorageResult<Option<Vec<u8>>> {
        pairing.require_current(&self.connection)?;
        let item = self.with_media_database(|database| {
            Ok(database
                .query_row(
                    "SELECT content FROM media_cache WHERE pairing_id=?1 AND blob_id=?2 AND length(content)<=?3",
                    params![pairing.id, blob_id.as_str(), i64::try_from(max_bytes).unwrap_or(i64::MAX)],
                    |row| row.get(0),
                )
                .optional()?)
        })?;
        pairing.require_current(&self.connection)?;
        Ok(item)
    }

    /// Logical payload bytes for this pairing. Excludes the durable outbox and
    /// SQLite file overhead shared with other pairings.
    pub fn media_cache_bytes(&self, pairing: &Pairing) -> StorageResult<u64> {
        pairing.require_current(&self.connection)?;
        let used: i64 = self.with_media_database(|database| {
            Ok(database.query_row(
                "SELECT coalesce(sum(length(content)),0) FROM media_cache WHERE pairing_id=?1",
                [pairing.id],
                |row| row.get(0),
            )?)
        })?;
        pairing.require_current(&self.connection)?;
        u64::try_from(used).map_err(|_| StorageError::Corrupt)
    }

    pub fn clear_media_cache(&mut self, pairing: &Pairing) -> StorageResult<usize> {
        pairing.require_current(&self.connection)?;
        self.with_media_database(|database| {
            let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            pairing.require_current(&self.connection)?;
            let removed =
                transaction.execute("DELETE FROM media_cache WHERE pairing_id=?1", [pairing.id])?;
            transaction.commit()?;
            Ok(removed)
        })
    }

    /// Retry after removal or before storing new downloads. The two databases
    /// never hold each other's writer slot. Crashes can only repeat a deletion.
    pub fn retry_media_cleanup(&mut self) -> StorageResult<()> {
        let retired = self
            .connection
            .prepare("SELECT pairing_id FROM retired_media")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<[u8; 16]>>>()?;
        if retired.is_empty() {
            return Ok(());
        }
        self.with_media_database(|database| {
            let transaction = database.transaction()?;
            for id in &retired {
                transaction.execute("DELETE FROM media_cache WHERE pairing_id=?1", [id])?;
            }
            transaction.commit()?;
            Ok(())
        })?;
        let transaction = self.write()?;
        for id in retired {
            transaction.execute("DELETE FROM retired_media WHERE pairing_id=?1", [id])?;
        }
        transaction.commit()?;
        Ok(())
    }
}
