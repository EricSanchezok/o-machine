// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{TestResult, with_gateway},
    host::{Device, connected, enroll, host},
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
        assert!(session.enqueue_composition(revision, vec![]).await.is_err());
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
