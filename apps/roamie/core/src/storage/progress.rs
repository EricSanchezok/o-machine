// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The OS receives only a random reference. Persist the mapping inside the
//! app's private store and change it atomically on each explicit replacement.

use super::{LocalStore, Pairing, StorageError, StorageResult, codec::random_id};
use crate::RoamieError;
use proto::BotId;
use rusqlite::{OptionalExtension, params};

#[derive(Clone)]
pub(crate) struct ProgressPin {
    reference: [u8; 16],
    owner: [u8; 16],
    pub bot_id: Option<BotId>,
    pub started_at_ms: i64,
    pub observed_at_ms: i64,
    pub running: bool,
}

impl ProgressPin {
    pub(crate) fn belongs_to(&self, pairing: &Pairing) -> bool {
        self.owner == pairing.id
    }

    pub(crate) fn pairing_id(&self) -> String {
        format!("{:032x}", u128::from_be_bytes(self.owner))
    }

    pub(crate) fn reference(&self) -> String {
        format!("{:032x}", u128::from_be_bytes(self.reference))
    }
}

impl LocalStore {
    pub(crate) fn progress_pin(&self) -> StorageResult<Option<ProgressPin>> {
        let row = self
            .connection
            .query_row(
                "SELECT reference, pairing_id, bot_id, started_at_ms, observed_at_ms, running
             FROM progress_pin WHERE singleton=1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((reference, owner, bot, started_at_ms, observed_at_ms, running)) = row else {
            return Ok(None);
        };
        let bot_id = bot
            .map(BotId::new)
            .transpose()
            .map_err(|_| StorageError::Corrupt)?;
        Ok(Some(ProgressPin {
            reference,
            owner,
            bot_id,
            started_at_ms,
            observed_at_ms,
            running,
        }))
    }

    pub(crate) fn pin_progress(
        &mut self,
        pairing: &Pairing,
        bot_id: Option<BotId>,
        now_ms: i64,
        running: bool,
        previous: Option<&ProgressPin>,
    ) -> StorageResult<ProgressPin> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        let reference = random_id()?;
        let expected = previous.map(|pin| pin.reference);
        let changed = transaction.execute(
            "INSERT INTO progress_pin(singleton,reference,pairing_id,bot_id,started_at_ms,observed_at_ms,running)
             SELECT 1,?1,?2,?3,?4,?4,?5 WHERE (SELECT reference FROM progress_pin WHERE singleton=1) IS ?6
             ON CONFLICT(singleton) DO UPDATE SET reference=excluded.reference,
               pairing_id=excluded.pairing_id,bot_id=excluded.bot_id,
               started_at_ms=excluded.started_at_ms,observed_at_ms=excluded.observed_at_ms,
               running=excluded.running",
            params![reference, pairing.id, bot_id.as_ref().map(BotId::as_str), now_ms, running, expected],
        )?;
        if changed != 1 {
            return Err(RoamieError::StaleOperation.into());
        }
        transaction.commit()?;
        Ok(ProgressPin {
            reference,
            owner: pairing.id,
            bot_id,
            started_at_ms: now_ms,
            observed_at_ms: now_ms,
            running,
        })
    }

    pub(crate) fn observe_progress(
        &mut self,
        pin: &mut ProgressPin,
        now_ms: i64,
        running: bool,
    ) -> StorageResult<()> {
        let now_ms = now_ms.max(pin.observed_at_ms);
        // A streaming turn may emit hundreds of callbacks. Persist transitions
        // immediately and refresh the display clock no more than once a minute.
        if pin.running == running && now_ms.saturating_sub(pin.observed_at_ms) < 60_000 {
            return Ok(());
        }
        let changed = self.connection.execute(
            "UPDATE progress_pin SET observed_at_ms=?1,running=?2 WHERE reference=?3 AND observed_at_ms<=?1",
            params![now_ms, running, pin.reference],
        )?;
        if changed != 1 {
            return Err(RoamieError::StaleOperation.into());
        }
        pin.observed_at_ms = now_ms;
        pin.running = running;
        Ok(())
    }

    pub(crate) fn unpin_progress(&mut self, pin: &ProgressPin) -> StorageResult<()> {
        self.connection.execute(
            "DELETE FROM progress_pin WHERE reference=?1",
            [pin.reference],
        )?;
        Ok(())
    }
}
