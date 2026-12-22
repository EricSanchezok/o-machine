// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{Phone, Relay, TestResult};
use async_trait::async_trait;
use om_ext_push::{
    crypto::Secret,
    relay::{self, Address, Outcome, Provider},
};
use roamie_push_relay::{
    Alert, Sender, Store,
    config::{Deployment, Route},
    provider::Platforms,
    router,
};
use rusqlite::Connection;
use std::{io::Write as _, net::SocketAddr, sync::Arc};
use tokio::net::TcpListener;
use web_push_native::jwt_simple::algorithms::ES256KeyPair;

// Seed the counters through one real request, then drive just the boundary
// transitions. Each check inspects the durable cost seen by the next caller.
#[tokio::test]
async fn rejected_requests_never_debit_another_admission_budget() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    Phone::new().start(&relay).await?;
    let db = Connection::open(&path)?;
    let endpoint = format!("{}{}", relay.origin, relay::VERIFY_PATH);
    for (full, untouched, limit) in [("peer.*", "global", 360), ("global", "peer.*", 3000)] {
        saturate(&db, full, limit)?;
        let response = relay
            .loopback
            .post(&endpoint)
            .json(&Phone::new().grant)
            .send()
            .await?;
        assert_eq!(response.status(), 429);
        assert_eq!(used(&db, untouched)?, 1, "{untouched}");
    }
    Ok(())
}

#[tokio::test]
async fn refused_challenges_do_not_consume_other_recipients_or_future_windows() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    Phone::new().start(&relay).await?;
    let db = Connection::open(&path)?;
    let quotas = [
        ("address.*", 4),
        ("enrollment-peer.*", 30),
        ("enrollment", 180),
    ];
    for (full, limit) in quotas {
        saturate(&db, full, limit)?;
        let response: relay::Response = relay
            .loopback
            .post(format!("{}{}", relay.origin, relay::CHALLENGE_PATH))
            .header("X-Forwarded-For", "192.0.2.7")
            .json(&Phone::new().request())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(response.outcome, Outcome::Retryable);
        for (scope, capacity) in quotas {
            assert_eq!(
                used(&db, scope)?,
                if scope == full { capacity } else { 1 },
                "{scope}"
            );
        }
        assert!(relay.sender.received.lock().await.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn conflicting_registration_does_not_spend_another_challenge() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    let phone = Phone::new();
    let confirm = phone.start(&relay).await?;
    let response = relay.post(relay::CHALLENGE_PATH, &phone.request()).await?;
    assert_eq!(response.outcome, Outcome::Denied);
    assert!(relay.sender.received.lock().await.is_empty());
    let db = Connection::open(&path)?;
    for scope in ["address.*", "enrollment", "enrollment-peer.*"] {
        assert_eq!(used(&db, scope)?, 1, "{scope}");
    }
    assert_eq!(used(&db, "peer.*")?, 2);
    assert_eq!(
        relay.post(relay::CONFIRM_PATH, &confirm).await?.outcome,
        Outcome::Accepted
    );
    Ok(())
}

#[tokio::test]
async fn oversized_body_is_rejected_before_consuming_rate_limits() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    Phone::new().start(&relay).await?;
    let db = Connection::open(&path)?;
    assert_eq!(used(&db, "peer.*")?, 1);
    assert_eq!(used(&db, "global")?, 1);

    let url = format!("{}{}", relay.origin, relay::CHALLENGE_PATH);
    let oversized_fixed = relay
        .loopback
        .post(&url)
        .json(&"x".repeat(9000))
        .send()
        .await?;
    assert_eq!(oversized_fixed.status(), 413);
    assert_eq!(used(&db, "peer.*")?, 1);
    assert_eq!(used(&db, "global")?, 1);

    // Chunked streaming body without Content-Length must also reject at >8 KiB before admit().
    let chunks: Vec<Result<Vec<u8>, std::io::Error>> = vec![
        Ok(vec![b'a'; 4096]),
        Ok(vec![b'b'; 4096]),
        Ok(vec![b'c'; 64]),
    ];
    let oversized_chunked = relay
        .loopback
        .post(&url)
        .header("content-type", "application/json")
        .body(reqwest::Body::wrap_stream(futures_util::stream::iter(
            chunks,
        )))
        .send()
        .await?;
    assert_eq!(oversized_chunked.status(), 413);
    assert_eq!(used(&db, "peer.*")?, 1);
    assert_eq!(used(&db, "global")?, 1);
    Ok(())
}

struct MultiProviderSender;

#[async_trait]
impl Sender for MultiProviderSender {
    fn validate(&self, address: &Address) -> Result<(), Outcome> {
        if address.application == "dev.omachine.roamie" {
            Ok(())
        } else {
            Err(Outcome::Denied)
        }
    }

    async fn send(&self, _address: &Address, _alert: &Alert) -> Outcome {
        Outcome::Accepted
    }
}

#[test]
fn apns_validator_rejects_uppercase_and_odd_length_hex() -> TestResult {
    let mut apns_creds = tempfile::NamedTempFile::new()?;
    let pem = ES256KeyPair::generate().to_pem()?;
    write!(
        apns_creds,
        "{}",
        serde_json::json!({
            "team_id": "TEAM123456",
            "key_id": "KEY1234567",
            "private_key": pem,
            "sandbox": true
        })
    )?;
    let platforms = Platforms::load(&Deployment {
        listen: "127.0.0.1:0".parse()?,
        database: "relay.sqlite".into(),
        storage_key_file: "storage.key".into(),
        application: "dev.omachine.roamie".into(),
        routes: vec![Route {
            provider: Provider::Apns,
            credentials_file: apns_creds.path().into(),
        }],
    })?;

    let mut addr = Address {
        provider: Provider::Apns,
        application: "dev.omachine.roamie".into(),
        token: "0123456789abcdef".into(),
        fcm_target: None,
        web_push: None,
    };
    assert_eq!(platforms.validate(&addr), Ok(()));
    for invalid in ["0123456789ABCDEF", "0123456789Abcdef", "0123456789abcde"] {
        addr.token = invalid.into();
        assert_eq!(
            platforms.validate(&addr),
            Err(Outcome::InvalidAddress),
            "APNs validator must reject {invalid}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn enrollment_rate_limit_key_canonicalizes_provider_and_apns_case() -> TestResult {
    // Even if a custom Sender passes mixed-case APNs tokens, Store::begin canonicalizes
    // (provider, lowercase_token) so case variants share one address rate-limit bucket,
    // while another provider with the same token string uses a distinct bucket.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let store = Store::open(&path, &Secret::generate()).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let app = router(store, Arc::new(MultiProviderSender))
        .into_make_service_with_connect_info::<SocketAddr>();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let url = format!("{origin}{}", relay::CHALLENGE_PATH);

    for token in [
        "0123456789abcdef",
        "0123456789ABCDEF",
        "0123456789AbCdEf",
        "0123456789aBcDeF",
    ] {
        let mut req = Phone::new().request();
        req.address.provider = Provider::Apns;
        req.address.token = token.into();
        let resp: relay::Response = client
            .post(&url)
            .json(&req)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(resp.outcome, Outcome::Accepted, "token={token}");
    }

    let mut fifth = Phone::new().request();
    fifth.address.provider = Provider::Apns;
    fifth.address.token = "0123456789abCDef".into();
    let resp: relay::Response = client
        .post(&url)
        .json(&fifth)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(resp.outcome, Outcome::Retryable);

    let db = Connection::open(&path)?;
    let apns_buckets: i64 = db.query_row(
        "SELECT COUNT(*) FROM limits WHERE scope GLOB 'address.*'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(apns_buckets, 1);

    let mut fcm_same_token = Phone::new().request();
    fcm_same_token.address.provider = Provider::Fcm;
    fcm_same_token.address.token = "0123456789abcdef".into();
    let resp: relay::Response = client
        .post(&url)
        .json(&fcm_same_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(resp.outcome, Outcome::Accepted);

    let total_buckets: i64 = db.query_row(
        "SELECT COUNT(*) FROM limits WHERE scope GLOB 'address.*'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(total_buckets, 2);

    server_task.abort();
    Ok(())
}

fn saturate(db: &Connection, scope: &str, limit: i64) -> rusqlite::Result<()> {
    db.execute("UPDATE limits SET used=1", [])?;
    let changed = db.execute(
        "UPDATE limits SET used=?2 WHERE scope GLOB ?1",
        rusqlite::params![scope, limit],
    )?;
    assert_eq!(changed, 1);
    Ok(())
}

fn used(db: &Connection, scope: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT used FROM limits WHERE scope GLOB ?1",
        [scope],
        |row| row.get(0),
    )
}
