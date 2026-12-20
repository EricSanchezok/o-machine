// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{TestResult, with_gateway},
    host::{Device, connected, enroll},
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
        assert_eq!(home["session"]["generation"].as_str(), Some(generation.as_str()));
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
            assert_eq!(session.screen_action(command.to_string()).await.err().ok_or_else(|| format!("unexpected acceptance for {}", command["action"]))?.failure().code, FailureCode::InvalidTransition);
        }
        let open = json!({"action":"open_draft", "bot_id":null}).to_string();
        let draft: Value = serde_json::from_str(&session.screen_action(open.clone()).await?)?;
        assert!(draft["revision"].is_string());
        let update = json!({"action":"save_draft","bot_id":null,"revision":draft["revision"],"text":"你好","reply_to":null}).to_string();
        let revision: String = serde_json::from_str(&session.screen_action(update.clone()).await?)?;
        assert_ne!(revision, draft["revision"]);
        assert_eq!(session.screen_action(update).await.err().ok_or("stale edit accepted")?.failure().code, FailureCode::StaleOperation);
        assert!(session.resolve_speech(None).await.is_err());
        session.end().await?;
        assert!(session.screen_action(open).await.is_err());
        let home: Value = serde_json::from_str(&runtime.home_view().await?)?;
        assert!(home["session"].is_null());
        runtime.shutdown().await?;
        Ok(())
    }).await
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
