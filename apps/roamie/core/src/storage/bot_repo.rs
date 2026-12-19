// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cached display data from complete Bot activity snapshots.

use super::{
    LocalStore, Pairing, StorageError, StorageResult,
    codec::{decode, encode},
};
use crate::contract::bot::BotActivity;
use rusqlite::params;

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
        let snapshot = self.pairing_snapshot(pairing)?;
        let mut statement = snapshot.prepare(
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
}
