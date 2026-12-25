// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise failure handling without relying on a platform network monitor.

use super::{enroll, host, open, operator, wait_until};
use crate::{
    harness::{DeviceVault, TestResult, with_gateway},
    local_storage::{database_path, input, layout},
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        connection::{AuthenticationState, ConnectionState},
        identifiers::LocalMessageId,
        lifecycle::NetworkState,
    },
    runtime::{RoamieRuntime, RuntimeConfig, RuntimeError},
    storage::{CredentialKind, LocalStore, SecretBytes, StorageError},
};
use sdk::{CreatePairingRequest, ReconnectPolicy};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn revoked_token_stops_automatic_recovery_and_cannot_queue_another_send() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let admin = operator(&client, &id)?;
        let dirs = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&dirs, vault.clone(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let token = admin
            .tokens()
            .list()
            .await?
            .into_iter()
            .find(|token| token.policy.source_id == pairing.channel().source_id)
            .ok_or("missing test token")?;
        let mut changes = runtime.subscribe();
        assert!(admin.tokens().revoke(&token.id).await?);
        changes.wait_for(|state| state.last_error.is_some()).await?;
        let state = runtime.status();
        assert_eq!(state.last_error, Some(RoamieError::TokenRevoked.into()));
        let env = state.environment.ok_or("missing environment")?;
        assert_eq!(env.authentication, AuthenticationState::Revoked);
        assert_eq!(env.data, ConnectionState::Disconnected);
        assert_eq!(
            session
                .enqueue(input(LocalMessageId::new(1)?), vec![])
                .await,
            Err(RoamieError::TokenRevoked.into())
        );
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        runtime.update_host(host()).await?;
        assert_eq!(
            runtime.current_session().ok_or("lost session")?.id(),
            session.id()
        );
        assert_eq!(runtime.status().last_error, state.last_error);
        runtime.shutdown().await?;

        let restarted = open(&dirs, vault, offline).await?;
        assert!(restarted.launch_pairing().await?.is_none());
        assert!(matches!(
            restarted.activate(&pairing).await,
            Err(RuntimeError::Domain(RoamieError::TokenRevoked))
        ));
        assert!(restarted.current_session().is_none());
        restarted.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wrong_control_source_fails_before_sending_and_does_not_expose_the_token() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let admin = operator(&client, &id)?;
        let runtime = open(&dirs, vault.clone(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let mut store = LocalStore::open(&dirs)?;
        let secret = SecretBytes::new(b"roamie-operator-fixture".to_vec())?;
        store.set_credential(
            &pairing,
            CredentialKind::BearerToken,
            Some(&secret),
            vault.as_ref(),
        )?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        let session = runtime.activate(&pairing).await?;
        session
            .enqueue(input(LocalMessageId::new(12)?), vec![])
            .await?;
        let mut changes = runtime.subscribe();
        runtime.update_host(host()).await?;
        changes.wait_for(|state| state.last_error.is_some()).await?;
        let status = runtime.status();
        assert_eq!(status.last_error, Some(RoamieError::ChannelMismatch.into()));
        assert!(!format!("{status:?}").contains("roamie-operator-fixture"));
        let active = runtime.current_session().ok_or("missing session")?;
        assert!(matches!(
            active.snapshot().await,
            Err(RuntimeError::Domain(RoamieError::MachineIdentityMismatch))
        ));
        // Verify durable attempts without granting a rejected session read access.
        let database = rusqlite::Connection::open(database_path(root.path()))?;
        let attempted: Vec<i64> = database
            .prepare("SELECT attempts FROM outbox")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(attempted, vec![0]);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reconnect_reloads_verified_endpoints_and_ignores_the_previous_generation() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let config = RuntimeConfig {
            response_timeout: Duration::from_secs(5),
            reconnect: ReconnectPolicy {
                initial_delay: Duration::from_millis(60),
                max_delay: Duration::from_millis(100),
                max_attempts: Some(5),
            },
            ..RuntimeConfig::default()
        };
        let runtime = RoamieRuntime::open(
            layout(root.path())?,
            Arc::new(DeviceVault::default()),
            host(),
            config,
            |_| {},
        )
        .await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        assert_eq!(
            runtime
                .set_endpoints(&pairing, vec!["http://example.invalid".into()])
                .await,
            Err(RuntimeError::InvalidEndpoint)
        );
        let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        runtime
            .set_endpoints(&pairing, vec![format!("http://{}", stalled.local_addr()?)])
            .await?;
        let old = runtime.activate(&pairing).await?;
        let (socket, _) = stalled.accept().await?;
        old.enqueue(input(LocalMessageId::new(8)?), vec![]).await?;
        runtime.set_endpoints(&pairing, client.endpoints()).await?;
        drop(socket);
        drop(stalled);
        let snapshot = wait_until(&runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.messages.len() == 1
        })
        .await?;
        assert_ne!(&snapshot.version.session_id, old.id());
        assert_eq!(old.end().await, Err(RoamieError::StaleSession.into()));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn another_owner_removing_the_pairing_retires_its_open_runtime() -> TestResult {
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
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let _ = LocalStore::open(&dirs)?.remove_pairing(&pairing, vault.as_ref())?;
        assert_eq!(
            session.snapshot().await,
            Err(RuntimeError::Storage(StorageError::PairingRemoved))
        );
        assert!(runtime.current_session().is_none());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
