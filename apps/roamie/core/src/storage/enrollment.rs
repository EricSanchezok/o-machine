// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Recover a native write that outlived its SQLite transaction.

use super::{
    CredentialKind, LocalStore, Pairing, SecretBytes, SecretVault, StorageError, StorageResult,
    VaultSlot,
    codec::{decode, encode, random_id},
};
use crate::contract::machine::MachineProfile;
use rusqlite::{OptionalExtension, params};

impl LocalStore {
    pub(crate) fn enroll(
        &mut self,
        profile: MachineProfile,
        endpoints: &[String],
        bearer: &SecretBytes,
        vault: &dyn SecretVault,
    ) -> StorageResult<Pairing> {
        let id = random_id()?;
        self.connection
            .execute("INSERT INTO pending_enrollments VALUES (?1)", [id])?;
        let result = (|| {
            let transaction = self.write()?;
            // Startup recovery on a second process can claim this reservation first.
            // A writer must own it before the native replacement begins.
            if transaction.execute("DELETE FROM pending_enrollments WHERE pairing_id=?1", [id])?
                != 1
            {
                return Err(StorageError::Busy);
            }
            let pairing = Self::insert_pairing(&transaction, id, profile)?;
            transaction.execute(
                "INSERT INTO pairing_routes(pairing_id, endpoints) VALUES (?1, ?2)",
                params![id, encode(&endpoints)?],
            )?;
            vault.replace(&VaultSlot::new(id, CredentialKind::BearerToken), bearer)?;
            transaction.commit()?;
            Ok(pairing)
        })();
        if result.is_err() {
            let _ = self.retire_incomplete_enrollments();
            let _ = self.retry_credential_cleanup(vault);
        }
        result
    }

    pub(crate) fn retire_incomplete_enrollments(&mut self) -> StorageResult<()> {
        let transaction = self.write()?;
        transaction.execute_batch(
            "INSERT OR IGNORE INTO retired_credentials SELECT pairing_id FROM pending_enrollments;
             DELETE FROM pending_enrollments;",
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn endpoints(&self, pairing: &Pairing) -> StorageResult<Vec<String>> {
        let snapshot = self.pairing_snapshot(pairing)?;
        let value: Option<String> = snapshot
            .query_row(
                "SELECT endpoints FROM pairing_routes WHERE pairing_id=?1",
                [pairing.id],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|s| decode(&s))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub(crate) fn save_endpoints(
        &mut self,
        pairing: &Pairing,
        endpoints: &[String],
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        transaction.execute(
            "INSERT INTO pairing_routes(pairing_id, endpoints) VALUES (?1, ?2)
             ON CONFLICT(pairing_id) DO UPDATE SET endpoints=excluded.endpoints
             WHERE endpoints<>excluded.endpoints",
            params![pairing.id, encode(&endpoints)?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn check_pairing(&self, pairing: &Pairing) -> StorageResult<()> {
        pairing.require_current(&self.connection)
    }
}
