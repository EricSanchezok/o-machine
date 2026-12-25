// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Device enrollment and private navigation against a real gateway and push service.

mod harness;

use self::harness::Machine;
use crate::{
    harness::TestResult,
    local_storage::layout,
    runtime::{enroll, host, open, wait_until},
};
use o_machine_roamie_core::{
    contract::{
        lifecycle::ApplicationState,
        push::{NotificationEntry, PushRegistrationState},
    },
    runtime::{HostState, PushEnrollment, RuntimeError},
};
use om_ext_push::{
    contract::{Preferences, QuietHours},
    crypto::{Hint, Secret},
    relay::{Address, Language, Provider},
};
use sdk::CreatePairingRequest;
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

fn permitted() -> HostState {
    let mut state = host();
    state.device.notifications_permitted = true;
    state
}

fn target(origin: &str, token: &str) -> PushEnrollment {
    PushEnrollment {
        namespace: "push".into(),
        trusted_origins: vec![origin.to_owned()],
        address: Address {
            provider: Provider::Fcm,
            application: "dev.omachine.roamie".into(),
            token: token.to_owned(),
            fcm_target: None,
            web_push: None,
        },
        language: Language::ZhHans,
    }
}

#[tokio::test]
async fn lost_relay_response_can_still_complete_with_late_device_proof() -> TestResult {
    let mut machine = Machine::start().await?;
    let root = tempfile::tempdir()?;
    let runtime = open(&layout(root.path())?, Arc::default(), permitted()).await?;
    let pairing = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&pairing).await?;
    wait_until(&runtime, |_| true).await?;
    let origin = machine.relay.origin.clone();
    let result = session.enroll_push(target(&origin, "lost-reply")).await;
    assert_eq!(result, Err(RuntimeError::Interrupted));
    let pending = session.push_snapshot().await?;
    assert_eq!(pending.registration, PushRegistrationState::Registering);
    assert!(pending.verification_retry_at_ms.is_some());
    let hint = machine.relay.receive().await?;
    runtime.accept_notification(&hint, vec![origin]).await?;
    let verified = session.push_snapshot().await?;
    assert_eq!(verified.registration, PushRegistrationState::Registered);
    assert!(verified.verification_retry_at_ms.is_none());
    runtime.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn trust_and_platform_permission_precede_address_submission_and_pending_survives_restart()
-> TestResult {
    let mut machine = Machine::start().await?;
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let vault = Arc::default();
    let runtime = open(&dirs, Arc::clone(&vault), host()).await?;
    let pairing = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&pairing).await?;
    wait_until(&runtime, |_| true).await?;
    let approved = vec![machine.relay.origin.clone()];
    let directory = session.push_directory(approved.clone()).await?;
    assert_eq!(directory.instances.len(), 1);
    assert_eq!(
        directory.instances[0].trusted_origin.as_ref(),
        Some(&machine.relay.origin)
    );
    assert_eq!(
        directory.device.registration,
        PushRegistrationState::PermissionRequired
    );
    assert_eq!(
        session
            .enroll_push(target(&machine.relay.origin, "fake-address"))
            .await
            .err(),
        Some(RuntimeError::PermissionDenied)
    );
    runtime.update_host(permitted()).await?;
    assert_eq!(
        session
            .enroll_push(target("https://wrong.example", "fake-address"))
            .await
            .err(),
        Some(RuntimeError::PermissionDenied)
    );
    assert!(machine.relay.inbound.try_recv().is_err());
    session
        .enroll_push(target(&machine.relay.origin, "fake-address"))
        .await?;
    let challenge = machine.relay.receive().await?;
    let snapshot = session.push_snapshot().await?;
    assert!(snapshot.verification_retry_at_ms.is_some());
    session
        .enroll_push(target(&machine.relay.origin, "fake-address"))
        .await?;
    assert!(machine.relay.inbound.try_recv().is_err());
    assert_eq!(snapshot.registration, PushRegistrationState::Registering);
    assert!(!serde_json::to_string(&session.push_snapshot().await?)?.contains("fake-address"));
    assert!(
        vault
            .unlocked()?
            .values()
            .all(|bytes| !bytes.windows(12).any(|part| part == b"fake-address"))
    );
    runtime.shutdown().await?;
    let reopened = open(&dirs, vault, permitted()).await?;
    let active = reopened.activate(&pairing).await?;
    wait_until(&reopened, |_| true).await?;
    assert!(
        reopened
            .accept_notification(&challenge, vec![])
            .await
            .is_err()
    );
    let result = reopened
        .accept_notification(&challenge, approved.clone())
        .await?;
    assert_eq!(
        result,
        NotificationEntry::Confirmed {
            pairing: pairing.instance_id()
        }
    );
    assert!(
        reopened
            .accept_notification(&challenge, approved.clone())
            .await
            .is_err()
    );
    assert_eq!(
        active.push_snapshot().await?.registration,
        PushRegistrationState::Registered
    );
    verify_quiet_hours(&active).await?;
    assert!(active.disable_push().await?);
    assert!(machine.relay.revoked.try_recv().is_ok());
    assert_eq!(
        active.push_snapshot().await?.registration,
        PushRegistrationState::Unregistered
    );
    reopened.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn revoked_challenge_only_retires_the_original_pairing() -> TestResult {
    let mut machine = Machine::start().await?;
    let root = tempfile::tempdir()?;
    let runtime = open(&layout(root.path())?, Arc::default(), permitted()).await?;
    let original = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&original).await?;
    wait_until(&runtime, |_| true).await?;
    session
        .enroll_push(target(&machine.relay.origin, "original"))
        .await?;
    let challenge = machine.relay.receive().await?;
    let other = enroll(
        &runtime,
        &machine.admin,
        CreatePairingRequest::data_only(None),
    )
    .await?;
    let healthy = runtime.activate(&other).await?;
    wait_until(&runtime, |_| true).await?;
    let token = machine
        .admin
        .tokens()
        .list()
        .await?
        .into_iter()
        .find(|token| token.policy.source_id == original.channel().source_id)
        .ok_or("missing test token")?;
    assert!(machine.admin.tokens().revoke(&token.id).await?);
    let result = runtime
        .accept_notification(&challenge, vec![machine.relay.origin.clone()])
        .await;
    assert_eq!(
        result.err(),
        Some(o_machine_roamie_core::RoamieError::AuthenticationExpired.into())
    );
    let blocked = runtime
        .pairings()
        .await?
        .into_iter()
        .find(|pairing| pairing.instance_id() == original.instance_id())
        .ok_or("missing pairing")?;
    assert_eq!(blocked.blocked_outbox_count(), Some(0));
    assert!(runtime.launch_pairing().await?.as_ref() == Some(&other));
    healthy.snapshot().await?;
    runtime.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn changing_to_another_trusted_relay_requires_an_explicit_new_registration() -> TestResult {
    let mut machine = Machine::start().await?;
    let root = tempfile::tempdir()?;
    let runtime = open(&layout(root.path())?, Arc::default(), permitted()).await?;
    let pairing = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&pairing).await?;
    wait_until(&runtime, |_| true).await?;
    let mut replacement = harness::Relay::start().await?;
    let approved = vec![machine.relay.origin.clone(), replacement.origin.clone()];
    session
        .enroll_push(target(&machine.relay.origin, "first"))
        .await?;
    let challenge = machine.relay.receive().await?;
    runtime
        .accept_notification(&challenge, approved.clone())
        .await?;
    assert_eq!(
        session
            .push_directory(approved.clone())
            .await?
            .device
            .registration,
        PushRegistrationState::Registered
    );

    machine.switch_relay(&replacement.origin).await?;
    let changed = session.push_directory(approved.clone()).await?;
    assert_eq!(
        changed.instances[0].trusted_origin.as_ref(),
        Some(&replacement.origin)
    );
    assert_eq!(
        changed.device.registration,
        PushRegistrationState::ServiceChanged
    );
    assert!(
        session
            .enroll_push(target(&replacement.origin, "second"))
            .await
            .is_err()
    );
    assert!(replacement.inbound.try_recv().is_err());
    assert!(session.disable_push().await?);
    assert!(machine.relay.revoked.try_recv().is_ok());
    session
        .enroll_push(target(&replacement.origin, "second"))
        .await?;
    let challenge = replacement.receive().await?;
    runtime
        .accept_notification(&challenge, approved.clone())
        .await?;
    assert_eq!(
        session.push_directory(approved).await?.device.registration,
        PushRegistrationState::Registered
    );
    runtime.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn only_a_fresh_receipt_selects_the_original_pairing_and_only_once() -> TestResult {
    let mut machine = Machine::start().await?;
    let approved = vec![machine.relay.origin.clone()];
    let root = tempfile::tempdir()?;
    let runtime = open(&layout(root.path())?, Arc::default(), permitted()).await?;
    let original = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let other = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&original).await?;
    wait_until(&runtime, |_| true).await?;
    session
        .enroll_push(target(&machine.relay.origin, "first"))
        .await?;
    let challenge = machine.relay.receive().await?;
    runtime
        .accept_notification(&challenge, approved.clone())
        .await?;
    machine.reply(&original.channel().source_id).await?;
    assert!(
        timeout(Duration::from_millis(350), machine.relay.inbound.recv())
            .await
            .is_err()
    );
    runtime.activate(&other).await?;
    wait_until(&runtime, |_| true).await?;
    machine
        .wait_backgrounded(&original.channel().source_id)
        .await?;
    let expected = machine.reply(&original.channel().source_id).await?;
    let received = machine.relay.receive().await?;
    let registration = Hint::parse(&received)?.registration();
    let forged = Hint::Notification {
        registration,
        sealed: [0; 64],
    }
    .encoded();
    assert!(
        runtime
            .accept_notification(&forged, approved.clone())
            .await
            .is_err()
    );
    assert_eq!(
        runtime
            .current_session()
            .ok_or("no active session")?
            .id()
            .channel,
        *other.channel()
    );
    let selected = runtime
        .accept_notification(&received, approved.clone())
        .await?;
    let NotificationEntry::Reply {
        event_id, pairing, ..
    } = selected
    else {
        return Err("expected a reply".into());
    };
    assert_eq!(event_id, expected.to_string());
    assert_eq!(pairing, original.instance_id());
    wait_until(&runtime, |_| true).await?;
    runtime.activate(&other).await?;
    wait_until(&runtime, |_| true).await?;
    let replay = runtime
        .accept_notification(&received, approved.clone())
        .await;
    let saved = runtime.pairings().await?;
    let source = saved
        .iter()
        .find(|item| **item == original)
        .ok_or("missing recipient")?;
    assert!(matches!(replay, Err(RuntimeError::Refused)));
    assert_eq!(source.blocked_outbox_count(), None);
    assert_eq!(
        runtime
            .current_session()
            .ok_or("no second session")?
            .id()
            .channel,
        *other.channel()
    );
    let _ = runtime.remove_pairing(&original).await?;
    assert!(machine.relay.revoked.try_recv().is_ok());
    assert!(
        runtime
            .accept_notification(&received, approved)
            .await
            .is_err()
    );
    runtime.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn rotation_preserves_previous_address_until_proof_and_background_releases_presence()
-> TestResult {
    let mut machine = Machine::start().await?;
    let approved = vec![machine.relay.origin.clone()];
    let root = tempfile::tempdir()?;
    let vault = Arc::default();
    let runtime = open(&layout(root.path())?, Arc::clone(&vault), permitted()).await?;
    let pairing = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&pairing).await?;
    wait_until(&runtime, |_| true).await?;
    session
        .enroll_push(target(&machine.relay.origin, "old"))
        .await?;
    let first = machine.relay.receive().await?;
    runtime
        .accept_notification(&first, approved.clone())
        .await?;
    session
        .enroll_push(target(&machine.relay.origin, "new"))
        .await?;
    let second = machine.relay.receive().await?;
    let recognized = |hint: &str| {
        o_machine_roamie_core::runtime::recognizes_notification(
            vault.as_ref(),
            &pairing.instance_id(),
            hint,
            &approved,
        )
    };
    assert!(!recognized(&first));
    assert!(recognized(&second));
    assert!(machine.relay.revoked.try_recv().is_err());
    let mut hidden = permitted();
    hidden.application = ApplicationState::Background;
    runtime.update_host(hidden).await?;
    machine
        .wait_backgrounded(&pairing.channel().source_id)
        .await?;
    machine.reply(&pairing.channel().source_id).await?;
    let notice = machine.relay.receive().await?;
    assert!(recognized(&notice));
    vault
        .locked
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(!recognized(&notice));
    vault
        .locked
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let fake = Hint::Notification {
        registration: Hint::parse(&notice)?.registration(),
        sealed: [0; 64],
    };
    assert!(!recognized(&fake.encoded()));
    assert_eq!(
        Hint::parse(&notice)?.registration(),
        Hint::parse(&first)?.registration()
    );
    assert!(
        runtime
            .accept_notification(&second, approved.clone())
            .await
            .is_err()
    );
    runtime.update_host(permitted()).await?;
    wait_until(&runtime, |_| true).await?;
    runtime
        .accept_notification(&second, approved.clone())
        .await?;
    assert!(machine.relay.revoked.try_recv().is_ok());
    assert!(!recognized(&notice));
    assert!(!recognized(&second));
    assert!(
        runtime
            .accept_notification(&notice, approved.clone())
            .await
            .is_err()
    );
    let stale = Hint::Challenge {
        registration: Hint::parse(&first)?.registration(),
        challenge: Secret::generate(),
    }
    .encoded();
    assert!(runtime.accept_notification(&stale, approved).await.is_err());
    runtime.shutdown().await?;
    Ok(())
}

async fn verify_quiet_hours(active: &o_machine_roamie_core::runtime::SessionHandle) -> TestResult {
    let prefs = Preferences {
        quiet_hours: Some(QuietHours {
            time_zone: "Asia/Shanghai".into(),
            start_minute: 1380,
            end_minute: 420,
        }),
        ..Preferences::default()
    };
    active.update_push_preferences(prefs.clone()).await?;
    assert_eq!(active.push_snapshot().await?.preferences, prefs);
    let mut invalid = prefs.clone();
    if let Some(hours) = invalid.quiet_hours.as_mut() {
        hours.end_minute = hours.start_minute;
    }
    assert!(active.update_push_preferences(invalid).await.is_err());
    assert_eq!(active.push_snapshot().await?.preferences, prefs);
    Ok(())
}

#[tokio::test]
async fn retry_deadline_is_scoped_to_registering_and_expired_or_confirmed_pending_recover()
-> TestResult {
    let mut machine = Machine::start().await?;
    let root = tempfile::tempdir()?;
    let vault = Arc::new(crate::harness::DeviceVault::default());
    let runtime = open(&layout(root.path())?, Arc::clone(&vault), permitted()).await?;
    let pairing = enroll(&runtime, &machine.admin, CreatePairingRequest::full(None)).await?;
    let session = runtime.activate(&pairing).await?;
    wait_until(&runtime, |_| true).await?;
    let approved = vec![machine.relay.origin.clone()];
    session
        .enroll_push(target(&machine.relay.origin, "pending-token"))
        .await?;
    let _first = machine.relay.receive().await?;
    assert!(
        session
            .push_snapshot()
            .await?
            .verification_retry_at_ms
            .is_some()
    );

    // Revoking platform permission clears the retry timer while preserving the pending record.
    runtime.update_host(host()).await?;
    let blocked = session.push_snapshot().await?;
    assert_eq!(
        blocked.registration,
        PushRegistrationState::PermissionRequired
    );
    assert_eq!(blocked.verification_retry_at_ms, None);
    runtime.update_host(permitted()).await?;

    // Changing the relay service clears the retry timer on the directory snapshot.
    let replacement = harness::Relay::start().await?;
    let both = vec![machine.relay.origin.clone(), replacement.origin.clone()];
    machine.switch_relay(&replacement.origin).await?;
    let changed = session.push_directory(both).await?.device;
    assert_eq!(changed.registration, PushRegistrationState::ServiceChanged);
    assert_eq!(changed.verification_retry_at_ms, None);
    machine.switch_relay(&machine.relay.origin.clone()).await?;

    // Once the resend delay elapses, enrolling again supersedes and revokes the old challenge.
    let slot = format!("roamie-v1-{}-push", pairing.instance_id());
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?;
    {
        let mut guard = vault.unlocked()?;
        let mut record: serde_json::Value =
            serde_json::from_slice(guard.get(&slot).ok_or("missing push slot")?)?;
        record["pending"]["challenge_until"] = serde_json::json!(now + 200_000);
        guard.insert(slot.clone(), serde_json::to_vec(&record)?);
    }
    session
        .enroll_push(target(&machine.relay.origin, "pending-token"))
        .await?;
    assert!(machine.relay.revoked.try_recv().is_ok());
    let _second = machine.relay.receive().await?;

    // An expired first-time pending route keeps its provider alongside RenewalRequired.
    {
        let mut guard = vault.unlocked()?;
        let mut record: serde_json::Value =
            serde_json::from_slice(guard.get(&slot).ok_or("missing push slot")?)?;
        record["pending"]["challenge_until"] = serde_json::json!(1);
        guard.insert(slot.clone(), serde_json::to_vec(&record)?);
    }
    let expired = session.push_snapshot().await?;
    assert_eq!(expired.registration, PushRegistrationState::RenewalRequired);
    assert_eq!(expired.namespace.as_deref(), Some("push"));
    assert_eq!(expired.provider, Some(Provider::Fcm));
    assert_eq!(expired.verification_retry_at_ms, None);

    // A confirmed pending route that failed OMS activation reports RenewalRequired
    // without a retry timer and finishes registration without resending a challenge.
    {
        let mut guard = vault.unlocked()?;
        let mut record: serde_json::Value =
            serde_json::from_slice(guard.get(&slot).ok_or("missing push slot")?)?;
        record["pending"]["challenge_until"] = serde_json::json!(now + 300_000);
        record["pending"]["confirmed_until"] = serde_json::json!(now + 86_400_000);
        guard.insert(slot, serde_json::to_vec(&record)?);
    }
    let confirmed = session.push_snapshot().await?;
    assert_eq!(
        confirmed.registration,
        PushRegistrationState::RenewalRequired
    );
    assert_eq!(confirmed.verification_retry_at_ms, None);
    session
        .enroll_push(target(&machine.relay.origin, "pending-token"))
        .await?;
    assert!(machine.relay.inbound.try_recv().is_err());
    let registered = session.push_directory(approved).await?.device;
    assert_eq!(registered.registration, PushRegistrationState::Registered);
    assert_eq!(registered.verification_retry_at_ms, None);

    runtime.shutdown().await?;
    Ok(())
}
