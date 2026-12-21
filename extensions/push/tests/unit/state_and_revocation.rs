// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::{
    contract::{Destination, Preferences, Proof, Register, RegistrationState},
    crypto::{Hint, OpaqueId, Receipt, Secret},
    listener::Activity,
    relay::{Grant, Outcome},
    state::Device,
};
use proto::SourceId;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture() -> TestResult<(Device, Register, Activity)> {
    let source = SourceId::new("mobile:shared")?;
    let registration = Register {
        installation: Secret::generate(),
        grant: Grant {
            registration: OpaqueId::random(),
            sender: Secret::generate(),
        },
        hint_key: Secret::generate(),
        previous: None,
        preferences: Preferences::default(),
        relay_origin: "https://push.example".into(),
        expires_at_ms: 600_000,
        foreground: false,
    };
    let device =
        Device::enroll(source.clone(), &registration, 500_000, 10).ok_or("enrollment failed")?;
    let activity = Activity {
        key: "reply/7".into(),
        channel: Some(source),
        destination: Destination::Reply { event_id: 7 },
        occurred_at_ms: 15,
    };
    Ok((device, registration, activity))
}

#[test]
fn owner_and_installation_are_both_required_and_recovery_needs_fresh_authorization() -> TestResult {
    let (mut device, registration, activity) = fixture()?;
    let source = SourceId::new("mobile:shared")?;
    let mut proof = Proof {
        registration: registration.grant.registration,
        installation: registration.installation,
    };
    assert!(device.owns(&source, &proof));
    assert!(!device.owns(&SourceId::new("mobile:other")?, &proof));
    proof.installation = Secret::generate();
    assert!(!device.owns(&source, &proof));
    let saved = serde_json::to_string(&device)?;
    assert!(!saved.contains(&*registration.grant.sender.encoded()));
    assert!(!saved.contains(&*registration.hint_key.encoded()));
    let restored: Device = serde_json::from_str(&saved)?;
    assert_eq!(restored.state(15), RegistrationState::Paused);
    assert_eq!(device.state(500_000), RegistrationState::Expired);
    device.suspend();
    assert!(device.enqueue(&activity, 16).is_none());
    Ok(())
}

#[test]
fn late_transition_and_late_failure_cannot_unmute_or_disable_the_wrong_route() -> TestResult {
    let (mut device, registration, activity) = fixture()?;
    device.set_presence(3, true, 15);
    device.set_presence(2, false, 16);
    assert!(device.enqueue(&activity, 17).is_none());
    device.set_presence(4, false, 18);
    let delivery = device.enqueue(&activity, 19).ok_or("not scheduled")?;
    assert!(device.enqueue(&activity, 19).is_none());
    let send = device
        .prepare(delivery, registration.grant, &registration.hint_key, 19)
        .ok_or("not ready")?;
    assert!(!device.finish(OpaqueId::random(), delivery, Outcome::InvalidAddress, 21));
    assert!(device.finish(send.grant.registration, delivery, Outcome::Unknown, 22));
    assert!(device.due_at(delivery).is_none());
    let receipt = Receipt::open(
        &Hint::parse(&send.hint)?,
        send.grant.registration,
        &registration.hint_key,
        23,
    )?;
    assert_eq!(device.consume(receipt.id, 24), Some(activity.destination));
    assert!(device.consume(receipt.id, 25).is_none());
    Ok(())
}

#[test]
fn a_provider_outage_does_not_revoke_the_installation() -> TestResult {
    let (mut device, request, mut activity) = fixture()?;
    let id = device.enqueue(&activity, 16).ok_or("missing send")?;
    device
        .prepare(id, request.grant.clone(), &request.hint_key, 16)
        .ok_or("not ready")?;
    assert!(device.finish(request.grant.registration, id, Outcome::Unavailable, 17));
    assert_eq!(device.state(18), RegistrationState::Active);
    activity.key = "reply/8".into();
    activity.destination = Destination::Reply { event_id: 8 };
    activity.occurred_at_ms = 30_000;
    let second = device
        .enqueue(&activity, 30_001)
        .ok_or("next notification was lost")?;
    device
        .prepare(second, request.grant.clone(), &request.hint_key, 30_002)
        .ok_or("not ready")?;
    assert!(device.finish(request.grant.registration, second, Outcome::Denied, 30_003));
    assert_eq!(device.state(30_004), RegistrationState::Paused);
    Ok(())
}

#[test]
fn retry_budget_is_bounded_and_submission_is_not_implied_by_a_timeout() -> TestResult {
    let (mut device, request, activity) = fixture()?;
    let id = device.enqueue(&activity, 16).ok_or("missing send")?;
    for attempt in 0..4 {
        let now = device.due_at(id).ok_or("missing retry")?;
        if attempt > 0 {
            assert!(
                device
                    .prepare(id, request.grant.clone(), &request.hint_key, now - 1)
                    .is_none()
            );
        }
        let send = device
            .prepare(id, request.grant.clone(), &request.hint_key, now)
            .ok_or("not ready")?;
        assert_eq!(send.delivery, id);
        assert!(device.due_at(id).is_none());
        assert!(device.finish(request.grant.registration, id, Outcome::Retryable, now + 1));
    }
    assert!(device.due_at(id).is_none());
    Ok(())
}
