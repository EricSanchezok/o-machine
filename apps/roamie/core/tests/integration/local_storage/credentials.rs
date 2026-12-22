// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, database_path, identity, input, layout, online, register};
use crate::harness::DeviceVault;
use o_machine_roamie_core::{
    contract::identifiers::LocalMessageId,
    storage::{
        CredentialKind, RemovalStatus, SecretBytes, SecretVault, StorageError, VaultError,
        VaultSlot,
    },
};
use std::{
    fs,
    sync::{Mutex, atomic::Ordering},
};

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

/// Execute a second connection's work while native storage is returning a value.
/// Holding the SQLite writer lock across the callback would block the peer writer.
struct ConcurrentRead<F>(F);

impl<F: Fn() + Send + Sync> SecretVault for ConcurrentRead<F> {
    fn read(&self, _: &VaultSlot) -> Result<Option<SecretBytes>, VaultError> {
        (self.0)();
        Ok(Some(SecretBytes::new(vec![1])?))
    }
    fn replace(&self, _: &VaultSlot, _: &SecretBytes) -> Result<(), VaultError> {
        panic!("unexpected replacement")
    }
    fn delete(&self, _: &VaultSlot) -> Result<(), VaultError> {
        panic!("unexpected deletion")
    }
}

#[test]
fn native_read_allows_peer_writes_and_rechecks_identity_before_returning_bytes() -> TestResult {
    use o_machine_roamie_core::{contract::voice::VoiceInputFormat, storage::Preferences};

    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let mut reader = LocalStore::open(&directories)?;
    let id = identity(1)?;
    let old = register(&mut reader, &id)?;
    let other = register(&mut reader, &identity(2)?)?;
    let peer = Mutex::new(LocalStore::open(&directories)?);
    let preferences = Preferences {
        voice_input_format: VoiceInputFormat::Dictation,
    };
    let unrelated_write = ConcurrentRead(|| {
        let mut store = peer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(store.set_preferences(&other, preferences), Ok(()));
    });
    assert!(
        reader
            .read_credential(&old, CredentialKind::BearerToken, &unrelated_write)?
            .is_some()
    );
    assert_eq!(reader.preferences(&other)?, Some(preferences));

    let replace_pairing = ConcurrentRead(|| {
        let mut store = peer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            store.remove_pairing(&old, &DeviceVault::default()),
            Ok(RemovalStatus::Complete)
        );
        assert!(register(&mut store, &id).is_ok());
    });
    assert!(matches!(
        reader.read_credential(&old, CredentialKind::BearerToken, &replace_pairing),
        Err(StorageError::PairingRemoved)
    ));
    Ok(())
}

#[test]
fn stale_handles_report_removal_and_cannot_clear_a_new_pairings_media() -> TestResult {
    use o_machine_roamie_core::contract::identifiers::LocalAttachmentId;
    use proto::BlobId;

    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let id = identity(1)?;
    let old = register(&mut store, &id)?;
    let blob = BlobId::new("blob:shared")?;
    let local = LocalMessageId::new(1)?;
    let attachment = LocalAttachmentId::new(2)?;
    assert!(store.history(&old, None, 1)?.messages.is_empty());
    assert!(store.bot_activity(&old)?.is_empty());
    assert!(store.staged_attachment(&old, local, attachment)?.is_none());
    assert!(store.cached_media(&old, &blob)?.is_none());
    assert_eq!(store.clear_media_cache(&old)?, 0);
    store.cache_media(&old, &blob, b"old", 10)?;
    assert_eq!(
        store.remove_pairing(&old, &DeviceVault::default())?,
        RemovalStatus::Complete
    );
    let new = register(&mut store, &id)?;
    store.cache_media(&new, &blob, b"new", 10)?;
    for error in [
        store.history(&old, None, 1).err(),
        store.bot_activity(&old).err(),
        store.cached_media(&old, &blob).err(),
        store.staged_attachment(&old, local, attachment).err(),
        store.clear_media_cache(&old).err(),
        store.media_cache_bytes(&old).err(),
        store.preferences(&old).err(),
        store.cache_media(&old, &blob, b"stale", 10).err(),
    ] {
        assert_eq!(error, Some(StorageError::PairingRemoved));
    }
    assert_eq!(store.cached_media(&new, &blob)?, Some(b"new".to_vec()));
    Ok(())
}

#[test]
fn failed_media_cleanup_survives_reopen_without_blocking_credential_removal() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let mut store = LocalStore::open(&dirs)?;
    let id = identity(1)?;
    let old = register(&mut store, &id)?;
    let vault = DeviceVault::default();
    let blob = proto::BlobId::new("blob:same")?;
    store.cache_media(&old, &blob, b"old", 10)?;
    store.set_credential(
        &old,
        CredentialKind::BearerToken,
        Some(&SecretBytes::new(vec![1])?),
        &vault,
    )?;
    let directory = dirs.cache_directory();
    let offline = root.path().join("unavailable-cache");
    fs::rename(directory, &offline)?;
    fs::write(directory, b"unavailable")?;
    assert_eq!(store.remove_pairing(&old, &vault)?, RemovalStatus::Complete);
    assert!(vault.unlocked()?.is_empty());
    drop(store);
    fs::remove_file(directory)?;
    fs::rename(offline, directory)?;
    let mut reopened = LocalStore::open(&dirs)?;
    let new = register(&mut reopened, &id)?;
    reopened.cache_media(&new, &blob, b"new", 10)?;
    reopened.retry_media_cleanup()?;
    let cache = rusqlite::Connection::open(directory.join("roamie/media.sqlite3"))?;
    assert_eq!(
        cache.query_row("SELECT count(*) FROM media_cache", [], |row| row
            .get::<_, i32>(0))?,
        1
    );
    assert_eq!(reopened.cached_media(&new, &blob)?, Some(b"new".to_vec()));
    Ok(())
}

#[test]
fn preferences_rejects_a_denied_pairing_without_affecting_other_pairings() -> TestResult {
    use o_machine_roamie_core::{
        RoamieError,
        contract::{connection::AuthenticationState, voice::VoiceInputFormat},
        storage::Preferences,
    };

    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let mut store = LocalStore::open(&dirs)?;
    let denied = register(&mut store, &identity(1)?)?;
    let healthy = register(&mut store, &identity(2)?)?;
    let preferences = Preferences {
        voice_input_format: VoiceInputFormat::Dictation,
    };
    store.set_preferences(&denied, preferences)?;
    store.set_preferences(&healthy, preferences)?;
    assert_eq!(store.preferences(&denied)?, Some(preferences));

    let database = rusqlite::Connection::open(database_path(root.path()))?;
    database.execute(
        "INSERT INTO pairing_denials(pairing_id, authentication)
         SELECT pairing_id, ?1 FROM pairings WHERE machine_id=?2 AND source_id=?3",
        rusqlite::params![
            serde_json::to_string(&AuthenticationState::Expired)?,
            denied.channel().machine_id.as_str(),
            denied.channel().source_id.as_str(),
        ],
    )?;

    assert_eq!(
        store.preferences(&denied),
        Err(StorageError::Domain(RoamieError::AuthenticationExpired))
    );
    assert_eq!(store.preferences(&healthy)?, Some(preferences));
    Ok(())
}
