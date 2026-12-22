// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    enroll,
    faults::{Reply, with_responses},
    host, open, operator, wait_until,
};
use crate::{
    harness::{DeviceVault, TestResult, with_gateway},
    local_storage::{database_path, layout},
};
use gateway::protocol::PATH_CONTROL;
use o_machine_roamie_core::{
    RoamieError,
    contract::lifecycle::NetworkState,
    runtime::{ProgressDestination, RoamieRuntime, RuntimeError},
};
use rusqlite::Connection;
use sdk::CreatePairingRequest;
use std::sync::Arc;

fn current(runtime: &RoamieRuntime) -> TestResult<String> {
    Ok(runtime
        .status()
        .progress
        .ok_or("missing progress")?
        .reference)
}

#[tokio::test]
async fn progress_survives_restart_but_never_attaches_to_a_replacement() -> TestResult {
    with_gateway(|client, id| async move {
        let admin = operator(&client, &id)?;
        let root = tempfile::tempdir()?;
        let directories = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&directories, vault.clone(), host()).await?;
        let original = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let other = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&original).await?;
        wait_until(&runtime, |_| true).await?;
        assert!(matches!(session.pin_progress(Some(proto::BotId::new("bot_test")?), None).await,
                         Err(RuntimeError::PermissionDenied)));
        session.pin_progress(None, None).await?;
        let link = current(&runtime)?;
        let second = runtime.activate(&other).await?;
        wait_until(&runtime, |_| true).await?;
        assert_eq!(current(&runtime)?, link);
        assert!(!format!("{:?}",runtime.status()).contains(&link));
        assert!(runtime.open_progress("not-a-reference".into()).await.is_err());
        assert_eq!(runtime.current_session().ok_or("changed selection")?.id(), second.id());
        runtime.shutdown().await?;

        let runtime = open(&directories, vault, host()).await?;
        assert_eq!(current(&runtime)?, link);
        runtime.activate(&other).await?;
        wait_until(&runtime, |_| true).await?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        assert!(runtime.open_progress(link.clone()).await.is_err());
        assert!(runtime.launch_pairing().await?.as_ref() == Some(&other));
        runtime.update_host(host()).await?;
        wait_until(&runtime, |_| true).await?;
        let destination = runtime.open_progress(link.clone()).await?;
        assert!(matches!(destination, ProgressDestination::Main {pairing, ..} if pairing == original.instance_id()));
        wait_until(&runtime, |_| true).await?;
        assert!(runtime.launch_pairing().await?.as_ref() == Some(&original));
        assert_eq!(runtime.remove_pairing(&original).await?, o_machine_roamie_core::storage::RemovalStatus::Complete);
        assert!(runtime.status().progress.is_none());
        let new = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        runtime.activate(&new).await?;
        assert!(runtime.open_progress(link).await.is_err());
        assert!(runtime.launch_pairing().await?.as_ref() == Some(&new));
        runtime.shutdown().await?;
        Ok(())
    }).await
}

#[tokio::test]
async fn replacement_and_cancellation_are_bound_to_the_exact_local_choice() -> TestResult {
    with_responses(async |connected| {
        let session = &connected.session;
        let runtime = &connected.runtime;
        let bot = connected.spawn_bot().await?;
        session.pin_progress(None, None).await?;
        let previous = current(runtime)?;
        assert!(session.pin_progress(Some(bot.clone()), None).await.is_err());
        session
            .pin_progress(Some(bot.clone()), Some(previous.clone()))
            .await?;
        let link = current(runtime)?;
        assert_ne!(link, previous);
        assert!(runtime.open_progress(previous.clone()).await.is_err());
        assert!(runtime.unpin_progress(previous).await.is_err());
        let destination = runtime.open_progress(link.clone()).await?;
        assert!(
            matches!(destination, ProgressDestination::Bot {activity,..} if activity.bot_id == bot)
        );
        runtime.unpin_progress(link.clone()).await?;
        assert!(runtime.status().progress.is_none());
        assert!(runtime.open_progress(link).await.is_err());
        let mut thread = session.open_bot(bot).await?;
        super::bots::ready(&mut thread).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn delayed_progress_proof_cannot_override_a_later_machine_choice() -> TestResult {
    with_responses(async |connected| {
        let runtime = &connected.runtime;
        let original = &connected.session;
        let next = enroll(
            runtime,
            &connected.admin,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        original.pin_progress(None, None).await?;
        let held = connected.hold_reply(PATH_CONTROL, Reply::Forward)?;
        let opening = tokio::spawn({
            let runtime = runtime.clone();
            let reference = current(&runtime)?;
            async move { runtime.open_progress(reference).await }
        });
        held.arrived.await?;
        let new = runtime.activate(&next).await?;
        held.release.send(()).map_err(|()| "proof was cancelled")?;
        assert!(matches!(
            opening.await?,
            Err(RuntimeError::Domain(RoamieError::StaleSession))
        ));
        assert_eq!(
            runtime.current_session().ok_or("new session lost")?.id(),
            new.id()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn expired_progress_disappears_on_boot_before_any_network_request() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let directories = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&directories, vault.clone(), host()).await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::full(None),
        )
        .await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        session.pin_progress(None, None).await?;
        let reference = current(&runtime)?;
        runtime.shutdown().await?;
        // Small wall-clock corrections must not erase a live pin on restart.
        Connection::open(database_path(root.path()))?.execute(
            "UPDATE progress_pin SET observed_at_ms=observed_at_ms+2000",
            [],
        )?;
        let corrected = open(&directories, vault.clone(), host()).await?;
        assert_eq!(current(&corrected)?, reference);
        corrected.shutdown().await?;
        Connection::open(database_path(root.path()))?.execute(
            "UPDATE progress_pin SET started_at_ms=0,observed_at_ms=0",
            [],
        )?;
        let reopened = open(&directories, vault, host()).await?;
        assert!(reopened.status().progress.is_none());
        assert!(reopened.open_progress(reference).await.is_err());
        assert!(reopened.current_session().is_none());
        reopened.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn withdrawing_while_proof_is_in_flight_invalidates_the_tap() -> TestResult {
    with_responses(async |connected| {
        let runtime = &connected.runtime;
        connected.session.pin_progress(None, None).await?;
        let original = current(runtime)?;
        let held = connected.hold_reply(PATH_CONTROL, Reply::Forward)?;
        let cancel = async {
            held.arrived.await?;
            runtime.unpin_progress(original.clone()).await?;
            held.release.send(()).map_err(|()| "release failed")?;
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let (tap, result) = tokio::join!(runtime.open_progress(original.clone()), cancel);
        result?;
        assert!(matches!(
            tap,
            Err(RuntimeError::Domain(RoamieError::StaleOperation))
        ));
        assert!(runtime.status().progress.is_none());
        Ok(())
    })
    .await
}
