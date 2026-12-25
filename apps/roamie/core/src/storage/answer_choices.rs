// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private changes belong to a pairing and one message occurrence. The history
//! and attachment indexes never include these edits or any executable bytes.

use super::{LocalStore, Pairing, StorageResult};
use rusqlite::{OptionalExtension, params};

impl LocalStore {
    pub(crate) fn answer_choices(
        &self,
        pairing: &Pairing,
        occurrence: &str,
    ) -> StorageResult<Option<Vec<u8>>> {
        pairing.require_current(&self.connection)?;
        Ok(self
            .connection
            .query_row(
                "SELECT choices FROM answer_choices WHERE pairing_id=?1 AND occurrence=?2",
                params![pairing.id, occurrence],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn save_answer_choices(
        &mut self,
        pairing: &Pairing,
        occurrence: &str,
        choices: &[u8],
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        transaction.execute(
            "INSERT OR REPLACE INTO answer_choices (pairing_id, occurrence, choices)
             VALUES (?1, ?2, ?3)",
            params![pairing.id, occurrence, choices],
        )?;
        transaction.execute(
            "DELETE FROM answer_choices WHERE sequence IN (
                SELECT sequence FROM answer_choices WHERE pairing_id=?1
                ORDER BY sequence DESC LIMIT -1 OFFSET 128
            )",
            [pairing.id],
        )?;
        transaction.commit()?;
        Ok(())
    }
}
