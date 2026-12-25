// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rebuildable downloads. Cache transactions acquire their own writer slot
//! before checking the durable pairing so retirement cannot race a late insert.

use proto::BlobId;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sdk::BlobPreview;

use super::media_database::CacheAccess;
use super::{LocalStore, Pairing, StorageError, StorageResult};
use crate::RoamieError;

/// Derivatives share quota and eviction with originals, never their lookup key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Rendition {
    Original,
    Preview(BlobPreview),
}

impl Rendition {
    const fn max_bytes(self) -> usize {
        match self {
            Self::Original => proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES,
            Self::Preview(size) => size.max_bytes(),
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Preview(BlobPreview::Thumbnail) => "thumbnail-v1",
            Self::Preview(BlobPreview::Viewer) => "viewer-v1",
        }
    }
}

impl LocalStore {
    /// Evict the oldest writes until the per-pairing byte budget is met.
    pub fn cache_media(
        &mut self,
        pairing: &Pairing,
        blob_id: &BlobId,
        content: &[u8],
        byte_budget: usize,
    ) -> StorageResult<()> {
        self.cache_rendition(pairing, blob_id, Rendition::Original, content, byte_budget)
    }

    pub(crate) fn cache_rendition(
        &mut self,
        pairing: &Pairing,
        blob_id: &BlobId,
        rendition: Rendition,
        content: &[u8],
        byte_budget: usize,
    ) -> StorageResult<()> {
        pairing.require_current(&self.connection)?;
        if content.is_empty() || content.len() > byte_budget.min(rendition.max_bytes()) {
            return Err(StorageError::MediaTooLarge);
        }
        self.retry_media_cleanup()?;
        self.with_media_database(CacheAccess::Renditions, |database| {
            let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            pairing.require_current(&self.connection)?;
            let digest = (rendition != Rendition::Original)
                .then(|| BlobId::from_content(content).to_string());
            transaction.execute(
                "INSERT OR REPLACE INTO media_cache(pairing_id, blob_id, rendition, digest, content) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![pairing.id, blob_id.as_str(), rendition.key(), digest, content],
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
        self.read_cached_rendition(
            pairing,
            blob_id,
            &[(Rendition::Original, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)],
            |_, content| content.to_vec(),
        )
    }

    /// Verify candidates in preference order on a single connection. A caller
    /// can check an original or reserve a decoder without copying the payload.
    pub(crate) fn read_cached_rendition<T>(
        &self,
        pairing: &Pairing,
        blob_id: &BlobId,
        choices: &[(Rendition, usize)],
        mut read: impl FnMut(Rendition, &[u8]) -> T,
    ) -> StorageResult<Option<T>> {
        pairing.require_current(&self.connection)?;
        let item = self.with_media_database(CacheAccess::Renditions, |database| {
            let mut select = database.prepare(
                "SELECT content, digest FROM media_cache
                 WHERE pairing_id=?1 AND blob_id=?2 AND rendition=?3 AND length(content) BETWEEN 1 AND ?4",
            )?;
            for &(rendition, limit) in choices {
                let mut rows = select.query(params![
                    pairing.id, blob_id.as_str(), rendition.key(),
                    i64::try_from(limit.min(rendition.max_bytes())).unwrap_or(i64::MAX)
                ])?;
                let Some(row) = rows.next()? else { continue };
                let bytes = row.get_ref(0)?.as_blob().map_err(|_| StorageError::Corrupt)?;
                let valid = match rendition {
                    Rendition::Original => {
                        !proto::id::is_valid_sha256_digest(blob_id.as_str())
                            || BlobId::from_content(bytes) == *blob_id
                    }
                    Rendition::Preview(_) => {
                        row.get::<_, Option<String>>(1)?.as_deref()
                            == Some(BlobId::from_content(bytes).as_str())
                    }
                };
                if valid {
                    return Ok(Some(read(rendition, bytes)));
                }
            }
            Ok(None)
        })?;
        pairing.require_current(&self.connection)?;
        Ok(item)
    }

    /// Logical payload bytes for this pairing. Excludes the durable outbox and
    /// SQLite file overhead shared with other pairings.
    pub fn media_cache_bytes(&self, pairing: &Pairing) -> StorageResult<u64> {
        pairing.require_current(&self.connection)?;
        let used: i64 = self.with_media_database(CacheAccess::Maintenance, |database| {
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
        self.with_media_database(CacheAccess::Maintenance, |database| {
            purge_pairing_media(database, pairing.id, || {
                pairing.require_current(&self.connection)
            })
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
        self.with_media_database(CacheAccess::Maintenance, |database| {
            for &id in &retired {
                purge_pairing_media(database, id, || Ok(()))?;
            }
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

/// Check live ownership after acquiring the cache writer. Retired ids are
/// never reused and stay queued in durable storage until the purge succeeds.
fn purge_pairing_media(
    database: &mut Connection,
    pairing_id: [u8; 16],
    check_owner: impl Fn() -> StorageResult<()>,
) -> StorageResult<usize> {
    let delete_all = |database: &mut Connection| -> StorageResult<usize> {
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_owner()?;
        let count =
            transaction.execute("DELETE FROM media_cache WHERE pairing_id=?1", [pairing_id])?;
        transaction.commit()?;
        Ok(count)
    };
    match delete_all(database) {
        Err(StorageError::Domain(RoamieError::StorageCapacityExceeded)) => {}
        result => return result,
    }

    // A rollback journal can grow as large as the data it is freeing. Only
    // this disposable connection may trade crash recovery for space. Bound
    // memory to one entry per transaction and never drop another pairing.
    database.execute_batch("PRAGMA journal_mode = MEMORY")?;
    let mut through = i64::MAX;
    let mut removed = 0;
    loop {
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_owner()?;
        let sequence = transaction
            .query_row(
                "DELETE FROM media_cache WHERE sequence=(
                SELECT max(sequence) FROM media_cache WHERE pairing_id=?1 AND sequence<=?2
             ) RETURNING sequence",
                params![pairing_id, through],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        transaction.commit()?;
        let Some(sequence) = sequence else { break };
        removed += 1;
        let Some(previous) = sequence.checked_sub(1) else {
            break;
        };
        through = previous;
    }
    Ok(removed)
}
