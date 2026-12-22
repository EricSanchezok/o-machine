// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cross-owner writes, suspended devices and pre-runtime databases.

use super::{enroll, host, open, operator, wait_until};
use crate::{
    harness::{DeviceVault, TestResult, online, with_gateway},
    local_storage::{input, layout},
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        blob::MessageAttachment,
        identifiers::{LocalAttachmentId, LocalMessageId},
        lifecycle::ApplicationState,
    },
    runtime::RuntimeError,
    storage::{LocalStore, StorageError, VaultError},
};
use sdk::CreatePairingRequest;
use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

fn write_legacy_queue(
    data: &std::path::Path,
    id: &o_machine_roamie_core::contract::machine::SessionId,
) -> TestResult {
    fs::create_dir_all(data)?;
    let database = rusqlite::Connection::open(data.join("roamie.sqlite3"))?;
    database.execute_batch(include_str!(
        "../../../src/storage/migrations/sql/0001_initial.sql"
    ))?;
    database.execute_batch(include_str!(
        "../../../src/storage/migrations/sql/0002_preferences_and_cache.sql"
    ))?;
    database.execute_batch(include_str!(
        "../../../src/storage/migrations/sql/0003_disposable_media.sql"
    ))?;
    database.pragma_update(None, "application_id", i32::from_be_bytes(*b"ROAM"))?;
    database.pragma_update(None, "user_version", 3)?;
    database.execute(
        "INSERT INTO pairings(pairing_id, machine_id, source_id, display_name, planes)
         VALUES (zeroblob(16), ?1, ?2, 'Legacy', ?3)",
        [
            id.channel.machine_id.as_str(),
            id.channel.source_id.as_str(),
            r#"{"data":true,"control":false,"extension":false}"#,
        ],
    )?;
    database.execute_batch(
        r#"
        INSERT INTO outbox(pairing_id, local_id, intent, delivery, attempts) VALUES (
            zeroblob(16), X'00000000000000000000000000000001',
            '{"local_message_id":"1","priority":"high","reply_to":null,
              "content":{"text":"legacy","attachments":[]}}',
            '{"state":"queued"}', 0
        );
        "#,
    )?;
    drop(database);
    Ok(())
}

#[tokio::test]
async fn legacy_pairing_keeps_its_queue_and_vault_slot_when_routes_are_added() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let data = dirs.data_directory().join("roamie");
        write_legacy_queue(&data, &id)?;
        let vault = Arc::new(DeviceVault::default());
        vault.unlocked()?.insert(
            "roamie-v1-00000000000000000000000000000000-bearer".into(),
            b"roamie-loopback-fixture".to_vec(),
        );
        let runtime = open(&dirs, vault.clone(), host()).await?;
        let pairing = runtime.pairings().await?.pop().ok_or("missing pairing")?;
        assert_eq!(pairing.channel(), &id.channel);
        runtime.set_endpoints(&pairing, client.endpoints()).await?;
        runtime.activate(&pairing).await?;
        let result = wait_until(&runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.history.last_synchronized_event_id.is_some()
        })
        .await?;
        assert_eq!(
            result.chat.messages[0].local_message_id,
            Some(LocalMessageId::new(1)?)
        );
        runtime.shutdown().await?;
        let backup = fs::read_dir(data)?
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().contains(".v3-"))
            .ok_or("missing v3 backup")?;
        let original = rusqlite::Connection::open(backup.path())?;
        assert_eq!(
            original.query_row("SELECT count(*) FROM outbox", [], |row| row
                .get::<_, u32>(0))?,
            1
        );
        assert_eq!(vault.unlocked()?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn incomplete_enrollment_is_erased_after_first_unlock_without_touching_existing_slots()
-> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let vault = Arc::new(DeviceVault::default());
    drop(LocalStore::open(&dirs)?);
    let database = rusqlite::Connection::open(dirs.data_directory().join("roamie/roamie.sqlite3"))?;
    // A crash after native write rolls back the enrollment transaction. Only the reservation survives.
    database.execute("INSERT INTO pending_enrollments VALUES (zeroblob(16))", [])?;
    let orphan = "roamie-v1-00000000000000000000000000000000-bearer";
    vault.unlocked()?.insert(orphan.to_owned(), vec![1]);
    vault.unlocked()?.insert("other-slot".into(), vec![2]);
    vault.locked.store(true, Ordering::Relaxed);
    let runtime = open(&dirs, vault.clone(), host()).await?;
    assert!(runtime.pairings().await?.is_empty());
    assert_eq!(
        runtime.status().maintenance_error,
        Some(VaultError::Locked.into())
    );
    vault.locked.store(false, Ordering::Relaxed);
    runtime.on_unlocked().await?;
    assert!(runtime.status().maintenance_error.is_none());
    assert!(!vault.unlocked()?.contains_key(orphan));
    assert_eq!(vault.unlocked()?.get("other-slot"), Some(&vec![2]));
    runtime.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn foreground_and_route_changes_reread_the_queue_and_vault_and_fence_older_work() -> TestResult
{
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&dirs, vault.clone(), host()).await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let active = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let mut background = host();
        background.application = ApplicationState::Background;
        runtime.update_host(background).await?;
        let mut extension = LocalStore::open(&dirs)?;
        let mut other = extension.restore_session(&pairing, active.id(), online(), 10)?;
        let message = LocalMessageId::new(41)?;
        extension.transition(&mut other, |chat| {
            chat.enqueue_message(input(message), active.id())
        })?;
        vault.locked.store(true, Ordering::Relaxed);
        assert_eq!(
            runtime.update_host(host()).await,
            Err(VaultError::Locked.into())
        );
        vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        let synced = wait_until(&runtime, |s| {
            s.chat.messages.len() == 1 && s.chat.outbox.is_empty()
        })
        .await?;
        assert_eq!(synced.chat.messages[0].local_message_id, Some(message));
        let before = runtime.current_session().ok_or("missing session")?;
        runtime.on_network_path_changed().await?;
        assert_eq!(
            before.snapshot().await,
            Err(RoamieError::StaleSession.into())
        );
        let resumed = wait_until(&runtime, |_| true).await?;
        assert_eq!(resumed.chat.messages, synced.chat.messages);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn competing_write_requires_reload_without_acknowledging_an_uncommitted_submission()
-> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&dirs, vault.clone(), host()).await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::full(None),
        )
        .await?;
        let mut background = host();
        background.application = ApplicationState::Background;
        runtime.update_host(background).await?;
        let owner = runtime.activate(&pairing).await?;
        let mut invalid = input(LocalMessageId::new(9)?);
        invalid.draft.attachments.push(MessageAttachment::Staged {
            attachment_id: LocalAttachmentId::new(4)?,
        });
        assert_eq!(
            owner.enqueue(invalid, Vec::new()).await,
            Err(RoamieError::InvalidAttachment.into())
        );
        assert!(owner.snapshot().await?.chat.outbox.is_empty());
        let mut other = LocalStore::open(&dirs)?;
        let mut session = other.restore_session(&pairing, owner.id(), online(), 10)?;
        let prior = LocalMessageId::new(1)?;
        other.transition(&mut session, |chat| {
            chat.enqueue_message(input(prior), owner.id())
        })?;
        assert_eq!(
            owner
                .enqueue(input(LocalMessageId::new(2)?), Vec::new())
                .await,
            Err(RuntimeError::Storage(StorageError::ReloadRequired))
        );
        let replacement = runtime.current_session().ok_or("missing recovery")?;
        let queue = replacement.snapshot().await?.chat.outbox;
        assert_ne!(owner.id(), replacement.id());
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].message.local_message_id, prior);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
