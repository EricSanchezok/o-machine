// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rebuildable Bot activity and bounded, disposable media.

use super::{
    LocalStore, Pairing, StorageError, StorageResult,
    codec::{decode, encode},
};
use crate::contract::bot::BotActivity;
use proto::BlobId;
use rusqlite::{OptionalExtension, params};

impl LocalStore {
    /// Replace a complete Bot activity snapshot atomically, including removals.
    pub fn replace_bot_activity(
        &mut self,
        pairing: &Pairing,
        activities: &[BotActivity],
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        transaction.execute("DELETE FROM bot_activity WHERE pairing_id=?1", [pairing.id])?;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO bot_activity(pairing_id, bot_id, projection) VALUES (?1, ?2, ?3)",
            )?;
            for activity in activities {
                insert.execute(params![
                    pairing.id,
                    activity.bot_id.as_str(),
                    encode(activity)?
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn bot_activity(&self, pairing: &Pairing) -> StorageResult<Vec<BotActivity>> {
        let mut statement = self.connection.prepare(
            "SELECT bot_id, projection FROM bot_activity WHERE pairing_id=?1 ORDER BY bot_id",
        )?;
        let mut rows = statement.query([pairing.id])?;
        let mut activities = Vec::new();
        while let Some(row) = rows.next()? {
            let activity: BotActivity = decode(&row.get::<_, String>(1)?)?;
            if activity.bot_id.as_str() != row.get::<_, String>(0)? {
                return Err(StorageError::Corrupt);
            }
            activities.push(activity);
        }
        Ok(activities)
    }

    /// Evict the oldest writes in this pairing until the per-pairing byte budget is met.
    pub fn cache_media(
        &mut self,
        pairing: &Pairing,
        blob_id: &BlobId,
        content: &[u8],
        byte_budget: usize,
    ) -> StorageResult<()> {
        if content.is_empty()
            || content.len() > byte_budget.min(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
        {
            return Err(StorageError::MediaTooLarge);
        }
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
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
    }

    pub fn cached_media(
        &self,
        pairing: &Pairing,
        blob_id: &BlobId,
    ) -> StorageResult<Option<Vec<u8>>> {
        Ok(self
            .connection
            .query_row(
                "SELECT content FROM media_cache WHERE pairing_id=?1 AND blob_id=?2",
                params![pairing.id, blob_id.as_str()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn clear_media_cache(&mut self, pairing: &Pairing) -> StorageResult<usize> {
        Ok(self
            .connection
            .execute("DELETE FROM media_cache WHERE pairing_id=?1", [pairing.id])?)
    }
}
