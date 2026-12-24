// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
mod harness;
use harness::{Harness, TestResult};
use sdk::OMachineClient;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};

fn now() -> i64 {
    kernel::SystemClock::new().now_ms()
}

fn watch(client: &OMachineClient, key: &str, platform: &str) -> JoinHandle<Option<String>> {
    let client = client.clone();
    let report = json!({
        "installation":key,"platform":platform,"permission":"precise",
        "coarse":{"latitude_e2":3123,"longitude_e2":12150,"accuracy_km":1,"observed_at_ms":now()}
    });
    tokio::spawn(async move {
        let value = client.control_ok("location.watch", report).await.ok()?;
        value["request"].as_str().map(String::from)
    })
}

fn response(key: &str, request: &str) -> Value {
    json!({"installation":key,"request":request,"outcome":{"kind":"precise","fix":{
        "latitude":31.234_567,"longitude":121.49876,"accuracy_m":12.5,"observed_at_ms":now()
    }}})
}

async fn wait_for_devices(app: &mut Harness, count: usize) -> TestResult<Value> {
    timeout(Duration::from_secs(6), async {
        loop {
            let phones = app.ask().await?;
            if phones.as_array().is_some_and(|v| v.len() == count) {
                return Ok(phones);
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn same_source_different_devices_only_selected_installation_can_answer_once() -> TestResult {
    // A source is opaque text and must survive the model envelope unchanged.
    let source = "mobile:one</device_locations>";
    let mut app = Harness::with_source(source).await?;
    let android_key = "a".repeat(32);
    let ios_key = "b".repeat(32);
    let android = watch(&app.phone, &android_key, "android");
    let ios = watch(&app.sibling, &ios_key, "ios");
    let phones = wait_for_devices(&mut app, 2).await?;
    assert_ne!(phones[0]["device"], phones[1]["device"]);
    assert_eq!(phones[0]["message_source"], source);
    assert_eq!(phones[0]["message_source"], phones[1]["message_source"]);
    assert!(!phones.to_string().contains(&ios_key));
    assert_eq!(phones[0]["live_fix"], "precise_allowed");
    assert_eq!(phones[0]["last_observation"]["precision"], "approximate");
    assert_eq!(phones[0]["last_observation"]["latitude"], 31.23);
    let request = timeout(Duration::from_secs(2), ios)
        .await??
        .ok_or("no iOS request")?;
    assert!(!android.is_finished());
    let reply = response(&ios_key, &request);
    assert!(
        app.other
            .control_ok("location.resolve", reply.clone())
            .await
            .is_err()
    );
    assert!(
        app.phone
            .control_ok("location.resolve", response(&android_key, &request))
            .await
            .is_err()
    );
    let mut old = reply.clone();
    old["outcome"]["fix"]["observed_at_ms"] = json!(now() - 60_000);
    assert!(
        app.sibling
            .control_ok("location.resolve", old)
            .await
            .is_err()
    );
    app.sibling
        .control_ok("location.resolve", reply.clone())
        .await?;
    assert!(
        app.sibling
            .control_ok("location.resolve", reply)
            .await
            .is_err()
    );
    let observed = app.next().await?;
    assert_eq!(observed["error"], false);
    assert!(observed["parts"].to_string().contains("31.234567"));
    android.abort();
    Ok(())
}

#[tokio::test]
async fn revocation_discards_pending_request_and_both_source_observations() -> TestResult {
    let mut app = Harness::start().await?;
    let first = watch(&app.phone, &"a".repeat(32), "android");
    let second = watch(&app.sibling, &"b".repeat(32), "ios");
    let previous = wait_for_devices(&mut app, 2).await?;
    let android = previous
        .as_array()
        .and_then(|devices| devices.iter().find(|p| p["platform"] == "android"))
        .ok_or("missing Android")?;
    let nonce = timeout(Duration::from_secs(2), second)
        .await??
        .ok_or("missing request")?;
    assert!(app.kernel.gateway().revoke_memory_token("sibling"));
    let observed = app.next().await?;
    assert_eq!(observed["error"], true);
    assert!(
        app.phone
            .control_ok("location.resolve", response(&"b".repeat(32), &nonce))
            .await
            .is_err()
    );
    assert_eq!(app.ask().await?, json!([]));
    first.abort();

    // The other token is still valid. The same pairing can advertise again
    // under its original handle, without reviving the discarded observation.
    let client = app.phone.clone();
    let resumed = tokio::spawn(async move {
        client
            .control_ok(
                "location.watch",
                json!({
                    "installation":"a".repeat(32),"platform":"android","permission":"precise"
                }),
            )
            .await
    });
    let current = wait_for_devices(&mut app, 1).await?;
    assert_eq!(current[0]["device"], android["device"]);
    assert_eq!(current[0]["last_observation"], Value::Null);
    resumed.abort();
    Ok(())
}

#[tokio::test]
async fn replacing_a_watch_cancels_the_call_and_prevents_reusing_its_nonce() -> TestResult {
    let mut app = Harness::start().await?;
    let android = watch(&app.phone, &"c".repeat(32), "android");
    let key = "d".repeat(32);
    let ios = watch(&app.sibling, &key, "ios");
    wait_for_devices(&mut app, 2).await?;
    let nonce = ios.await?.ok_or("no assignment")?;
    let replacement = watch(&app.sibling, &key, "ios");
    assert_eq!(app.next().await?["error"], true);
    let _ = app.ask().await?;
    let new_nonce = replacement.await?.ok_or("missing second assignment")?;
    assert_ne!(nonce, new_nonce);
    assert!(
        app.sibling
            .control_ok("location.resolve", response(&key, &nonce))
            .await
            .is_err()
    );
    app.sibling
        .control_ok("location.resolve", response(&key, &new_nonce))
        .await?;
    assert_eq!(app.next().await?["error"], false);
    android.abort();
    Ok(())
}

#[tokio::test]
async fn reduced_permission_never_upgrades_to_exact_and_denial_clears_the_snapshot() -> TestResult {
    let mut app = Harness::start().await?;
    let key = "e".repeat(32);
    let first = watch(&app.phone, &"f".repeat(32), "android");
    let other = app.sibling.clone();
    let report = json!({"installation":key,"platform":"ios","permission":"approximate"});
    let ios = tokio::spawn(async move { other.control_ok("location.watch", report).await });
    let devices = wait_for_devices(&mut app, 2).await?;
    let target = devices
        .as_array()
        .and_then(|phones| phones.iter().find(|p| p["platform"] == "ios"))
        .ok_or("missing phone")?;
    assert_eq!(target["live_fix"], "approximate_only");
    assert_eq!(target.get("last_observation"), Some(&Value::Null));
    let assigned = ios.await??;
    let nonce = assigned["request"].as_str().ok_or("missing assignment")?;
    assert!(
        app.sibling
            .control_ok("location.resolve", response(&key, nonce))
            .await
            .is_err()
    );
    app.sibling
        .control_ok(
            "location.resolve",
            json!({
                "installation":key, "request":nonce,"outcome":{"kind":"approximate","fix":{
                    "latitude_e2":3123,"longitude_e2":12150,"accuracy_km":2,"observed_at_ms":now()
                }}
            }),
        )
        .await?;
    let outcome = app.next().await?;
    assert_eq!(outcome["error"], false);
    assert!(outcome["parts"].to_string().contains("approximate"));
    let refused = app.ask().await?;
    let id = &target["device"];
    assert!(refused.as_array().is_some_and(|phones| {
        phones
            .iter()
            .any(|p| p["device"] == *id && p["last_observation"]["accuracy_m"] == 2000)
    }));
    assert_eq!(app.next().await?["error"], true);
    // Re-advertising a revoked permission must remove the previous location.
    let denied = app.sibling.clone();
    let wait = tokio::spawn(async move {
        denied
            .control_ok(
                "location.watch",
                json!({"installation":key,"platform":"ios","permission":"denied"}),
            )
            .await
    });
    timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = app.ask().await?;
            let failure = app.next().await?;
            if snapshot.as_array().is_some_and(|phones| {
                phones.iter().any(|p| {
                    p["device"] == *id
                        && p["live_fix"] == "denied"
                        && p.get("last_observation") == Some(&Value::Null)
                })
            }) {
                assert_eq!(failure["error"], true);
                break;
            }
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    first.abort();
    wait.abort();
    Ok(())
}

#[tokio::test]
async fn reject_stale_or_impossible_reports_without_creating_a_device() -> TestResult {
    let mut app = Harness::start().await?;
    for (when, latitude, permission) in [
        (now() - 1_801_000, 0, "approximate"),
        (now() + 60_000, 0, "precise"),
        (now(), 9001, "precise"),
        (now(), 0, "denied"),
    ] {
        let report = json!({
            "installation":"0".repeat(32),"platform":"android","permission":permission,
            "coarse":{"latitude_e2":latitude,"longitude_e2":0,"accuracy_km":1,"observed_at_ms":when}
        });
        assert!(
            app.phone
                .control_ok("location.watch", report)
                .await
                .is_err()
        );
    }
    assert_eq!(app.ask().await?, json!([]));
    Ok(())
}

#[tokio::test]
async fn dropping_a_watch_removes_live_access_but_keeps_a_dated_coarse_observation() -> TestResult {
    let mut app = Harness::start().await?;
    let phone = watch(&app.phone, &"5".repeat(32), "android");
    timeout(Duration::from_secs(3), async {
        loop {
            if app.ask().await?[0]["live_fix"] == "precise_allowed" {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    phone.abort();
    let _ = phone.await;
    timeout(Duration::from_secs(2), async {
        loop {
            let snapshot = app.ask().await?;
            if snapshot[0]["live_fix"] == "unavailable" {
                assert!(snapshot[0]["last_observation"]["observed_at"].is_string());
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    Ok(())
}
