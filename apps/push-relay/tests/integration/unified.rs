// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{Phone, TestResult};
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::Redirect,
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use om_ext_push::relay::{Address, Language, Outcome, Provider, WebPushKeys};
use roamie_push_relay::{
    Alert, Sender,
    config::{Deployment, Route},
    provider::Platforms,
};
use std::io::Write as _;
use tokio::{net::TcpListener, sync::mpsc};
use web_push_native::{
    Auth, decrypt,
    p256::{
        SecretKey,
        elliptic_curve::{Generate as _, sec1::ToSec1Point as _},
    },
};

const APPLICATION: &str = "dev.omachine.roamie";

fn platforms(origin: &str) -> TestResult<Platforms> {
    let mut file = tempfile::NamedTempFile::new()?;
    write!(file, "{}", serde_json::json!({"allowed_origins":[origin]}))?;
    Ok(Platforms::load(&Deployment {
        listen: "127.0.0.1:0".parse()?,
        database: "relay.sqlite".into(),
        storage_key_file: "storage.key".into(),
        application: APPLICATION.into(),
        routes: vec![Route {
            provider: Provider::UnifiedPush,
            credentials_file: file.path().into(),
        }],
    })?)
}

fn subscriber(origin: &str, secret: &SecretKey, auth: &Auth) -> Address {
    Address {
        provider: Provider::UnifiedPush,
        token: format!("{origin}/subscription"),
        application: APPLICATION.into(),
        fcm_target: None,
        web_push: Some(WebPushKeys {
            p256dh: URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_point(false).as_bytes()),
            auth: URL_SAFE_NO_PAD.encode(auth),
        }),
    }
}

#[tokio::test]
async fn encrypted_web_push_only_reaches_approved_subscription_without_redirects() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let (sender, mut received) = mpsc::channel(2);
    let app = Router::new()
        .route(
            "/subscription",
            post(move |headers: HeaderMap, body: Bytes| async move {
                let _ = sender.send((headers, body)).await;
                StatusCode::CREATED
            }),
        )
        .route(
            "/redirect",
            post(|| async { Redirect::temporary("/subscription") }),
        );
    let distributor = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let secret = SecretKey::generate();
    let auth: Auth = rand::random();
    let platforms = platforms(&origin)?;
    let mut address = subscriber(&origin, &secret, &auth);
    let notification = Phone::new().notification()?;
    let alert = Alert {
        hint: notification.hint,
        delivery: notification.delivery,
        expires_at_ms: notification.expires_at_ms,
        language: Language::En,
    };
    assert_eq!(platforms.send(&address, &alert).await, Outcome::Accepted);
    let (headers, encrypted) = received.try_recv()?;
    assert_eq!(headers["content-encoding"], "aes128gcm");
    assert!(headers["ttl"].to_str()?.parse::<u64>()? <= 120);
    assert!(
        !encrypted
            .windows(alert.hint.len())
            .any(|w| w == alert.hint.as_bytes())
    );
    assert_eq!(
        decrypt(encrypted.to_vec(), &secret, &auth)?,
        alert.hint.as_bytes()
    );
    address.token = format!("{origin}/redirect");
    assert_eq!(platforms.send(&address, &alert).await, Outcome::Rejected);
    assert!(received.try_recv().is_err());
    distributor.abort();
    Ok(())
}

#[test]
fn reject_untrusted_subscriptions_before_any_network_work() -> TestResult {
    let origin = "https://distributor.example";
    let platforms = platforms(origin)?;
    let mut address = subscriber(origin, &SecretKey::generate(), &rand::random());
    assert_eq!(platforms.validate(&address), Ok(()));
    for uri in [
        "https://distributor.example.evil.example/subscription",
        "https://other@distributor.example/subscription",
        "https://distributor.example:8443/subscription",
        "https://distributor.example/subscription#fragment",
        "http://127.0.0.1/subscription",
        "https://distributor.example/",
    ] {
        address.token = uri.into();
        assert_eq!(platforms.validate(&address), Err(Outcome::Denied));
    }
    address.token = format!("{origin}/subscription");
    address.web_push = None;
    assert_eq!(platforms.validate(&address), Err(Outcome::InvalidAddress));
    address.application = "other.app".into();
    assert_eq!(platforms.validate(&address), Err(Outcome::Denied));
    Ok(())
}
