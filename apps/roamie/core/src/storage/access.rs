// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A terminal authentication decision outlives every session of this pairing.

use super::{
    CredentialKind, LocalStore, Pairing, RemovalStatus, SecretVault, StorageError, StorageResult,
    VaultSlot, codec::encode, settings_repo::clear_selection,
};
use crate::{RoamieError, contract::connection::AuthenticationState};
use rusqlite::params;

impl LocalStore {
    pub(crate) fn deny_access(
        &mut self,
        pairing: &Pairing,
        reason: AuthenticationState,
        vault: &dyn SecretVault,
    ) -> StorageResult<RemovalStatus> {
        if reason == AuthenticationState::Authenticated {
            return Err(RoamieError::InvalidTransition.into());
        }
        if let Err(error) = self.record_denial(pairing, reason) {
            // Even a failed SQLite commit must not leave a usable offline
            // credential if the independent native store can retire it.
            for kind in [CredentialKind::BearerToken, CredentialKind::PushPrivateKey] {
                let _ = vault.delete(&VaultSlot::new(pairing.id, kind));
            }
            return Err(error);
        }
        self.erase_retired(pairing.id, vault)
    }

    fn record_denial(
        &mut self,
        pairing: &Pairing,
        reason: AuthenticationState,
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.access_denial(&transaction)?;
        transaction.execute(
            "INSERT INTO pairing_denials(pairing_id, authentication) VALUES (?1, ?2)
             ON CONFLICT(pairing_id) DO NOTHING",
            params![pairing.id, encode(&reason)?],
        )?;
        clear_selection(&transaction, pairing)?;
        transaction.execute(
            "INSERT OR IGNORE INTO retired_credentials(pairing_id) VALUES (?1)",
            [pairing.id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The closed channel cannot accept any further deliveries. This action
    /// requires its own explicit confirmation and never removes the pairing.
    pub(crate) fn abandon_blocked_outbox(
        &mut self,
        pairing: &Pairing,
        expected_count: u64,
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        if expected_count == 0 || pairing.access_denial(&transaction)?.is_none() {
            return Err(RoamieError::InvalidTransition.into());
        }
        let abandoned =
            transaction.execute("DELETE FROM outbox WHERE pairing_id=?1", [pairing.id])?;
        if u64::try_from(abandoned).map_err(|_| StorageError::Corrupt)? != expected_count {
            return Err(RoamieError::StaleOperation.into());
        }
        transaction.commit()?;
        Ok(())
    }
}
