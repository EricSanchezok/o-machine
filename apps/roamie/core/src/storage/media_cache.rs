// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rebuildable downloads. Cache transactions acquire their own writer slot
//! before checking the durable pairing so retirement cannot race a late insert.

use proto::BlobId;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sdk::BlobPreview;

use super::{LocalStore, Pairing, StorageError, StorageResult};

/// Derivatives share quota and eviction with originals, never their lookup key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Rendition {
    Original,
    Thumbnail,
    Viewer,
}

impl Rendition {
    const fn max_bytes(self) -> usize {
        match self {
            Self::Original => proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES,
            Self::Thumbnail => BlobPreview::Thumbnail.max_bytes(),
            Self::Viewer => BlobPreview::Viewer.max_bytes(),
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Thumbnail => "thumbnail-v1",
            Self::Viewer => "viewer-v1",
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
        self.with_media_database(|database| {
            let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            pairing.require_current(&self.connection)?;
            let digest = (rendition!=Rendition::Original).then(|| BlobId::from_content(content).to_string());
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
        self.cached_rendition(
            pairing,
            blob_id,
            &[(Rendition::Original, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)],
        )
        .map(|item| item.map(|(_, bytes)| bytes))
    }

    /// Try candidates in preference order using one connection. Reject an
    /// oversized or damaged entry before passing any bytes to a native decoder.
    pub(crate) fn cached_rendition(
        &self,
        pairing: &Pairing,
        blob_id: &BlobId,
        choices: &[(Rendition, usize)],
    ) -> StorageResult<Option<(Rendition, Vec<u8>)>> {
        pairing.require_current(&self.connection)?;
        let item = self.with_media_database(|database| {
            let mut select = database.prepare(
                "SELECT content, digest FROM media_cache
                 WHERE pairing_id=?1 AND blob_id=?2 AND rendition=?3 AND length(content)<=?4",
            )?;
            for &(rendition, max_bytes) in choices {
                let entry = select
                    .query_row(
                        params![
                            pairing.id,
                            blob_id.as_str(),
                            rendition.key(),
                            i64::try_from(max_bytes).unwrap_or(i64::MAX)
                        ],
                        |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Option<String>>(1)?)),
                    )
                    .optional()?;
                let Some((bytes, digest)) = entry else {
                    continue;
                };
                let valid = match rendition {
                    Rendition::Original => {
                        !proto::id::is_valid_sha256_digest(blob_id.as_str())
                            || BlobId::from_content(&bytes) == *blob_id
                    }
                    _ => digest.as_deref() == Some(BlobId::from_content(&bytes).as_str()),
                };
                if valid {
                    return Ok(Some((rendition, bytes)));
                }
            }
            Ok(None)
        })?;
        pairing.require_current(&self.connection)?;
        Ok(item)
    }

    /// Let the file viewer consume an original once instead of allocating a
    /// second copy just to decide whether a remote preview is necessary.
    pub(crate) fn has_cached_original(
        &self,
        pairing: &Pairing,
        blob_id: &BlobId,
        max_bytes: usize,
    ) -> StorageResult<bool> {
        pairing.require_current(&self.connection)?;
        self.with_media_database(|database|{
            Ok(database.prepare("SELECT 1 FROM media_cache
                WHERE pairing_id=?1 AND blob_id=?2 AND rendition='original' AND length(content)<=?3")?
                .exists(params![pairing.id,blob_id.as_str(),i64::try_from(max_bytes).unwrap_or(i64::MAX)])?)
        })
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
