// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{Phone, Relay, TestResult};
use om_ext_push::{
    crypto::Secret,
    relay::{self, Outcome},
};
use roamie_push_relay::now_ms;

#[tokio::test]
async fn concurrent_sends_and_process_restart_never_duplicate_a_delivery() -> TestResult {
    let dir = tempfile::tempdir()?;
    let key = Secret::generate();
    let path = dir.path().join("relay");
    let server = Relay::open(&path, &key).await?;
    let phone = Phone::new();
    phone.enroll(&server).await?;
    let request = phone.notification()?;
    let submissions = (0..8).map(|_| server.post(relay::SEND_PATH, &request));
    for result in futures_util::future::join_all(submissions).await {
        assert!(matches!(
            result?.outcome,
            Outcome::Accepted | Outcome::Unknown
        ));
    }
    assert_eq!(server.sender.received.lock().await.len(), 1);
    drop(server);
    let restored = Relay::open(&path, &key).await?;
    assert_eq!(
        restored.post(relay::SEND_PATH, &request).await?.outcome,
        Outcome::Accepted
    );
    assert!(restored.sender.received.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn authorize_route_before_sending_and_separate_rejected_unknown_and_invalid() -> TestResult {
    let dir = tempfile::tempdir()?;
    let server = Relay::open(&dir.path().join("relay"), &Secret::generate()).await?;
    let phone = Phone::new();
    let mut notification = phone.notification()?;
    assert_eq!(
        server.post(relay::SEND_PATH, &notification).await?.outcome,
        Outcome::Denied
    );
    phone.enroll(&server).await?;
    notification.grant.sender = Secret::generate();
    assert_eq!(
        server.post(relay::SEND_PATH, &notification).await?.outcome,
        Outcome::Denied
    );
    notification.grant = phone.grant.clone();
    notification.hint = Phone::new().notification()?.hint;
    assert_eq!(
        server.post(relay::SEND_PATH, &notification).await?.outcome,
        Outcome::Rejected
    );
    notification.hint = "chat contents".into();
    assert_eq!(
        server.post(relay::SEND_PATH, &notification).await?.outcome,
        Outcome::Rejected
    );
    let mut expired = phone.notification()?;
    expired.expires_at_ms = now_ms();
    assert_eq!(
        server.post(relay::SEND_PATH, &expired).await?.outcome,
        Outcome::Rejected
    );
    assert!(server.sender.received.lock().await.is_empty());
    for outcome in [
        Outcome::Unknown,
        Outcome::Retryable,
        Outcome::InvalidAddress,
    ] {
        let notice = phone.notification()?;
        *server.sender.result.lock().await = Some(outcome);
        assert_eq!(
            server.post(relay::SEND_PATH, &notice).await?.outcome,
            outcome
        );
        let _ = server.post(relay::SEND_PATH, &notice).await?;
        assert_eq!(server.sender.received.lock().await.len(), 1);
        server.sender.received.lock().await.clear();
    }
    assert_eq!(
        server.post(relay::VERIFY_PATH, &phone.grant).await?.outcome,
        Outcome::Denied
    );
    Ok(())
}

#[tokio::test]
async fn ambiguous_attempt_survives_disconnect_before_provider_response() -> TestResult {
    let dir = tempfile::tempdir()?;
    let key = Secret::generate();
    let path = dir.path().join("relay");
    let first = Relay::open(&path, &key).await?;
    let phone = Phone::new();
    phone.enroll(&first).await?;
    let notice = phone.notification()?;
    let block = first.sender.result.lock().await;
    let mut attempt = std::pin::pin!(first.post(relay::SEND_PATH, &notice));
    tokio::select! {
      result=&mut attempt=>return Err(format!("response before provider finished: {:?}",result?.outcome).into()),
      ()=first.sender.submitting.notified()=>{},
      ()=tokio::time::sleep(std::time::Duration::from_secs(5))=>return Err("submit timed out".into()),
    }
    let next = Relay::open(&path, &key).await?;
    assert_eq!(
        next.post(relay::SEND_PATH, &notice).await?.outcome,
        Outcome::Unknown
    );
    assert!(next.sender.received.lock().await.is_empty());
    drop(block);
    assert_eq!(attempt.await?.outcome, Outcome::Accepted);
    assert_eq!(
        next.post(relay::SEND_PATH, &notice).await?.outcome,
        Outcome::Accepted
    );
    assert!(next.sender.received.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn late_invalid_address_cannot_delete_replacement_even_if_client_reuses_ids() -> TestResult {
    let dir = tempfile::tempdir()?;
    let key = Secret::generate();
    let path = dir.path().join("relay");
    let first = Relay::open(&path, &key).await?;
    let original = Phone::new();
    original.enroll(&first).await?;
    let notice = original.notification()?;
    let mut block = first.sender.result.lock().await;
    *block = Some(Outcome::InvalidAddress);
    let mut attempt = std::pin::pin!(first.post(relay::SEND_PATH, &notice));
    tokio::select! {
        result = &mut attempt => return Err(format!("premature result: {:?}", result?.outcome).into()),
        () = first.sender.submitting.notified() => {}
        () = tokio::time::sleep(std::time::Duration::from_secs(5)) => return Err("submit timed out".into()),
    }

    let next = Relay::open(&path, &key).await?;
    let registration = original.grant.registration;
    let revoke = relay::RevokeRequest {
        registration,
        administrator: original.administrator,
    };
    next.post(relay::REVOKE_PATH, &revoke).await?;
    let mut replacement = Phone::new();
    replacement.grant.registration = registration;
    replacement.enroll(&next).await?;
    let mut replacement_notice = replacement.notification()?;
    replacement_notice.delivery = notice.delivery;
    assert_eq!(
        next.post(relay::SEND_PATH, &replacement_notice)
            .await?
            .outcome,
        Outcome::Accepted
    );
    drop(block);
    assert_eq!(attempt.await?.outcome, Outcome::InvalidAddress);
    assert_eq!(
        next.post(relay::VERIFY_PATH, &replacement.grant)
            .await?
            .outcome,
        Outcome::Accepted
    );
    assert_eq!(
        next.post(relay::SEND_PATH, &replacement_notice)
            .await?
            .outcome,
        Outcome::Accepted
    );
    assert_eq!(next.sender.received.lock().await.len(), 1);
    Ok(())
}
