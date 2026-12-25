// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    end_to_end::{proof, request},
    harness::{Harness, TestResult},
};
use async_trait::async_trait;
use axum::{Json, Router, http::StatusCode, routing::post};
use kernel::{KernelError, StoreErrorKind, store::StateStore};
use om_ext_push::{
    client::{EnrollmentClient, PushClient},
    contract::{Preferences, Register, RegistrationState},
    crypto::{OpaqueId, Secret},
    relay::{Address, CHALLENGE_PATH, ChallengeRequest, Language, Outcome, Provider, Response},
    state::Device,
};
use proto::{BotId, SourceId, signal::Signal, store::BotStatus};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use storage::StorageBundle;
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

struct TargetedFailingStateStore {
    inner: Arc<dyn StateStore>,
    fail_suffix: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl StateStore for TargetedFailingStateStore {
    async fn set(&self, key: &str, value: Value) -> kernel::Result<()> {
        let should_fail = self
            .fail_suffix
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .is_some_and(|suffix| key.ends_with(&suffix));
        if should_fail {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                "simulated per-device write failure",
            ));
        }
        self.inner.set(key, value).await
    }

    async fn get(&self, key: &str) -> kernel::Result<Option<Value>> {
        self.inner.get(key).await
    }

    async fn delete(&self, key: &str) -> kernel::Result<()> {
        self.inner.delete(key).await
    }

    async fn scan_after(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<(String, Value)>> {
        self.inner.scan_after(prefix, after, limit).await
    }

    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> kernel::Result<bool> {
        self.inner.compare_and_set(key, expected, next).await
    }
}

fn device_key(req: &Register) -> String {
    format!("devices.v1.{}", req.installation.fingerprint().encoded())
}

fn bot_request(origin: &str, bot_id: &BotId) -> Register {
    let mut req = request(origin, false);
    req.preferences = Preferences {
        followed_bots: vec![bot_id.clone()],
        ..Preferences::default()
    };
    req
}

#[tokio::test]
async fn single_device_save_failure_isolates_installation_and_continues_fanout() -> TestResult {
    let fail_suffix = Arc::new(Mutex::new(None));
    let mut storage = StorageBundle::in_memory();
    storage.state = Arc::new(TargetedFailingStateStore {
        inner: storage.state,
        fail_suffix: fail_suffix.clone(),
    });
    let mut app = Harness::with_storage(storage, None).await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let sibling = PushClient::new(&app.sibling, "push")?;
    let other = PushClient::new(&app.other, "push")?;
    let bot_id = BotId::new("fanout-bot")?;

    // Order three installations so the failing device sorts strictly first in Registry::devices.
    let mut candidates = [
        bot_request(&app.origin, &bot_id),
        bot_request(&app.origin, &bot_id),
        bot_request(&app.origin, &bot_id),
    ];
    candidates.sort_by_key(device_key);
    let [failing_req, sibling_req, other_req] = candidates;

    phone.register(&failing_req).await?;
    sibling.register(&sibling_req).await?;
    other.register(&other_req).await?;

    if let Ok(mut guard) = fail_suffix.lock() {
        *guard = Some(device_key(&failing_req));
    }

    app.kernel.signals().publish(Signal::BotStatusChanged {
        bot_id,
        name: "fanout".into(),
        status: BotStatus::Failed,
        status_note: None,
    });

    let mut delivered = HashSet::new();
    for _ in 0..2 {
        let sent = timeout(Duration::from_secs(4), app.received.recv())
            .await?
            .ok_or("expected fanout delivery")?;
        delivered.insert(sent.grant.registration);
    }
    assert!(delivered.contains(&sibling_req.grant.registration));
    assert!(delivered.contains(&other_req.grant.registration));
    assert!(!delivered.contains(&failing_req.grant.registration));
    assert!(
        timeout(Duration::from_millis(150), app.received.recv())
            .await
            .is_err()
    );

    // Only the failing installation is suspended; its same-source sibling remains Active.
    let phone_status = phone.status().await?;
    assert_eq!((phone_status.active, phone_status.paused), (1, 1));
    let other_status = other.status().await?;
    assert_eq!((other_status.active, other_status.paused), (1, 0));
    Ok(())
}

#[tokio::test]
async fn missing_route_credentials_suspend_only_affected_installation() -> TestResult {
    let mut app = Harness::start().await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let sibling = PushClient::new(&app.sibling, "push")?;
    let bot_id = BotId::new("vault-isolation-bot")?;

    let broken = bot_request(&app.origin, &bot_id);
    let healthy = bot_request(&app.origin, &bot_id);
    phone.register(&broken).await?;
    sibling.register(&healthy).await?;

    let broken_secret = format!("route.v1.{}", broken.grant.registration.encoded());
    app.driver.secrets().delete(None, &broken_secret).await?;

    app.kernel.signals().publish(Signal::BotStatusChanged {
        bot_id,
        name: "vault".into(),
        status: BotStatus::Failed,
        status_note: None,
    });

    let sent = timeout(Duration::from_secs(4), app.received.recv())
        .await?
        .ok_or("expected healthy sibling delivery")?;
    assert_eq!(sent.grant.registration, healthy.grant.registration);

    timeout(Duration::from_secs(4), async {
        while !phone
            .status()
            .await
            .is_ok_and(|s| s.active == 1 && s.paused == 1)
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn corrupt_kv_records_are_skipped_on_load_without_blocking_startup() -> TestResult {
    let valid_req = request("https://previous.example", false);
    let mismatched_req = request("https://previous.example", false);
    let now = jiff::Timestamp::now().as_millisecond();
    let mismatched_device = Device::enroll(
        SourceId::new("mobile:shared")?,
        &mismatched_req,
        mismatched_req.expires_at_ms,
        now,
    )
    .ok_or("enroll mismatched fixture")?;

    let extra_state = vec![
        (
            "devices.v1.corrupt-json".to_owned(),
            json!({"broken": true}),
        ),
        (
            "devices.v1.wrong-installation-key".to_owned(),
            serde_json::to_value(mismatched_device)?,
        ),
    ];

    let app =
        Harness::with_seeded_storage(StorageBundle::in_memory(), Some(valid_req), extra_state)
            .await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let status = phone.status().await?;
    assert_eq!((status.active, status.paused), (0, 1));

    let fresh = request(&app.origin, false);
    assert_eq!(
        phone.register(&fresh).await?.state,
        RegistrationState::Active
    );
    let status = phone.status().await?;
    assert_eq!((status.active, status.paused), (1, 1));
    Ok(())
}

#[tokio::test]
async fn unrelated_source_removal_does_not_abort_concurrent_register() -> TestResult {
    let app = Harness::start().await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let other = PushClient::new(&app.other, "push")?;

    let other_device = request(&app.origin, false);
    other.register(&other_device).await?;

    // Hold phone's /v1/verify in flight while mobile:other removes its device.
    app.controls.pause_verify.store(true, Ordering::SeqCst);
    let phone_device = request(&app.origin, false);
    let phone_client = app.phone.clone();
    let phone_device_clone = phone_device.clone();
    let register_task = tokio::spawn(async move {
        let api = PushClient::new(&phone_client, "push")?;
        api.register(&phone_device_clone).await
    });

    timeout(
        Duration::from_secs(4),
        app.controls.verify_entered.notified(),
    )
    .await?;
    assert_eq!(
        other.remove(&proof(&other_device)).await?.state,
        RegistrationState::Removed
    );
    app.controls.pause_verify.store(false, Ordering::SeqCst);
    app.controls.verify_release.notify_one();

    let registered = timeout(Duration::from_secs(4), register_task).await???;
    assert_eq!(registered.state, RegistrationState::Active);
    assert_eq!(phone.status().await?.active, 1);
    Ok(())
}

#[tokio::test]
async fn background_delivery_saturation_does_not_starve_interactive_control_rpcs() -> TestResult {
    let app = Harness::start().await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let other = PushClient::new(&app.other, "push")?;
    let bot_id = BotId::new("saturation-bot")?;

    // Register 6 devices to saturate all 6 background Worker::deliver permits.
    for _ in 0..6 {
        let dev = bot_request(&app.origin, &bot_id);
        phone.register(&dev).await?;
    }

    app.controls.pause_send.send_replace(true);
    app.kernel.signals().publish(Signal::BotStatusChanged {
        bot_id,
        name: "saturate".into(),
        status: BotStatus::Failed,
        status_note: None,
    });

    let _permits = timeout(
        Duration::from_secs(4),
        app.controls.send_entered.acquire_many(6),
    )
    .await??;

    // Interactive register and test_config must succeed immediately on interactive_permits.
    let probe = timeout(
        Duration::from_secs(3),
        app.other.control_ok("push.test_config", json!({})),
    )
    .await??;
    assert_eq!(probe["ok"], true);

    let interactive_device = request(&app.origin, false);
    let registered = timeout(Duration::from_secs(3), other.register(&interactive_device)).await??;
    assert_eq!(registered.state, RegistrationState::Active);

    app.controls.pause_send.send_replace(false);
    Ok(())
}

#[tokio::test]
async fn loopback_relay_transport_bypasses_unreachable_http_proxy() -> TestResult {
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_counter = proxy_hits.clone();
    let proxy_app = Router::new().fallback(move || {
        let counter = proxy_counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            StatusCode::BAD_GATEWAY
        }
    });
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_origin = format!("http://{}", proxy_listener.local_addr()?);
    let proxy_task = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_app).await;
    });

    let relay_app = Router::new().route(
        CHALLENGE_PATH,
        post(|| async { Json(Response::new(Outcome::Accepted)) }),
    );
    let relay_listener = TcpListener::bind("127.0.0.1:0").await?;
    let relay_origin = format!("http://{}", relay_listener.local_addr()?);
    let relay_task = tokio::spawn(async move {
        let _ = axum::serve(relay_listener, relay_app).await;
    });

    let exe = std::env::current_exe()?;
    let child = tokio::process::Command::new(exe)
        .args([
            "--exact",
            "resilience::loopback_proxy_bypass_child",
            "--ignored",
            "--nocapture",
        ])
        .env("HTTP_PROXY", &proxy_origin)
        .env("http_proxy", &proxy_origin)
        .env("ALL_PROXY", &proxy_origin)
        .env("all_proxy", &proxy_origin)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("ROAMIE_TEST_RELAY_ORIGIN", &relay_origin)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| "loopback_proxy_bypass_child timed out after 30s")??;

    proxy_task.abort();
    relay_task.abort();

    assert!(
        output.status.success(),
        "child proxy-bypass test failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        0,
        "loopback transport must never route through HTTP_PROXY"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "spawned by loopback_relay_transport_bypasses_unreachable_http_proxy with HTTP_PROXY set"]
async fn loopback_proxy_bypass_child() -> TestResult {
    let Ok(origin) = std::env::var("ROAMIE_TEST_RELAY_ORIGIN") else {
        return Ok(());
    };
    let client = EnrollmentClient::new(&origin)?;
    let req = ChallengeRequest {
        registration: OpaqueId::random(),
        administrator: Secret::generate().fingerprint(),
        sender: Secret::generate().fingerprint(),
        address: Address {
            provider: Provider::Fcm,
            application: "dev.omachine.roamie".into(),
            token: "loopback-proxy-test-token".into(),
            fcm_target: None,
            web_push: None,
        },
        language: Language::En,
    };
    let response = client.challenge(&req).await;
    assert_eq!(response.outcome, Outcome::Accepted);
    Ok(())
}
