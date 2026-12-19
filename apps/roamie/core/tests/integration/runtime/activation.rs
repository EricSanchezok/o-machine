// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A selected pairing must survive losing its working copy.

use super::{enroll, host, open, operator, wait_until};
use crate::{
    harness::{DeviceVault, TestResult, online, with_gateway},
    local_storage::{input, layout},
};
use o_machine_roamie_core::{
    contract::{
        identifiers::LocalMessageId,
        lifecycle::{ApplicationState, NetworkState},
    },
    runtime::RuntimeError,
    storage::{LocalStore, StorageError, VaultError},
};
use sdk::CreatePairingRequest;
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn first_activation_waits_for_unlock_and_restores_offline_access() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&layout(root.path())?, vault.clone(), host()).await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        vault.locked.store(true, Ordering::Relaxed);
        let result = runtime.activate(&pairing).await;
        assert_eq!(result.err(), Some(VaultError::Locked.into()));
        assert_eq!(runtime.on_unlocked().await, Err(VaultError::Locked.into()));
        assert!(runtime.current_session().is_none());
        assert_eq!(runtime.status().last_error, Some(VaultError::Locked.into()));
        vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        let restored = runtime.current_session().ok_or("offline session missing")?;
        restored
            .enqueue(input(LocalMessageId::new(1)?), vec![])
            .await?;
        runtime.update_host(host()).await?;
        wait_until(&runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.messages.len() == 1
        })
        .await?;
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reload_conflict_during_vault_lock_keeps_only_the_committed_queue() -> TestResult {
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
        let mut other = LocalStore::open(&dirs)?;
        let mut session = other.restore_session(&pairing, owner.id(), online(), 10)?;
        let committed = LocalMessageId::new(1)?;
        other.transition(&mut session, |chat| {
            chat.enqueue_message(input(committed), owner.id())
        })?;
        vault.locked.store(true, Ordering::Relaxed);
        assert_eq!(
            owner.enqueue(input(LocalMessageId::new(2)?), vec![]).await,
            Err(RuntimeError::Storage(StorageError::ReloadRequired))
        );
        assert!(runtime.current_session().is_none());
        assert_eq!(runtime.status().last_error, Some(VaultError::Locked.into()));
        runtime.update_host(host()).await?;
        vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        let replacement = runtime.current_session().ok_or("selection lost")?;
        assert_ne!(replacement.id(), owner.id());
        let snapshot = wait_until(&runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.messages.len() == 1
        })
        .await?;
        assert_eq!(snapshot.chat.messages[0].local_message_id, Some(committed));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn switching_and_cancelling_deferred_opens_never_revive_old_choices() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&layout(root.path())?, vault.clone(), host()).await?;
        let admin = operator(&client, &id)?;
        let first = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let second = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        vault.locked.store(true, Ordering::Relaxed);
        for pairing in [&first, &second] {
            let result = runtime.activate(pairing).await;
            assert_eq!(result.err(), Some(VaultError::Locked.into()));
        }
        assert!(!runtime.cancel_pending_activation(&first).await?);
        vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        let current = runtime
            .current_session()
            .ok_or("no session after unlocking")?;
        assert_eq!(&current.id().channel, second.channel());
        assert!(!runtime.cancel_pending_activation(&second).await?);
        current.end().await?;
        vault.locked.store(true, Ordering::Relaxed);
        assert!(runtime.activate(&first).await.is_err());
        assert!(runtime.cancel_pending_activation(&first).await?);
        vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        runtime.on_network_path_changed().await?;
        assert!(runtime.current_session().is_none());
        assert_eq!(runtime.status().last_error, None);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn retiring_a_locked_pairing_cancels_its_wakeup() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&layout(root.path())?, vault.clone(), host()).await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::full(None),
        )
        .await?;
        vault.locked.store(true, Ordering::Relaxed);
        assert!(runtime.activate(&pairing).await.is_err());
        let _ = runtime.remove_pairing(&pairing).await?;
        vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        assert!(runtime.current_session().is_none());
        assert_eq!(runtime.status().last_error, None);
        assert!(runtime.pairings().await?.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
