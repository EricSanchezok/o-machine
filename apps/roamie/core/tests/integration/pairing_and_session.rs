// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loss of transport and process lifetime must never change the identity of a queued send.

use super::{
    harness::{DeviceVault, TestResult, with_gateway},
    local_storage::{input, layout},
    runtime::{enroll, host, open, operator, wait_until},
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        connection::ConnectionState,
        identifiers::LocalMessageId,
        lifecycle::{ApplicationState, NetworkState},
    },
    runtime::{MobilePlatform, RuntimeError},
    storage::{LocalStore, StorageError, VaultError},
};
use proto::SourceId;
use sdk::CreatePairingRequest;
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn verified_pairing_recovers_offline_fifo_after_restart_and_fences_old_callbacks()
-> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let directories = layout(root.path())?;
        let admin = operator(&client, &id)?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&directories, vault.clone(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let initial = runtime.activate(&pairing).await?;
        let ready = wait_until(&runtime, |_| true).await?;
        assert_eq!(ready.environment.signal, ConnectionState::Disconnected);
        assert!(matches!(
            initial.discover_services().await,
            Err(RuntimeError::PermissionDenied)
        ));
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        for id in 1..=5 {
            initial
                .enqueue(input(LocalMessageId::new(id)?), Vec::new())
                .await?;
        }
        assert!(matches!(
            runtime.remove_pairing(&pairing).await,
            Err(RuntimeError::Storage(StorageError::PendingDeliveries {
                count: 5
            }))
        ));
        runtime.shutdown().await?;
        assert_eq!(initial.snapshot().await, Err(RuntimeError::Closed));

        let runtime = open(&directories, vault, offline).await?;
        let paired = runtime.pairings().await?.pop().ok_or("lost pairing")?;
        assert!(pairing == paired);
        let local = runtime.activate(&paired).await?;
        assert_eq!(local.snapshot().await?.chat.outbox.len(), 5);
        runtime.update_host(host()).await?;
        assert_eq!(
            local.snapshot().await,
            Err(RoamieError::StaleSession.into())
        );
        let current = wait_until(&runtime, |snapshot| {
            snapshot.chat.outbox.is_empty()
                && snapshot
                    .chat
                    .history
                    .last_synchronized_event_id
                    .is_some_and(|id| id.get() == 5)
        })
        .await?;
        assert_eq!(current.chat.messages.len(), 3);
        let session = runtime.current_session().ok_or("no active session")?;
        let history = current.chat.history;
        let page = history.earlier_page.ok_or("no earlier rows")?;
        assert_eq!(session.load_earlier(page.before, 10).await?, 2);
        let snapshot = session.snapshot().await?;
        assert_eq!(
            snapshot
                .chat
                .messages
                .iter()
                .filter_map(|m| m.local_message_id.map(LocalMessageId::get))
                .collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        assert_eq!(runtime.on_memory_warning(1).await?, 4);
        assert_eq!(session.snapshot().await?.chat.messages.len(), 1);
        assert_eq!(runtime.on_memory_warning(0).await?, 1);
        let resume = session
            .snapshot()
            .await?
            .chat
            .history
            .earlier_page
            .ok_or("no cached page")?;
        assert_eq!(resume.before, None);
        assert_eq!(session.load_earlier(resume.before, 3).await?, 3);
        let earlier = session
            .snapshot()
            .await?
            .chat
            .history
            .earlier_page
            .ok_or("no earlier page")?;
        assert_eq!(session.load_earlier(earlier.before, 2).await?, 2);
        assert_eq!(session.snapshot().await?.chat, snapshot.chat);
        let durable = LocalStore::open(&directories)?;
        assert_eq!(durable.history(&paired, None, 10)?.messages.len(), 5);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn failed_vault_write_never_publishes_a_partial_pairing() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let directories = layout(root.path())?;
        let admin = operator(&client, &id)?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&directories, vault.clone(), host()).await?;
        let first = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        vault.locked.store(true, Ordering::Relaxed);
        let ticket = admin
            .pairing()
            .create(&CreatePairingRequest::data_only(None))
            .await?;
        assert!(matches!(
            runtime
                .pair(&ticket.uri, MobilePlatform::Android, None)
                .await,
            Err(RuntimeError::Storage(StorageError::Vault(
                VaultError::Locked
            )))
        ));
        assert!(runtime.pairings().await? == [first.clone()]);
        assert!(matches!(
            runtime.activate(&first).await,
            Err(RuntimeError::Storage(StorageError::Vault(
                VaultError::Locked
            )))
        ));
        vault.locked.store(false, Ordering::Relaxed);
        runtime.maintain_storage().await?;
        assert_eq!(vault.unlocked()?.len(), 1);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn switching_away_and_back_invalidates_old_handles_and_preserves_independent_queues()
-> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let directories = layout(root.path())?;
        let admin = operator(&client, &id)?;
        let runtime = open(&directories, Arc::default(), host()).await?;
        let first = enroll(
            &runtime,
            &admin,
            CreatePairingRequest::data_only(Some(SourceId::new("phone:a")?)),
        )
        .await?;
        let second = enroll(
            &runtime,
            &admin,
            CreatePairingRequest::data_only(Some(SourceId::new("phone:b")?)),
        )
        .await?;
        let mut background = host();
        background.application = ApplicationState::Background;
        runtime.update_host(background).await?;
        let old = runtime.activate(&first).await?;
        old.enqueue(input(LocalMessageId::new(41)?), vec![]).await?;
        let other = runtime.activate(&second).await?;
        assert!(other.snapshot().await?.chat.outbox.is_empty());
        let replacement = runtime.activate(&first).await?;
        assert_ne!(replacement.id(), old.id());
        assert_eq!(
            old.discard_unsent(LocalMessageId::new(41)?).await,
            Err(RoamieError::StaleSession.into())
        );
        assert_eq!(other.end().await, Err(RoamieError::StaleSession.into()));
        assert_eq!(replacement.snapshot().await?.chat.outbox.len(), 1);
        runtime.update_host(host()).await?;
        let current = wait_until(&runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.history.last_synchronized_event_id.is_some()
        })
        .await?;
        assert_eq!(current.chat.messages.len(), 1);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_wrong_machine_cannot_consume_the_ticket_or_install_a_credential() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let admin = operator(&client, &id)?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&layout(root.path())?, vault.clone(), host()).await?;
        let issued = admin
            .pairing()
            .create(&CreatePairingRequest::data_only(None))
            .await?;
        let mut wrong = issued.ticket;
        wrong.machine_id = proto::MachineId::from_sha256_bytes(&[0xff; 32]);
        assert!(matches!(
            runtime
                .pair(&wrong.to_uri()?, MobilePlatform::Ios, None)
                .await,
            Err(RuntimeError::Domain(RoamieError::MachineIdentityMismatch))
        ));
        assert!(runtime.pairings().await?.is_empty());
        assert!(vault.unlocked()?.is_empty());
        let verified = runtime
            .pair(&issued.uri, MobilePlatform::Android, None)
            .await?;
        assert_eq!(verified.channel().machine_id, id.channel.machine_id);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn background_cancels_an_incomplete_pairing_without_waiting_for_a_network_timeout()
-> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let admin = operator(&client, &id)?;
        let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
        let mut ticket = admin
            .pairing()
            .create(&CreatePairingRequest::full(None))
            .await?
            .ticket;
        let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        ticket.endpoints = vec![format!("http://{}", stalled.local_addr()?)];
        let uri = ticket.to_uri()?;
        let pairing = runtime.pair(&uri, MobilePlatform::Ios, None);
        tokio::pin!(pairing);
        let (_socket, _) = tokio::select! {
            result = stalled.accept()=>result?,
            _ = &mut pairing=>return Err("pairing bypassed the stalled route".into()),
        };
        let mut background = host();
        background.application = ApplicationState::Background;
        runtime.update_host(background).await?;
        assert!(matches!(
            pairing.await,
            Err(RuntimeError::Domain(RoamieError::OperationCancelled))
        ));
        assert!(runtime.pairings().await?.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
