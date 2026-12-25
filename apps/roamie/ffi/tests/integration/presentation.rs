// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{TestResult, with_gateway},
    host::{Device, assert_failure, connected, enroll, host, operator},
};
use o_machine_roamie_ffi::{FailureCode, types::NetworkState};
use serde_json::{Value, json};

#[tokio::test]
async fn screens_cannot_select_an_rpc_or_cross_session_boundaries() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let home: Value = serde_json::from_str(&runtime.home_view().await?)?;
        let generation = session.id().generation;
        assert_eq!(
            home["session"]["generation"].as_str(),
            Some(generation.as_str())
        );
        assert_eq!(home["machines"][0]["instance_id"], home["active"]);
        assert_eq!(home["session"]["cancellable_turn_ids"], json!([]));
        for forbidden in ["endpoint", "token", "secret", "data_dir", "cache_dir"] {
            assert!(!home.to_string().contains(forbidden));
        }
        for command in [
            json!({"action":"control", "operation":"tokens.list"}),
            json!({"action":"extensions","path":"/"}),
            json!({"action":"save_draft","revision":1,"text":"hi"}),
            json!({"action":"synthesize", "text":"arbitrary text"}),
        ] {
            assert_eq!(
                session
                    .screen_action(command.to_string())
                    .await
                    .err()
                    .ok_or_else(|| format!("unexpected acceptance for {}", command["action"]))?
                    .failure()
                    .code,
                FailureCode::InvalidTransition
            );
        }
        assert!(session.resolve_speech(None).await.is_err());
        session.end().await?;
        assert!(
            session
                .screen_action(json!({"action":"context"}).to_string())
                .await
                .is_err()
        );
        let home: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert!(home["session"].is_null());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_blocked_directory_row_exposes_only_counts_until_the_user_clears_it() -> TestResult {
    with_gateway(|client, id| async move {
        let admin = operator(&client, &id)?;
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let instance = pairing.instance_id();
        let session = connected(&runtime, pairing.clone()).await?;
        let token = admin
            .tokens()
            .list()
            .await?
            .into_iter()
            .find(|token| token.policy.source_id.as_str() == pairing.profile().channel.source_id)
            .ok_or("missing test credential")?;

        runtime.update_host(host(NetworkState::Offline)).await?;
        let draft = runtime.open_composition(instance.clone(), None).await?;
        let revision = runtime
            .save_composition(
                instance.clone(),
                None,
                draft.revision,
                "held offline".into(),
                None,
            )
            .await?;
        session
            .enqueue_composition(revision, vec![], "[]".into())
            .await?;
        let view: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert!(view["machines"][0]["blocked_outbox_count"].is_null());
        assert!(view.to_string().contains("held offline"));
        assert_failure(
            runtime.abandon_blocked_outbox(pairing.clone(), 1).await,
            FailureCode::InvalidTransition,
        );
        assert!(admin.tokens().revoke(&token.id).await?);
        let changes = runtime.subscribe();
        runtime.update_host(host(NetworkState::Online)).await?;
        let mut status = changes.latest().await?;
        while status.last_error.is_none() {
            status = changes.changed().await?;
        }
        assert_eq!(
            status.last_error.map(|failure| failure.code),
            Some(FailureCode::AuthenticationExpired)
        );
        runtime.update_host(host(NetworkState::Offline)).await?;
        assert!(runtime.open_composition(instance, None).await.is_err());
        let denied: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert!(denied["active"].is_null() && denied["session"].is_null());
        assert!(!denied.to_string().contains("held offline"));
        assert_eq!(denied["machines"][0]["blocked_outbox_count"], 1);
        runtime.shutdown().await?;

        let (restarted, _) = device.open(NetworkState::Offline).await?;
        assert!(restarted.launch_pairing().await?.is_none());
        let blocked = restarted
            .pairings()
            .await?
            .pop()
            .ok_or("lost closed pairing")?;
        assert!(restarted.activate(blocked.clone()).await.is_err());
        assert_failure(
            restarted.abandon_blocked_outbox(blocked.clone(), 2).await,
            FailureCode::StaleOperation,
        );
        assert_failure(
            restarted.remove_pairing(blocked.clone()).await,
            FailureCode::PendingDeliveries,
        );
        restarted.abandon_blocked_outbox(blocked.clone(), 1).await?;
        let cleared: Value = serde_json::from_str(&restarted.home_view().await?)?;
        assert_eq!(cleared["machines"][0]["blocked_outbox_count"], 0);
        restarted.remove_pairing(blocked).await?;
        assert!(restarted.pairings().await?.is_empty());
        restarted.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn drafts_and_cached_media_follow_the_active_pairing_across_transport_recovery() -> TestResult
{
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let instance = pairing.instance_id();
        let session = connected(&runtime, pairing).await?;
        let draft = runtime.open_composition(instance.clone(), None).await?;
        runtime.update_host(host(NetworkState::Offline)).await?;
        assert_eq!(runtime.media_cache_bytes(instance.clone()).await?, 0);
        let first = runtime
            .save_composition(instance.clone(), None, draft.revision, "你好".into(), None)
            .await?;
        runtime.update_host(host(NetworkState::Online)).await?;
        let current = runtime.current_session().ok_or("lost selection")?;
        assert_ne!(current.id().generation, session.id().generation);
        runtime.clear_media_cache(instance.clone()).await?;
        assert_eq!(runtime.media_cache_bytes(instance.clone()).await?, 0);
        let revision = runtime
            .save_composition(
                instance.clone(),
                None,
                first.clone(),
                "你好，重连".into(),
                None,
            )
            .await?;
        assert_ne!(first, revision);
        assert_eq!(
            runtime
                .save_composition(instance.clone(), None, first, "late".into(), None)
                .await
                .err()
                .ok_or("stale edit accepted")?
                .failure()
                .code,
            FailureCode::StaleOperation
        );
        assert!(
            session
                .enqueue_composition(revision, vec![], "[]".into())
                .await
                .is_err()
        );
        assert_eq!(
            runtime
                .open_composition(instance.clone(), None)
                .await?
                .content
                .text,
            "你好，重连"
        );
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn home_binds_a_reenrolled_channel_to_its_new_instance_and_permissions() -> TestResult {
    use o_machine_roamie_ffi::types::MobilePlatform;
    use sdk::CreatePairingRequest;

    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let original = enroll(&runtime, &client, &id).await?;
        let channel = original.profile().channel;
        let previous = connected(&runtime, original.clone()).await?;
        let before: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert_eq!(before["active"], original.instance_id());
        assert_eq!(before["machines"][0]["control"], true);
        runtime.remove_pairing(original).await?;

        let request =
            CreatePairingRequest::data_only(Some(proto::SourceId::new(channel.source_id.clone())?));
        let ticket = operator(&client, &id)?.pairing().create(&request).await?;
        let replacement = runtime.pair(ticket.uri, MobilePlatform::Ios, None).await?;
        let current = connected(&runtime, replacement.clone()).await?;
        let after: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert_eq!(after["machines"][0]["source_id"], channel.source_id);
        assert_eq!(after["machines"][0]["machine_id"], channel.machine_id);
        assert_eq!(after["machines"][0]["control"], false);
        assert_ne!(before["active"], after["active"]);
        assert_eq!(after["active"], replacement.instance_id());
        assert_ne!(previous.id().generation, current.id().generation);
        assert_eq!(after["session"]["generation"], current.id().generation);
        assert_eq!(after["bots"], json!([]));
        assert_eq!(after["uploads"], json!([]));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn local_data_cannot_follow_another_pairing_or_a_new_enrollment() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let instance = pairing.instance_id();
        let current = connected(&runtime, pairing.clone()).await?;
        let draft = runtime.open_composition(instance.clone(), None).await?;
        let revision = runtime
            .save_composition(
                instance.clone(),
                None,
                draft.revision,
                "Private draft".into(),
                None,
            )
            .await?;
        let other = enroll(&runtime, &client, &id).await?;
        let foreign = other.instance_id();
        assert!(runtime.media_cache_bytes(foreign.clone()).await.is_err());
        assert!(runtime.clear_media_cache(foreign.clone()).await.is_err());
        assert!(
            runtime
                .open_composition(foreign.clone(), None)
                .await
                .is_err()
        );
        assert!(
            runtime
                .save_composition(
                    foreign,
                    None,
                    revision.clone(),
                    "crossed pairing".into(),
                    None
                )
                .await
                .is_err()
        );
        current.end().await?;
        assert!(runtime.clear_media_cache(instance.clone()).await.is_err());
        assert!(
            runtime
                .open_composition(instance.clone(), None)
                .await
                .is_err()
        );
        runtime.activate(other).await?;
        assert!(
            runtime
                .open_composition(instance.clone(), None)
                .await
                .is_err()
        );
        runtime.remove_pairing(pairing).await?;
        let replacement = enroll(&runtime, &client, &id).await?;
        let fresh = replacement.instance_id();
        assert_ne!(fresh, instance);
        runtime.activate(replacement).await?;
        assert!(runtime.media_cache_bytes(instance.clone()).await.is_err());
        assert!(runtime.clear_media_cache(instance.clone()).await.is_err());
        assert_eq!(runtime.media_cache_bytes(fresh.clone()).await?, 0);
        assert!(
            runtime
                .save_composition(instance, None, revision, "old device".into(), None)
                .await
                .is_err()
        );
        assert!(
            runtime
                .open_composition(fresh, None)
                .await?
                .content
                .text
                .is_empty()
        );
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn local_progress_opens_its_verified_conversation_without_notification_consent() -> TestResult
{
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        session.pin_progress(None, None).await?;
        let card = runtime.status().progress.ok_or("no progress projection")?;
        assert_eq!(card.reference.len(), 32);
        assert!(card.expires_at_ms > card.observed_at_ms);
        let home: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert_eq!(home["progress"]["reference"], card.reference);
        assert_eq!(home["progress"]["pairing"], home["active"]);
        let entry: Value =
            serde_json::from_str(&runtime.open_progress(card.reference.clone()).await?)?;
        assert_eq!(entry["kind"], "main");
        assert_eq!(entry["generation"], session.id().generation);
        runtime.unpin_progress(card.reference.clone()).await?;
        assert!(runtime.status().progress.is_none());
        assert!(runtime.open_progress(card.reference).await.is_err());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn paging_after_eviction_recovers_committed_rows_without_resending() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let instance = pairing.instance_id();
        let session = connected(&runtime, pairing).await?;
        let changes = runtime.subscribe();
        let draft = runtime.open_composition(instance.clone(), None).await?;
        let revision = runtime
            .save_composition(
                instance,
                None,
                draft.revision,
                "offline reading".into(),
                None,
            )
            .await?;
        session
            .enqueue_composition(revision, vec![], "[]".into())
            .await?;
        loop {
            changes.latest().await?;
            let chat = session.snapshot().await?.chat;
            if chat.outbox.is_empty() && chat.history.last_synchronized_event_id.is_some() {
                break;
            }
            changes.changed().await?;
        }
        runtime.update_host(host(NetworkState::Offline)).await?;
        let offline = runtime.current_session().ok_or("no offline session")?;
        assert_eq!(runtime.on_memory_warning(0).await?, 1);
        let view: Value = serde_json::from_str(&runtime.home_view().await?)?;
        let history = &view["session"]["history"];
        assert_eq!(history["earlier_page"], json!({"before":null}));
        let native = offline.snapshot().await?.chat;
        assert!(native.messages.is_empty());
        assert!(
            native
                .history
                .earlier_page
                .ok_or("no recovery page")?
                .before
                .is_none()
        );
        let load = json!({"action":"earlier_messages", "before":history["earlier_page"]["before"]});
        assert_eq!(offline.screen_action(load.to_string()).await?, "1");
        let restored = offline.snapshot().await?.chat;
        assert!(restored.history.earlier_page.is_none());
        assert_eq!(
            restored.history.last_synchronized_event_id,
            native.history.last_synchronized_event_id
        );
        assert_eq!(restored.messages.len(), 1);
        assert!(restored.outbox.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
