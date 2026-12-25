// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Interrupted and retired broker routes cannot take local controls hostage.

use super::{
    faults::{Connected, Reply, with_responses},
    host,
};
use crate::harness::TestResult;
use axum::http::StatusCode;
use gateway::protocol::PATH_CONTROL;
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        connection::{AuthenticationState, ConnectionState},
        push::PushRegistrationState,
    },
    runtime::PushEnrollment,
};
use om_ext_push::relay::{Address, Language, Provider};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::time::Duration;
use tokio::time::timeout;

async fn prepare(connected: &Connected) -> TestResult {
    let owner = connected.session.id().channel.source_id.as_str();
    let instance = connected.session.pairing_instance_id().await?;
    connected
        .vault
        .install_push_route(&instance, owner, "http://127.0.0.1:1")?;
    queue_directory(connected)
}

fn queue_directory(connected: &Connected) -> TestResult {
    let owner = connected.session.id().channel.source_id.as_str();
    let actions = om_ext_push::contract::ACTIONS
        .iter()
        .map(|name| json!({"name":name}))
        .collect::<Vec<_>>();
    connected.next_reply(PATH_CONTROL,Reply::Control(json!({
        "ok":true,"payload":{"services":[{"namespace":"push","owner":owner,"interface":"push@1.0","actions":actions}]}
    })))?;
    Ok(())
}

#[tokio::test]
async fn local_opt_out_does_not_wait_for_a_stalled_presence_request() -> TestResult {
    with_responses(async |connected| {
        prepare(&connected).await?;
        let stalled = connected.hold_reply(PATH_CONTROL, Reply::Forward)?;
        let mut foreground = host();
        foreground.device.notifications_permitted = true;
        connected.runtime.update_host(foreground).await?;
        stalled.arrived.await?;
        let result = timeout(Duration::from_secs(6), connected.session.disable_push()).await;
        let _ = stalled.release.send(());
        // An unreachable distributor may not acknowledge, but opt-out must finish.
        assert!(!result??);
        assert_eq!(
            connected.session.push_snapshot().await?.registration,
            PushRegistrationState::Unregistered
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn local_opt_out_interrupts_a_stalled_renewal_without_restoring_the_route() -> TestResult {
    with_responses(async |connected| {
        prepare(&connected).await?;
        // A paused presence requires a fresh token check, directory lookup
        // and register call. Stall just the final call while the lock is held.
        connected.next_reply(PATH_CONTROL, Reply::Control(json!({
            "ok":true, "payload":{"id":"A".repeat(22),"state":"paused","expires_at_ms":0,"sequence":0}
        })))?;
        connected.next_reply(PATH_CONTROL, Reply::Forward)?;
        queue_directory(&connected)?;
        let stalled = connected.hold_reply(PATH_CONTROL, Reply::Forward)?;
        let mut foreground = host();
        foreground.device.notifications_permitted = true;
        connected.runtime.update_host(foreground).await?;
        timeout(Duration::from_secs(6), stalled.arrived).await??;
        let result = timeout(Duration::from_secs(6), connected.session.disable_push()).await;
        let _ = stalled.release.send(());
        assert!(!result??);
        assert_eq!(connected.session.push_snapshot().await?.registration, PushRegistrationState::Unregistered);
        Ok(())
    }).await
}

#[tokio::test]
async fn terminal_route_stops_polling_until_explicit_enrollment() -> TestResult {
    for state in ["invalid_address", "removed"] {
        with_responses(async |connected| {
            prepare(&connected).await?;
            connected.next_reply(PATH_CONTROL,Reply::Control(json!({
                "ok":true,"payload":{"id":"A".repeat(22),"state":state,"expires_at_ms":0,"sequence":0}
            })))?;
            let unexpected = connected.hold_reply(PATH_CONTROL,Reply::Forward)?;
            let mut foreground = host();
            foreground.device.notifications_permitted = true;
            connected.runtime.update_host(foreground).await?;
            timeout(Duration::from_secs(6),async {
                while connected.session.push_snapshot().await?.registration != PushRegistrationState::RenewalRequired {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok::<_,o_machine_roamie_core::runtime::RuntimeError>(())
            }).await??;
            connected.runtime.update_host(host()).await?;
            connected.runtime.update_host(foreground).await?;
            assert!(timeout(Duration::from_millis(180),unexpected.arrived).await.is_err());
            Ok(())
        }).await?;
    }
    Ok(())
}

#[tokio::test]
async fn enroll_push_unauthorized_records_persistent_pairing_denial() -> TestResult {
    let address = Address {
        provider: Provider::Fcm,
        application: "dev.omachine.roamie".into(),
        token: "push-token".into(),
        fcm_target: None,
        web_push: None,
    };
    let fingerprint = Sha256::digest(serde_json::to_vec(&address)?).to_vec();
    let origin = "http://127.0.0.1:1";
    for pending_only in [true, false] {
        let address = address.clone();
        let fingerprint = fingerprint.clone();
        with_responses(async move |connected| {
            let owner = connected.session.id().channel.source_id.as_str();
            let instance = connected.session.pairing_instance_id().await?;
            let secret = "A".repeat(43);
            let route = json!({
                "grant": {"registration": "A".repeat(22), "sender": secret},
                "administrator": secret,
                "hint_key": secret,
                "provider": "fcm",
                "language": "en",
                "address_fingerprint": fingerprint,
                "challenge_until": i64::MAX,
                "confirmed_until": i64::MAX,
                "registered_until": if pending_only { serde_json::Value::Null } else { json!(i64::MAX) }
            });
            let installation = json!({
                "version": 1,
                "secret": secret,
                "broker": {"namespace": "push", "owner": owner, "origin": origin},
                "preferences": {"replies": true, "followed_bots": []},
                "active": if pending_only { serde_json::Value::Null } else { route.clone() },
                "pending": if pending_only { route } else { serde_json::Value::Null }
            });
            connected.vault.unlocked()?.insert(
                format!("roamie-v1-{instance}-push"),
                serde_json::to_vec(&installation)?,
            );

            // The active route also triggers a foreground heartbeat. Observe its
            // directory lookup before scripting enrollment on the same Control
            // URL. A pending route has no heartbeat.
            let presence = if pending_only {
                None
            } else {
                Some(connected.hold_reply(PATH_CONTROL, Reply::Reject(StatusCode::SERVICE_UNAVAILABLE))?)
            };
            let mut foreground = host();
            foreground.device.notifications_permitted = true;
            connected.runtime.update_host(foreground).await?;
            if let Some(probe) = presence {
                probe.arrived.await?;
                let _ = probe.release.send(());
            }

            queue_directory(&connected)?;
            connected.next_reply(
                PATH_CONTROL,
                Reply::Control(json!({
                    "ok": true,
                    "payload": {"relay_origin": origin, "revision": 1, "active": 0, "paused": 0}
                })),
            )?;
            // Let the gateway verify the token, then verify the owner. The
            // authenticated 401 belongs to push.register itself.
            connected.next_reply(PATH_CONTROL, Reply::Forward)?;
            queue_directory(&connected)?;
            connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;

            let result = connected
                .session
                .enroll_push(PushEnrollment {
                    namespace: "push".into(),
                    trusted_origins: vec![origin.to_owned()],
                    address,
                    language: Language::En,
                })
                .await;
            assert_eq!(result, Err(RoamieError::AuthenticationExpired.into()));

            let status = connected.runtime.status();
            assert_eq!(status.last_error, Some(RoamieError::AuthenticationExpired.into()));
            let env = status.environment.ok_or("missing environment")?;
            assert_eq!(env.authentication, AuthenticationState::Expired);
            assert_eq!(env.data, ConnectionState::Disconnected);
            assert!(connected.runtime.launch_pairing().await?.is_none());
            let blocked = connected
                .runtime
                .pairings()
                .await?
                .pop()
                .ok_or("missing pairing")?;
            assert_eq!(blocked.blocked_outbox_count(), Some(0));
            assert!(connected.vault.unlocked()?.is_empty());
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn heartbeat_unauthorized_clears_lease_and_records_persistent_pairing_denial() -> TestResult {
    with_responses(async |connected| {
        prepare(&connected).await?;
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        let mut foreground = host();
        foreground.device.notifications_permitted = true;
        connected.runtime.update_host(foreground).await?;

        let status = timeout(
            Duration::from_secs(6),
            connected
                .runtime
                .subscribe()
                .wait_for(|s| s.last_error == Some(RoamieError::AuthenticationExpired.into())),
        )
        .await??;
        let env = status.environment.ok_or("missing environment")?;
        assert_eq!(env.authentication, AuthenticationState::Expired);
        assert_eq!(env.data, ConnectionState::Disconnected);
        assert!(connected.runtime.launch_pairing().await?.is_none());
        let blocked = connected
            .runtime
            .pairings()
            .await?
            .pop()
            .ok_or("missing pairing")?;
        assert_eq!(blocked.blocked_outbox_count(), Some(0));
        assert!(connected.vault.unlocked()?.is_empty());
        Ok(())
    })
    .await
}
