// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{ADDRESS, Phone, Relay, TestResult};
use om_ext_push::{
    crypto::Secret,
    relay::{self, ConfirmRequest, Grant, Outcome, RevokeRequest},
};
use roamie_push_relay::{Store, now_ms};

#[tokio::test]
async fn activation_requires_the_address_challenge_and_local_installation_capability() -> TestResult
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("relay.db");
    let key = Secret::generate();
    let server = Relay::open(&path, &key).await?;
    let phone = Phone::new();
    let confirm = phone.start(&server).await?;
    let registration = confirm.registration;
    assert_eq!(
        server.post(relay::VERIFY_PATH, &phone.grant).await?.outcome,
        Outcome::Denied
    );
    let wrong = ConfirmRequest {
        registration,
        administrator: Secret::generate(),
        challenge: confirm.challenge.clone(),
    };
    assert_eq!(
        server.post(relay::CONFIRM_PATH, &wrong).await?.outcome,
        Outcome::Denied
    );
    let wrong = ConfirmRequest {
        registration,
        administrator: confirm.administrator.clone(),
        challenge: Secret::generate(),
    };
    assert_eq!(
        server.post(relay::CONFIRM_PATH, &wrong).await?.outcome,
        Outcome::Denied
    );
    let first = server.post(relay::CONFIRM_PATH, &confirm).await?;
    let second = server.post(relay::CONFIRM_PATH, &confirm).await?;
    assert_eq!(first.outcome, Outcome::Accepted);
    assert!(first.expires_at_ms.is_some());
    assert_eq!(first.expires_at_ms, second.expires_at_ms);
    let wrong = Grant {
        registration,
        sender: confirm.administrator,
    };
    assert_eq!(
        server.post(relay::VERIFY_PATH, &wrong).await?.outcome,
        Outcome::Denied
    );
    assert_eq!(
        server.post(relay::VERIFY_PATH, &phone.grant).await?.outcome,
        Outcome::Accepted
    );
    for entry in std::fs::read_dir(directory.path())? {
        let bytes = std::fs::read(entry?.path())?;
        for value in [
            ADDRESS,
            &*key.encoded(),
            &*phone.grant.sender.encoded(),
            &*confirm.challenge.encoded(),
            &*phone.administrator.encoded(),
        ] {
            assert!(
                !bytes
                    .windows(value.len())
                    .any(|window| window == value.as_bytes())
            );
        }
    }
    assert!(Store::open(&path, &Secret::generate()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn removing_one_enrollment_leaves_a_second_pairing_at_the_same_address_active() -> TestResult
{
    let dir = tempfile::tempdir()?;
    let server = Relay::open(&dir.path().join("relay"), &Secret::generate()).await?;
    let phone = Phone::new();
    let other = Phone::new();
    phone.enroll(&server).await?;
    other.enroll(&server).await?;
    for secret in [phone.grant.sender.clone(), other.administrator.clone()] {
        let wrong = RevokeRequest {
            registration: phone.grant.registration,
            administrator: secret,
        };
        server.post(relay::REVOKE_PATH, &wrong).await?;
        assert_eq!(
            server.post(relay::VERIFY_PATH, &phone.grant).await?.outcome,
            Outcome::Accepted
        );
    }
    let revoke = RevokeRequest {
        registration: phone.grant.registration,
        administrator: phone.administrator,
    };
    for _ in 0..2 {
        server.post(relay::REVOKE_PATH, &revoke).await?;
    }
    assert_eq!(
        server.post(relay::VERIFY_PATH, &phone.grant).await?.outcome,
        Outcome::Denied
    );
    assert_eq!(
        server.post(relay::VERIFY_PATH, &other.grant).await?.outcome,
        Outcome::Accepted
    );
    server
        .store
        .prune(now_ms() + relay::ROUTE_LIFETIME_MS + 1)
        .await?;
    assert_eq!(
        server.post(relay::VERIFY_PATH, &other.grant).await?.outcome,
        Outcome::Denied
    );
    Ok(())
}

#[tokio::test]
async fn limit_challenges_by_target_and_deny_unexpected_body_content() -> TestResult {
    let dir = tempfile::tempdir()?;
    let server = Relay::open(&dir.path().join("relay"), &Secret::generate()).await?;
    let client = reqwest::Client::new();
    let url = format!("{}{}", server.origin, relay::CHALLENGE_PATH);
    for extra in ["content", "title", "redirect", "url"] {
        let mut injected = serde_json::to_value(Phone::new().request())?;
        injected[extra] = "unexpected".into();
        let response = client.post(&url).json(&injected).send().await?;
        assert!(response.status().is_client_error());
        assert!(!response.text().await?.contains(ADDRESS));
    }
    let oversized = client.post(&url).json(&"x".repeat(9000)).send().await?;
    assert_eq!(oversized.status(), 413);
    assert!(server.sender.received.lock().await.is_empty());
    for _ in 0..4 {
        Phone::new().start(&server).await?;
    }
    assert_eq!(
        server
            .post(relay::CHALLENGE_PATH, &Phone::new().request())
            .await?
            .outcome,
        Outcome::Retryable
    );
    assert!(server.sender.received.lock().await.is_empty());
    Ok(())
}
