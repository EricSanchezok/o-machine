// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQLite holds only opaque pairing identifiers. A native vault owns secret material.

use std::fmt;
use thiserror::Error;
use zeroize::Zeroizing;

use super::{LocalStore, Pairing, StorageError, StorageResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum VaultError {
    #[error("unlock the device to access the credential")]
    Locked,
    #[error("the device credential store is unavailable")]
    Unavailable,
    #[error("the stored credential is invalid")]
    InvalidCredential,
}

/// Single-owner bytes. No cloning or serialization through the general mobile contracts.
pub struct SecretBytes(Zeroizing<Vec<u8>>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Result<Self, VaultError> {
        let bytes = Zeroizing::new(bytes);
        if bytes.is_empty() || bytes.len() > 64 * 1024 {
            return Err(VaultError::InvalidCredential);
        }
        Ok(Self(bytes))
    }

    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretBytes([redacted])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    BearerToken,
    PushPrivateKey,
}

pub struct VaultSlot(String);

impl VaultSlot {
    pub(super) fn new(pairing_id: [u8; 16], kind: CredentialKind) -> Self {
        let suffix = match kind {
            CredentialKind::BearerToken => "bearer",
            CredentialKind::PushPrivateKey => "push",
        };
        Self(format!(
            "roamie-v1-{:032x}-{suffix}",
            u128::from_be_bytes(pairing_id)
        ))
    }

    /// A background notification may look up only an exact local push slot.
    /// The instance ID comes from the host's consent list, never an intent.
    pub(crate) fn push_for_instance(instance_id: &str) -> Option<Self> {
        if instance_id.len() != 32
            || !instance_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return None;
        }
        let value = u128::from_str_radix(instance_id, 16).ok()?;
        Some(Self::new(
            value.to_be_bytes(),
            CredentialKind::PushPrivateKey,
        ))
    }

    pub fn account(&self) -> &str {
        &self.0
    }
}

/// Synchronous host calls on the storage worker. Never reenter that worker. Replacement must
/// be atomic. A missing item is a successful deletion and reads as `None`.
pub trait SecretVault: Send + Sync {
    fn read(&self, slot: &VaultSlot) -> Result<Option<SecretBytes>, VaultError>;
    fn replace(&self, slot: &VaultSlot, secret: &SecretBytes) -> Result<(), VaultError>;
    fn delete(&self, slot: &VaultSlot) -> Result<(), VaultError>;
}

/// Local removal has committed in both cases. Retry pending erasure after unlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum RemovalStatus {
    Complete,
    CredentialsPending(VaultError),
}

impl LocalStore {
    /// Native reads can block. Check the incarnation on both sides of the call,
    /// including failures, without holding a SQLite transaction across the bridge.
    pub fn read_credential(
        &self,
        pairing: &Pairing,
        kind: CredentialKind,
        vault: &dyn SecretVault,
    ) -> StorageResult<Option<SecretBytes>> {
        pairing.require_current(&self.connection)?;
        let result = vault.read(&VaultSlot::new(pairing.id, kind));
        pairing.require_current(&self.connection)?;
        Ok(result?)
    }

    /// Passing `None` revokes the local credential without dropping pending work.
    pub fn set_credential(
        &mut self,
        pairing: &Pairing,
        kind: CredentialKind,
        value: Option<&SecretBytes>,
        vault: &dyn SecretVault,
    ) -> StorageResult<()> {
        // A writer must finish before retirement can journal deletion. Otherwise
        // a suspended replacement could recreate an already retired native item.
        let lock = self.write()?;
        pairing.require_current(&lock)?;
        let slot = VaultSlot::new(pairing.id, kind);
        match value {
            Some(bytes) => vault.replace(&slot, bytes)?,
            None => vault.delete(&slot)?,
        }
        Ok(())
    }

    pub fn remove_pairing(
        &mut self,
        pairing: &Pairing,
        vault: &dyn SecretVault,
    ) -> StorageResult<RemovalStatus> {
        let transaction = self.write()?;
        pairing.access_denial(&transaction)?;
        let count: i64 = transaction.query_row(
            "SELECT count(*) FROM outbox WHERE pairing_id=?1",
            [pairing.id],
            |row| row.get(0),
        )?;
        let count = u64::try_from(count).map_err(|_| StorageError::Corrupt)?;
        if count != 0 {
            return Err(StorageError::PendingDeliveries { count });
        }
        transaction.execute(
            "INSERT OR IGNORE INTO retired_credentials(pairing_id) VALUES (?1)",
            [pairing.id],
        )?;
        transaction.execute(
            "INSERT INTO retired_media(pairing_id) VALUES (?1)",
            [pairing.id],
        )?;
        transaction.execute("DELETE FROM pairings WHERE pairing_id=?1", [pairing.id])?;
        transaction.commit()?;
        let credentials = self.erase_retired(pairing.id, vault);
        // A busy cache must never delay vault erasure. The durable record keeps
        // the cleanup retryable if the cache is currently unavailable.
        let _ = self.retry_media_cleanup();
        credentials
    }

    /// Run on startup and after unlocking. An interrupted erase can safely run again.
    pub fn retry_credential_cleanup(
        &mut self,
        vault: &dyn SecretVault,
    ) -> StorageResult<RemovalStatus> {
        let pending = self
            .connection
            .prepare("SELECT pairing_id FROM retired_credentials")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<[u8; 16]>>>()?;
        let mut result = RemovalStatus::Complete;
        for id in pending {
            if let status @ RemovalStatus::CredentialsPending(_) = self.erase_retired(id, vault)? {
                result = status;
            }
        }
        Ok(result)
    }

    pub(super) fn erase_retired(
        &mut self,
        id: [u8; 16],
        vault: &dyn SecretVault,
    ) -> StorageResult<RemovalStatus> {
        for kind in [CredentialKind::BearerToken, CredentialKind::PushPrivateKey] {
            if let Err(error) = vault.delete(&VaultSlot::new(id, kind)) {
                return Ok(RemovalStatus::CredentialsPending(error));
            }
        }
        self.connection
            .execute("DELETE FROM retired_credentials WHERE pairing_id=?1", [id])?;
        Ok(RemovalStatus::Complete)
    }
}
