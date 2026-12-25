// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{Harness, TestResult};
use om_ext_push::{
    client::PushClient,
    contract::{Destination, Preferences, Presence, Proof, Register, RegistrationState, Resolve},
    crypto::{Hint, OpaqueId, Receipt, Secret},
    relay::Grant,
    state::Device,
};
use proto::{
    SourceId,
    event::{AssistantTurn, Event, EventKind, EventStream, Part},
    signal::Signal,
};
use serde_json::json;
use std::time::Duration;
use tokio::time::{sleep, timeout};

fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub(super) fn request(origin: &str, foreground: bool) -> Register {
    Register {
        installation: Secret::generate(),
        grant: Grant {
            registration: OpaqueId::random(),
            sender: Secret::generate(),
        },
        hint_key: Secret::generate(),
        previous: None,
        preferences: Preferences::default(),
        relay_origin: origin.to_owned(),
        expires_at_ms: now() + 120_000,
        foreground,
    }
}

pub(super) fn proof(request: &Register) -> Proof {
    Proof {
        registration: request.grant.registration,
        installation: request.installation.clone(),
    }
}

fn reply(channel: &SourceId, id: u64) -> Event {
    Event {
        id,
        stream: EventStream::Channel(channel.clone()),
        source: None,
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("private test sentence")],
            ..Default::default()
        }),
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at: now(),
    }
}

fn publish_channel_events(app: &Harness) -> TestResult {
    let bus = app.kernel.signals();
    bus.publish(Signal::EventAppended {
        event: reply(&app.source, 2),
        standalone: true,
    });
    bus.publish(Signal::EventAppended {
        event: reply(&SourceId::new("somebody:else")?, 3),
        standalone: false,
    });
    let mut echo = reply(&app.source, 4);
    echo.kind = EventKind::User {
        parts: vec![Part::text("echo")],
    };
    bus.publish(Signal::EventAppended {
        event: echo,
        standalone: false,
    });
    let mut interrupted = reply(&app.source, 5);
    interrupted.interrupted = true;
    bus.publish(Signal::EventAppended {
        event: interrupted,
        standalone: false,
    });
    let committed = Signal::EventAppended {
        event: reply(&app.source, 6),
        standalone: false,
    };
    bus.publish(committed.clone());
    bus.publish(committed);

    Ok(())
}

#[tokio::test]
async fn retry_rechecks_the_wall_deadline_after_an_early_timer_wakeup() -> TestResult {
    let mut app = Harness::start().await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let device = request(&app.origin, false);
    phone.register(&device).await?;
    app.refuse_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    publish_channel_events(&app)?;
    let first = timeout(Duration::from_secs(4), app.received.recv())
        .await?
        .ok_or("first submission")?;

    // Wait until the explicit refusal has persisted its retry deadline before
    // jumping only Tokio's timers ahead of the UTC deadline, as when wall time goes backwards.
    let key = format!("devices.v1.{}", device.installation.fingerprint().encoded());
    timeout(Duration::from_secs(10), async {
        loop {
            if let Some(row) = app.driver.state().get(&key).await?
                && serde_json::from_value::<Device>(row)?
                    .due_at(first.delivery)
                    .is_some()
            {
                return TestResult::Ok(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(2100)).await;
    tokio::time::resume();
    let retry = timeout(Duration::from_secs(10), app.received.recv())
        .await?
        .ok_or("missing retry")?;
    assert_eq!(first.delivery, retry.delivery);
    assert!(app.received.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn removing_a_device_during_backoff_prevents_the_queued_retry() -> TestResult {
    let mut app = Harness::start().await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let device = request(&app.origin, false);
    phone.register(&device).await?;
    app.refuse_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    publish_channel_events(&app)?;
    let first = timeout(Duration::from_secs(4), app.received.recv())
        .await?
        .ok_or("first submission")?;
    let key = format!("devices.v1.{}", device.installation.fingerprint().encoded());
    let retry_at = timeout(Duration::from_secs(4), async {
        loop {
            let row = app
                .driver
                .state()
                .get(&key)
                .await?
                .ok_or("missing device")?;
            if let Some(due) = serde_json::from_value::<Device>(row)?.due_at(first.delivery) {
                return TestResult::Ok(due);
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    phone.remove(&proof(&device)).await?;
    let until_retry = Duration::from_millis(u64::try_from((retry_at - now()).max(0))?);
    assert!(
        timeout(
            until_retry + Duration::from_millis(300),
            app.received.recv()
        )
        .await
        .is_err()
    );
    assert!(app.driver.state().get(&key).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn two_installations_only_the_background_one_receives_a_single_private_hint() -> TestResult {
    let mut app = Harness::start().await?;
    let first = PushClient::new(&app.phone, "push")?;
    let second = PushClient::new(&app.sibling, "push")?;
    let other = PushClient::new(&app.other, "push")?;
    let active = request(&app.origin, true);
    let sleeping = request(&app.origin, false);
    assert!(
        app.phone
            .control_ok("push.status", json!({"as_actor":"other"}))
            .await
            .is_err()
    );
    assert_eq!(
        first.register(&active).await?.state,
        RegistrationState::Active
    );
    assert_eq!(
        second.register(&sleeping).await?.state,
        RegistrationState::Active
    );
    assert_eq!(first.status().await?.active, 2);
    assert_eq!(other.status().await?.active, 0);
    let mut wrong = proof(&sleeping);
    wrong.installation = active.installation.clone();
    assert!(first.remove(&wrong).await.is_err());
    assert!(other.remove(&proof(&sleeping)).await.is_err());

    publish_channel_events(&app)?;
    let sent = timeout(Duration::from_secs(4), app.received.recv())
        .await?
        .ok_or("missing notification")?;
    assert_eq!(sent.grant.registration, sleeping.grant.registration);
    let encoded = serde_json::to_string(&sent)?;
    assert!(!encoded.contains("private test sentence") && !encoded.contains(app.source.as_str()));
    let hint = Hint::parse(&sent.hint)?;
    let receipt = Receipt::open(&hint, sent.grant.registration, &sleeping.hint_key, now())?;
    let resolve = Resolve {
        proof: proof(&sleeping),
        receipt: receipt.id,
    };
    assert!(other.resolve(&resolve).await.is_err());
    assert_eq!(
        second.resolve(&resolve).await?,
        Destination::Reply { event_id: 6 }
    );
    assert!(matches!(
        second.resolve(&resolve).await,
        Err(sdk::GatewayError::Control { code, .. }) if code == "unauthorized"
    ));
    assert!(
        timeout(Duration::from_millis(150), app.received.recv())
            .await
            .is_err()
    );

    app.revoke_sibling();
    timeout(Duration::from_secs(4), async {
        while !first.status().await.is_ok_and(|s| s.paused == 2) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let status = first
        .presence(&Presence {
            proof: proof(&active),
            foreground: false,
            sequence: 2,
        })
        .await?;
    assert_eq!(status.state, RegistrationState::Paused);
    assert_eq!(
        first.register(&active).await?.state,
        RegistrationState::Active
    );
    assert_eq!(first.status().await?.active, 1);
    assert_eq!(
        first.remove(&proof(&active)).await?.state,
        RegistrationState::Removed
    );
    assert_eq!(first.status().await?.active, 0);
    Ok(())
}
