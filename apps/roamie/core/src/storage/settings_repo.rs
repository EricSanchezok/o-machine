// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A pairing is an incarnation of a verified channel, independent of a connection.

use rusqlite::{Connection, OptionalExtension, params};

use super::{
    LocalStore, StorageError, StorageResult,
    codec::{decode, encode, random_id},
};
use crate::contract::{
    machine::{ChannelIdentity, MachineProfile},
    voice::VoiceInputFormat,
};

/// A handle from an earlier pairing cannot address a replacement, even for the same channel.
#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    pub(super) id: [u8; 16],
    profile: MachineProfile,
}

impl Pairing {
    /// A device-local identity for native navigation. It cannot authorize a request.
    pub fn instance_id(&self) -> String {
        format!("{:032x}", u128::from_be_bytes(self.id))
    }

    pub const fn profile(&self) -> &MachineProfile {
        &self.profile
    }

    pub const fn channel(&self) -> &ChannelIdentity {
        &self.profile.channel
    }

    pub(super) fn require_current(&self, connection: &Connection) -> StorageResult<()> {
        if !connection
            .prepare(
                "SELECT 1 FROM pairings WHERE pairing_id=?1 AND machine_id=?2 AND source_id=?3",
            )?
            .exists(params![
                self.id,
                self.channel().machine_id.as_str(),
                self.channel().source_id.as_str()
            ])?
        {
            return Err(StorageError::PairingRemoved);
        }
        Ok(())
    }
}

/// A preference never grants a device permission or starts a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    pub voice_input_format: VoiceInputFormat,
}

impl LocalStore {
    /// A missing selection is deliberate. Never choose the first sorted profile implicitly.
    pub fn launch_pairing(&self) -> StorageResult<Option<Pairing>> {
        let id = self
            .connection
            .query_row(
                "SELECT pairing_id FROM launch_selection WHERE singleton=1",
                [],
                |row| row.get::<_, [u8; 16]>(0),
            )
            .optional()?;
        match id {
            Some(id) => Ok(self
                .pairings()?
                .into_iter()
                .find(|pairing| pairing.id == id)),
            None => Ok(None),
        }
    }

    pub fn remember_activation(&mut self, pairing: &Pairing) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        transaction.execute(
            "INSERT INTO launch_selection(singleton, pairing_id) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET pairing_id=excluded.pairing_id",
            [pairing.id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn forget_activation(&mut self, pairing: &Pairing) -> StorageResult<()> {
        let transaction = self.write()?;
        transaction.execute(
            "DELETE FROM launch_selection WHERE pairing_id=?1",
            [pairing.id],
        )?;
        transaction.execute("DELETE FROM progress_pin WHERE pairing_id=?1", [pairing.id])?;
        transaction.commit()?;
        Ok(())
    }

    /// Register metadata after the host verifies a pairing. Credentials have a separate lifetime.
    pub fn register_pairing(&mut self, profile: MachineProfile) -> StorageResult<Pairing> {
        Self::insert_pairing(&self.connection, random_id()?, profile)
    }

    pub(super) fn insert_pairing(
        connection: &Connection,
        id: [u8; 16],
        profile: MachineProfile,
    ) -> StorageResult<Pairing> {
        let inserted = connection.execute(
            "INSERT INTO pairings(pairing_id, machine_id, source_id, display_name, planes)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(machine_id, source_id) DO NOTHING",
            params![
                id,
                profile.channel.machine_id.as_str(),
                profile.channel.source_id.as_str(),
                profile.display_name,
                encode(&profile.planes)?
            ],
        )?;
        if inserted == 0 {
            return Err(StorageError::AlreadyPaired);
        }
        Ok(Pairing { id, profile })
    }

    pub fn pairings(&self) -> StorageResult<Vec<Pairing>> {
        let mut statement = self.connection.prepare(
            "SELECT pairing_id, machine_id, source_id, display_name, planes FROM pairings ORDER BY machine_id, source_id",
        )?;
        let mut rows = statement.query([])?;
        let mut pairings = Vec::new();
        while let Some(row) = rows.next()? {
            let channel = ChannelIdentity {
                machine_id: proto::MachineId::new(row.get::<_, String>(1)?)
                    .map_err(|_| StorageError::Corrupt)?,
                source_id: proto::SourceId::new(row.get::<_, String>(2)?)
                    .map_err(|_| StorageError::Corrupt)?,
            };
            pairings.push(Pairing {
                id: row.get(0)?,
                profile: MachineProfile {
                    channel,
                    display_name: row.get(3)?,
                    planes: decode(&row.get::<_, String>(4)?)?,
                },
            });
        }
        Ok(pairings)
    }

    pub fn set_preferences(
        &mut self,
        pairing: &Pairing,
        preferences: Preferences,
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        transaction.execute(
            "INSERT INTO preferences(pairing_id, voice_input_format) VALUES (?1, ?2)
             ON CONFLICT(pairing_id) DO UPDATE SET voice_input_format=excluded.voice_input_format",
            params![pairing.id, encode(&preferences.voice_input_format)?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn preferences(&self, pairing: &Pairing) -> StorageResult<Option<Preferences>> {
        let format: Option<String> = self
            .connection
            .query_row(
                "SELECT voice_input_format FROM pairings LEFT JOIN preferences USING(pairing_id)
             WHERE pairing_id=?1",
                [pairing.id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StorageError::PairingRemoved)?;
        format
            .map(|value| {
                Ok(Preferences {
                    voice_input_format: decode(&value)?,
                })
            })
            .transpose()
    }
}
