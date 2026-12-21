// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Interrupted and retired broker routes cannot take local controls hostage.

use super::{
    faults::{Connected, Reply, with_responses},
    host,
};
use crate::harness::TestResult;
use gateway::protocol::PATH_CONTROL;
use o_machine_roamie_core::contract::push::PushRegistrationState;
use serde_json::json;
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
        let result = timeout(Duration::from_secs(2), connected.session.disable_push()).await;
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
        timeout(Duration::from_secs(3), stalled.arrived).await??;
        let result = timeout(Duration::from_secs(2), connected.session.disable_push()).await;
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
            timeout(Duration::from_secs(2),async {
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
