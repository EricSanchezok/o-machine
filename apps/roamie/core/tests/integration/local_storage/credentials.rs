// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, database_path, identity, input, layout, online, register};
use o_machine_roamie_core::{
    contract::identifiers::LocalMessageId,
    storage::{
        CredentialKind, RemovalStatus, SecretBytes, SecretVault, StorageError, VaultError,
        VaultSlot,
    },
};
use std::{
    collections::BTreeMap,
    fs,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
struct DeviceVault {
    locked: AtomicBool,
    items: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl DeviceVault {
    fn unlocked(&self) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, Vec<u8>>>, VaultError> {
        if self.locked.load(Ordering::Relaxed) {
            return Err(VaultError::Locked);
        }
        self.items.lock().map_err(|_| VaultError::Unavailable)
    }
}

impl SecretVault for DeviceVault {
    fn read(&self, slot: &VaultSlot) -> Result<Option<SecretBytes>, VaultError> {
        self.unlocked()?
            .get(slot.account())
            .cloned()
            .map(SecretBytes::new)
            .transpose()
    }
    fn replace(&self, slot: &VaultSlot, secret: &SecretBytes) -> Result<(), VaultError> {
        self.unlocked()?
            .insert(slot.account().into(), secret.expose().to_vec());
        Ok(())
    }
    fn delete(&self, slot: &VaultSlot) -> Result<(), VaultError> {
        self.unlocked()?.remove(slot.account());
        Ok(())
    }
}

#[test]
fn locked_cleanup_survives_restart_and_never_targets_a_replacement() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let vault = DeviceVault::default();
    let old = register(&mut store, &id)?;
    let mut stale = store.restore_session(&old, &id, online(), 5)?;
    let bearer = CredentialKind::BearerToken;
    assert!(store.read_credential(&old, bearer, &vault)?.is_none());
    let synthetic = SecretBytes::new(b"SYNTHETIC-VALUE-ONLY-IN-THE-VAULT".to_vec())?;
    for kind in [bearer, CredentialKind::PushPrivateKey] {
        store.set_credential(&old, kind, Some(&synthetic), &vault)?;
    }
    assert_eq!(vault.unlocked()?.len(), 2);
    for file in fs::read_dir(database_path(root.path()).parent().ok_or("parent")?)? {
        let bytes = fs::read(file?.path())?;
        assert!(
            !bytes
                .windows(synthetic.expose().len())
                .any(|window| window == synthetic.expose())
        );
    }
    vault.locked.store(true, Ordering::Relaxed);
    assert!(matches!(
        store.read_credential(&old, bearer, &vault),
        Err(StorageError::Vault(VaultError::Locked))
    ));
    assert_eq!(
        store.remove_pairing(&old, &vault)?,
        RemovalStatus::CredentialsPending(VaultError::Locked)
    );
    drop(store);
    vault.locked.store(false, Ordering::Relaxed);
    let mut store = LocalStore::open(&dirs)?;
    assert!(store.pairings()?.is_empty());
    let replacement = register(&mut store, &id)?;
    let second = SecretBytes::new(b"replacement".to_vec())?;
    store.set_credential(&replacement, bearer, Some(&second), &vault)?;
    assert_eq!(
        store.set_credential(&old, bearer, Some(&synthetic), &vault),
        Err(StorageError::PairingRemoved)
    );
    assert_eq!(
        store.transition(&mut stale, |chat| chat
            .enqueue_message(input(LocalMessageId::new(7)?), &id)),
        Err(StorageError::ReloadRequired)
    );
    assert_eq!(
        store.retry_credential_cleanup(&vault)?,
        RemovalStatus::Complete
    );
    assert_eq!(
        store.retry_credential_cleanup(&vault)?,
        RemovalStatus::Complete
    );
    assert_eq!(vault.unlocked()?.len(), 1);
    let value = store
        .read_credential(&replacement, bearer, &vault)?
        .ok_or("new token missing")?;
    assert_eq!(value.expose(), second.expose());
    Ok(())
}

#[test]
fn removal_refuses_pending_deliveries_without_deleting_credentials() -> TestResult {
    let root = tempfile::tempdir()?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let vault = DeviceVault::default();
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 5)?;
    let local = LocalMessageId::new(77)?;
    store.set_credential(
        &pairing,
        CredentialKind::BearerToken,
        Some(&SecretBytes::new(vec![1])?),
        &vault,
    )?;
    store.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    assert_eq!(
        store.remove_pairing(&pairing, &vault),
        Err(StorageError::PendingDeliveries { count: 1 })
    );
    assert_eq!(vault.unlocked()?.len(), 1);
    store.transition(&mut session, |chat| chat.discard_unsent_message(local, &id))?;
    assert_eq!(
        store.remove_pairing(&pairing, &vault)?,
        RemovalStatus::Complete
    );
    assert!(store.pairings()?.is_empty());
    assert!(vault.unlocked()?.is_empty());
    Ok(())
}
