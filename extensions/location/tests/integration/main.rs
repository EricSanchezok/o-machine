// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
mod harness;
use harness::{Harness, TestResult};
use om_ext_location::host::LocationService;
use proto::{
    SourceId,
    capability::{link_capability_template, link_schema_descriptions},
    event::Source,
};
use sdk::OMachineClient;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};

fn watch(client: &OMachineClient, key: &str, platform: &str) -> JoinHandle<Option<String>> {
    watch_with(client, key, platform, "precise", true, None)
}

fn watch_with(
    client: &OMachineClient,
    key: &str,
    platform: &str,
    permission: &str,
    with_coarse: bool,
    wait_ms: Option<u64>,
) -> JoinHandle<Option<String>> {
    let client = client.clone();
    let mut report = json!({
        "installation": key,
        "platform": platform,
        "permission": permission,
    });
    if with_coarse {
        report["coarse"] = json!({
            "latitude_e2": 3123,
            "longitude_e2": 12150,
            "accuracy_km": 1,
            "observed_age_ms": 0
        });
    }
    if let Some(ms) = wait_ms {
        report["wait_ms"] = json!(ms);
    }
    tokio::spawn(async move {
        let value = client.control_ok("location.watch", report).await.ok()?;
        value["request"].as_str().map(String::from)
    })
}

fn response(key: &str, request: &str) -> Value {
    response_with_age(key, request, 0)
}

fn response_with_age(key: &str, request: &str, age_ms: u64) -> Value {
    json!({
        "installation": key,
        "request": request,
        "outcome": {
            "kind": "precise",
            "fix": {
                "latitude": 31.234_567,
                "longitude": 121.49876,
                "accuracy_m": 12.5,
                "observed_age_ms": age_ms
            }
        }
    })
}

async fn wait_for_devices(app: &mut Harness, count: usize) -> TestResult<Value> {
    timeout(Duration::from_secs(10), async {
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
    assert!(phones[0]["last_observation"]["observed_at"].is_string());
    let request = timeout(Duration::from_secs(10), ios)
        .await??
        .ok_or("no iOS request")?;
    assert!(!android.is_finished());
    let reply = response(&ios_key, &request);
    // Unauthorized callers must not disturb the legitimate pending request.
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
async fn stale_resolve_consumes_pending_immediately_without_leaking() -> TestResult {
    let mut app = Harness::start().await?;
    let android = watch(&app.phone, &"a".repeat(32), "android");
    let ios_key = "b".repeat(32);
    let ios = watch(&app.sibling, &ios_key, "ios");
    wait_for_devices(&mut app, 2).await?;
    let request = timeout(Duration::from_secs(10), ios)
        .await??
        .ok_or("no iOS request")?;

    // A stale observation age (> pending.started.elapsed()) is rejected and
    // immediately retires the single-use nonce instead of stalling locate() for 20s.
    assert!(
        app.sibling
            .control_ok(
                "location.resolve",
                response_with_age(&ios_key, &request, 60_000)
            )
            .await
            .is_err()
    );
    let observed = app.next().await?;
    assert_eq!(observed["error"], true);
    assert!(observed["parts"].to_string().contains("[no_fix]"));
    // The single-use request nonce cannot be retried after an invalid resolve.
    assert!(
        app.sibling
            .control_ok("location.resolve", response(&ios_key, &request))
            .await
            .is_err()
    );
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
    let nonce = timeout(Duration::from_secs(10), second)
        .await??
        .ok_or("missing request")?;
    assert!(app.kernel.gateway().revoke_memory_token("sibling"));
    let observed = app.next().await?;
    assert_eq!(observed["error"], true);
    assert!(
        observed["parts"]
            .to_string()
            .contains("[device_unavailable]")
    );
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
    let resumed = watch_with(
        &app.phone,
        &"a".repeat(32),
        "android",
        "precise",
        false,
        None,
    );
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
    let nonce = timeout(Duration::from_secs(10), ios)
        .await??
        .ok_or("no assignment")?;
    let replacement = watch(&app.sibling, &key, "ios");
    let cancelled = app.next().await?;
    assert_eq!(cancelled["error"], true);
    assert!(
        cancelled["parts"]
            .to_string()
            .contains("[device_unavailable]")
    );
    let _ = app.ask().await?;
    let new_nonce = timeout(Duration::from_secs(10), replacement)
        .await??
        .ok_or("missing second assignment")?;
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
    let ios = watch_with(&app.sibling, &key, "ios", "approximate", false, None);
    let devices = wait_for_devices(&mut app, 2).await?;
    let target = devices
        .as_array()
        .and_then(|phones| phones.iter().find(|p| p["platform"] == "ios"))
        .ok_or("missing phone")?;
    assert_eq!(target["live_fix"], "approximate_only");
    assert_eq!(target.get("last_observation"), Some(&Value::Null));
    let nonce = timeout(Duration::from_secs(10), ios)
        .await??
        .ok_or("missing assignment")?;
    // Trying to send a precise fix on an approximate phone fails and retires the nonce.
    assert!(
        app.sibling
            .control_ok("location.resolve", response(&key, &nonce))
            .await
            .is_err()
    );
    assert_eq!(app.next().await?["error"], true);

    // A fresh watch + request succeeds with an approximate answer.
    let ios_second = watch_with(&app.sibling, &key, "ios", "approximate", false, None);
    let _ = wait_for_devices(&mut app, 2).await?;
    let second_nonce = timeout(Duration::from_secs(10), ios_second)
        .await??
        .ok_or("missing second assignment")?;
    app.sibling
        .control_ok(
            "location.resolve",
            json!({
                "installation": key,
                "request": second_nonce,
                "outcome": {
                    "kind": "approximate",
                    "fix": {
                        "latitude_e2": 3123,
                        "longitude_e2": 12150,
                        "accuracy_km": 2,
                        "observed_age_ms": 0
                    }
                }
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
    let wait = watch_with(&app.sibling, &key, "ios", "denied", false, None);
    timeout(Duration::from_secs(10), async {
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
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    first.abort();
    wait.abort();
    Ok(())
}

#[tokio::test]
async fn watch_rollover_grace_prevents_device_unavailable_blackout() -> TestResult {
    let mut app = Harness::start().await?;
    let android = watch(&app.phone, &"1".repeat(32), "android");
    // Ensure Android is registered before starting iOS's short bounded rollover
    // so the subsequent ask() always observes both devices and triggers locate().
    wait_for_devices(&mut app, 1).await?;
    let ios_key = "2".repeat(32);
    // Short bounded watch triggers normal rollover after 100ms.
    let initial = watch_with(&app.sibling, &ios_key, "ios", "precise", true, Some(100));
    let rollover = timeout(Duration::from_secs(10), initial).await??;
    assert_eq!(rollover, None);

    // Trigger locate() while iOS is between watches (in rollover grace).
    let ask_client = app.other.clone();
    let ask_task = tokio::spawn(async move {
        ask_client
            .timeline()
            .submit(&proto::control::TimelineSubmitRequest {
                parts: vec![proto::event::Part::text("Where is the iPhone?")],
                priority: proto::event::Priority::Normal,
                source_kind: None,
                source_id: None,
                idempotency_key: None,
                reply_to: None,
                meta: serde_json::Map::new(),
            })
            .await
    });
    let snapshot = app.next().await?;
    assert!(snapshot.as_array().is_some_and(|phones| {
        phones
            .iter()
            .any(|p| p["platform"] == "ios" && p["live_fix"] == "precise_allowed")
    }));
    sleep(Duration::from_millis(50)).await;
    // Successor watch arrives within the rollover grace window and receives the request.
    let successor = watch_with(&app.sibling, &ios_key, "ios", "precise", false, None);
    let nonce = timeout(Duration::from_secs(10), successor)
        .await??
        .ok_or("rollover grace did not assign request")?;
    app.sibling
        .control_ok("location.resolve", response(&ios_key, &nonce))
        .await?;
    let outcome = app.next().await?;
    assert_eq!(outcome["error"], false);
    assert!(outcome["parts"].to_string().contains("31.234567"));
    timeout(Duration::from_secs(10), ask_task).await???;
    android.abort();

    // Foreground Denied phone (coarse=None) must also survive a normal 25s watch rollover
    // without getting evicted during its 1-RTT rollover gap.
    let denied_key = "9".repeat(32);
    let denied_watch = watch_with(
        &app.phone,
        &denied_key,
        "android",
        "denied",
        false,
        Some(100),
    );
    assert_eq!(timeout(Duration::from_secs(10), denied_watch).await??, None);
    let during_rollover = app.ask().await?;
    assert!(during_rollover.as_array().is_some_and(|phones| {
        phones
            .iter()
            .any(|p| p["platform"] == "android" && p["live_fix"] == "denied")
    }));
    Ok(())
}

#[tokio::test]
async fn resolve_updates_permission_on_grant_and_downgrade() -> TestResult {
    let mut app = Harness::start().await?;
    let android = watch_with(
        &app.phone,
        &"3".repeat(32),
        "android",
        "undetermined",
        false,
        None,
    );
    let ios_key = "4".repeat(32);
    let ios = watch_with(&app.sibling, &ios_key, "ios", "undetermined", false, None);
    let devices = wait_for_devices(&mut app, 2).await?;
    let target = devices
        .as_array()
        .and_then(|phones| phones.iter().find(|p| p["platform"] == "ios"))
        .ok_or("missing ios")?;
    assert_eq!(target["live_fix"], "may_prompt");
    let nonce = timeout(Duration::from_secs(10), ios)
        .await??
        .ok_or("missing nonce")?;

    // Resolve with approximate fix: permission updates from undetermined -> approximate.
    app.sibling
        .control_ok(
            "location.resolve",
            json!({
                "installation": ios_key,
                "request": nonce,
                "outcome": {
                    "kind": "approximate",
                    "fix": {
                        "latitude_e2": 3123,
                        "longitude_e2": 12150,
                        "accuracy_km": 3,
                        "observed_age_ms": 0
                    }
                }
            }),
        )
        .await?;
    assert_eq!(app.next().await?["error"], false);

    // Abort the coarse-less android watch so it evicts immediately, leaving only ios
    // (1 device, so SelectPhone reports BeforeInfer snapshots without calling locate()).
    // Even BEFORE a successor watch arrives, resolve() updated permission to approximate
    // and post-resolve rollover grace keeps live_fix as approximate_only without flickering.
    android.abort();
    let _ = android.await;
    timeout(Duration::from_secs(10), async {
        loop {
            let rows = app.ask().await?;
            if rows.as_array().is_some_and(|phones| {
                phones.len() == 1
                    && phones[0]["platform"] == "ios"
                    && phones[0]["live_fix"] == "approximate_only"
                    && phones[0]["last_observation"]["accuracy_m"] == 3000
            }) {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;

    // Once the successor watch registers, it shows approximate_only with the stored observation.
    let next_watch = watch_with(&app.sibling, &ios_key, "ios", "approximate", false, None);
    timeout(Duration::from_secs(10), async {
        loop {
            let updated = app.ask().await?;
            if updated.as_array().is_some_and(|phones| {
                phones.len() == 1
                    && phones[0]["platform"] == "ios"
                    && phones[0]["live_fix"] == "approximate_only"
                    && phones[0]["last_observation"]["accuracy_m"] == 3000
            }) {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    next_watch.abort();
    Ok(())
}

#[tokio::test]
async fn ghost_devices_without_coarse_are_evicted_immediately_freeing_capacity() -> TestResult {
    let mut app = Harness::start().await?;
    // Connect and drop 20 undetermined devices (more than MAX_DEVICES = 16).
    for idx in 0u32..20 {
        let key = format!("{idx:032x}");
        let handle = watch_with(&app.phone, &key, "android", "undetermined", false, None);
        timeout(Duration::from_secs(10), async {
            loop {
                if app.ask().await?.as_array().is_some_and(|v| v.len() == 1) {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })
        .await??;
        handle.abort();
        let _ = handle.await;
        // Once the aborted watch closes, the ghost device with coarse=None is
        // evicted immediately rather than lingering for 30 minutes.
        timeout(Duration::from_secs(10), async {
            loop {
                if app.ask().await? == json!([]) {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn reject_stale_or_impossible_reports_without_creating_a_device() -> TestResult {
    let mut app = Harness::start().await?;
    for (age, latitude, permission, wait_ms) in [
        (1_801_000, 0, "approximate", None),
        (0, 9001, "precise", None),
        (0, 0, "denied", None),
        (0, 0, "precise", Some(0)),
        (0, 0, "precise", Some(25_001)),
    ] {
        let mut report = json!({
            "installation": "0".repeat(32),
            "platform": "android",
            "permission": permission,
            "coarse": {
                "latitude_e2": latitude,
                "longitude_e2": 0,
                "accuracy_km": 1,
                "observed_age_ms": age
            }
        });
        if let Some(ms) = wait_ms {
            report["wait_ms"] = json!(ms);
        }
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
    timeout(Duration::from_secs(10), async {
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
    timeout(Duration::from_secs(10), async {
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

#[tokio::test]
async fn surface_contract_and_budget_overflow_superseding_marker() -> TestResult {
    let source = Source::new(SourceId::new("ext:location")?, "extension");
    let service = LocationService::new(source)?;
    let registration = service.registration()?;
    let group = &registration.capability_groups[0];
    let instructions = group
        .instructions
        .as_deref()
        .ok_or("missing instructions")?;
    assert!(instructions.contains("<device_locations>"));
    assert!(instructions.contains("{{tool:locate}}"));
    let linked = link_capability_template(instructions, "ext_location_location", &["locate"]);
    assert!(linked.unresolved.is_empty());
    assert!(linked.text.contains("ext_location_location__locate"));

    let mut schema = group.entries[0].params_schema.clone();
    assert!(schema.to_string().contains("<device_locations>"));
    let unresolved = link_schema_descriptions(&mut schema, "ext_location_location", &["locate"]);
    assert!(unresolved.is_empty());

    // Tight dynamic hook budget emits a compact superseding marker instead of empty Vec::new().
    let mut app = Harness::with_hook_budget(80).await?;
    let phone = watch(&app.phone, &"7".repeat(32), "android");
    timeout(Duration::from_secs(10), async {
        loop {
            let observed = app.ask().await?;
            if observed == json!({"status": "budget_exceeded", "count": 1}) {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    phone.abort();
    Ok(())
}
