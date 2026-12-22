// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Credentials can be locked during revocation. Neither a restart nor a
//! second local reader can reopen the pairing while native cleanup waits.

use super::{
    enroll,
    faults::{Reply, with_responses},
    host, open, operator, wait_until,
};
use crate::{
    harness::{DeviceVault, TestResult, with_gateway},
    local_storage::{database_path, input, layout},
};
use axum::http::StatusCode;
use gateway::protocol::PATH_CONTROL;
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        connection::{AuthenticationState, ConnectionState},
        identifiers::LocalMessageId,
        lifecycle::NetworkState,
        voice::VoiceInputFormat,
    },
    runtime::RuntimeError,
    storage::{CredentialKind, LocalStore, Preferences, RemovalStatus, SecretBytes, StorageError},
};
use sdk::CreatePairingRequest;
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn locked_slots_do_not_allow_reopening_or_mutating_a_revoked_channel() -> TestResult {
    with_gateway(|client, id| async move {
        let directory = tempfile::tempdir()?;
        let layout = layout(directory.path())?;
        let vault = Arc::new(DeviceVault::default());
        let admin = operator(&client, &id)?;
        let runtime = open(&layout, vault.clone(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let mut reader = LocalStore::open(&layout)?;
        let preferences = Preferences {
            voice_input_format: VoiceInputFormat::Dictation,
        };
        reader.set_preferences(&pairing, preferences)?;
        assert_eq!(reader.preferences(&pairing)?, Some(preferences));
        let draft = reader.open_composition(&pairing, None)?;
        let revision =
            reader.save_composition(&pairing, None, draft.revision, "waiting".into(), None)?;
        session.pin_progress(None, None).await?;
        let link = runtime.status().progress.ok_or("missing pin")?.reference;
        let token = admin
            .tokens()
            .list()
            .await?
            .into_iter()
            .find(|t| t.policy.source_id == pairing.channel().source_id)
            .ok_or("missing test token")?;
        let mut changes = runtime.subscribe();
        vault.locked.store(true, Ordering::Relaxed);
        assert!(admin.tokens().revoke(&token.id).await?);
        changes
            .wait_for(|s| s.last_error == Some(RoamieError::TokenRevoked.into()))
            .await?;
        assert!(runtime.status().progress.is_none());
        assert!(runtime.open_progress(link).await.is_err());
        assert!(session.snapshot().await.is_err());
        assert!(matches!(
            reader.open_composition(&pairing, None),
            Err(StorageError::Domain(RoamieError::TokenRevoked))
        ));
        assert!(
            reader
                .save_composition(&pairing, None, revision, "late".into(), None)
                .is_err()
        );
        assert!(reader.remember_activation(&pairing).is_err());
        assert_eq!(
            reader.preferences(&pairing),
            Err(StorageError::Domain(RoamieError::TokenRevoked))
        );
        runtime.shutdown().await?;

        let mut offline = host();
        offline.network = NetworkState::Offline;
        let restarted = open(&layout, vault.clone(), offline).await?;
        let blocked = restarted
            .pairings()
            .await?
            .pop()
            .ok_or("denial silently removed data")?;
        assert_eq!(blocked.blocked_outbox_count(), Some(0));
        assert!(matches!(
            restarted.activate(&blocked).await,
            Err(RuntimeError::Domain(RoamieError::TokenRevoked))
        ));
        vault.locked.store(false, Ordering::Relaxed);
        assert!(!vault.unlocked()?.is_empty());
        restarted.on_unlocked().await?;
        assert!(vault.unlocked()?.is_empty());
        assert!(
            reader
                .set_credential(
                    &pairing,
                    CredentialKind::BearerToken,
                    Some(&SecretBytes::new(vec![1])?),
                    vault.as_ref()
                )
                .is_err()
        );
        assert!(restarted.activate(&pairing).await.is_err());
        assert!(restarted.launch_pairing().await?.is_none());
        let database = rusqlite::Connection::open(database_path(directory.path()))?;
        let retained: i64 = database.query_row(
            "SELECT count(*) FROM compositions WHERE local_id=?1",
            [revision.get().to_be_bytes()],
            |row| row.get(0),
        )?;
        assert_eq!(retained, 1);
        assert_eq!(
            restarted.remove_pairing(&blocked).await?,
            RemovalStatus::Complete
        );
        restarted.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn clearing_a_blocked_outbox_requires_the_original_pairing_and_exact_count() -> TestResult {
    with_responses(async |connected| {
        let runtime = &connected.runtime;
        let pairing = runtime.launch_pairing().await?.ok_or("missing selection")?;
        let session = &connected.session;
        // Hold the first upload so no message can leave the device.
        let held = connected.hold_reply("/v1/blobs?name=blocked", Reply::Forward)?;
        connected.enqueue_attachment(17, "blocked", 23).await?;
        held.arrived.await?;
        assert_eq!(
            runtime.abandon_blocked_outbox(&pairing, 1).await,
            Err(RoamieError::InvalidTransition.into())
        );
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        assert!(session.model_choices().await.is_err());
        let _ = held.release.send(());
        assert!(
            session
                .enqueue(input(LocalMessageId::new(18)?), vec![])
                .await
                .is_err()
        );
        let blocked = runtime.pairings().await?.pop().ok_or("lost pairing")?;
        assert_eq!(blocked.blocked_outbox_count(), Some(1));
        assert_eq!(
            runtime.remove_pairing(&blocked).await,
            Err(StorageError::PendingDeliveries { count: 1 }.into())
        );
        assert_eq!(
            runtime.abandon_blocked_outbox(&blocked, 2).await,
            Err(RoamieError::StaleOperation.into())
        );
        assert_eq!(runtime.pairings().await?[0].blocked_outbox_count(), Some(1));
        runtime.abandon_blocked_outbox(&blocked, 1).await?;
        assert!(runtime.abandon_blocked_outbox(&pairing, 1).await.is_err());
        assert_eq!(runtime.pairings().await?[0].blocked_outbox_count(), Some(0));
        assert_eq!(
            runtime.remove_pairing(&blocked).await?,
            RemovalStatus::Complete
        );
        assert!(runtime.pairings().await?.is_empty());
        assert!(runtime.abandon_blocked_outbox(&pairing, 1).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_revoked_widget_target_never_invalidates_the_other_active_pairing() -> TestResult {
    with_responses(async |connected| {
        let runtime = &connected.runtime;
        let original = runtime.launch_pairing().await?.ok_or("missing selection")?;
        connected.session.pin_progress(None, None).await?;
        let reference = runtime.status().progress.ok_or("missing pin")?.reference;
        let other = enroll(
            runtime,
            &connected.admin,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let healthy = runtime.activate(&other).await?;
        wait_until(runtime, |_| true).await?;
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        assert!(matches!(
            runtime.open_progress(reference).await,
            Err(RuntimeError::Domain(RoamieError::AuthenticationExpired))
        ));
        assert!(runtime.status().progress.is_none());
        assert!(runtime.launch_pairing().await?.as_ref() == Some(&other));
        assert!(runtime.activate(&original).await.is_err());
        assert_eq!(
            runtime
                .current_session()
                .ok_or("lost healthy session")?
                .id(),
            healthy.id()
        );
        healthy.snapshot().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn persisted_denial_from_another_process_fails_active_session_and_blocks_preferences()
-> TestResult {
    with_gateway(|client, id| async move {
        let directory = tempfile::tempdir()?;
        let layout = layout(directory.path())?;
        let vault = Arc::new(DeviceVault::default());
        let admin = operator(&client, &id)?;
        let runtime = open(&layout, vault.clone(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;

        let mut reader = LocalStore::open(&layout)?;
        let preferences = Preferences {
            voice_input_format: VoiceInputFormat::Dictation,
        };
        reader.set_preferences(&pairing, preferences)?;
        assert_eq!(reader.preferences(&pairing)?, Some(preferences));

        // Simulate a peer process persisting a terminal denial into the shared store.
        let peer = rusqlite::Connection::open(database_path(directory.path()))?;
        peer.execute(
            "INSERT INTO pairing_denials(pairing_id, authentication)
             SELECT pairing_id, ?1 FROM pairings",
            [serde_json::to_string(&AuthenticationState::Revoked)?],
        )?;

        assert_eq!(
            reader.preferences(&pairing),
            Err(StorageError::Domain(RoamieError::TokenRevoked))
        );
        assert_eq!(
            session.snapshot().await,
            Err(RoamieError::TokenRevoked.into())
        );

        let status = runtime.status();
        assert_eq!(status.last_error, Some(RoamieError::TokenRevoked.into()));
        let env = status.environment.ok_or("missing environment")?;
        assert_eq!(env.authentication, AuthenticationState::Revoked);
        assert_eq!(env.data, ConnectionState::Disconnected);
        assert_eq!(env.signal, ConnectionState::Disconnected);
        assert!(runtime.launch_pairing().await?.is_none());
        assert!(vault.unlocked()?.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
