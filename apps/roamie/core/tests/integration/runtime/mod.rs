// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Test through the host handle, using a real SDK, device files and an isolated gateway.

use super::harness::{DeviceVault, TestResult, online};
use o_machine_roamie_core::{
    contract::{connection::SynchronizationState, events::SessionSnapshot, machine::SessionId},
    layout::RoamieLayout,
    runtime::{HostState, MobilePlatform, RoamieRuntime, RuntimeConfig},
    storage::Pairing,
};
use sdk::{ClientConfig, CreatePairingRequest, OMachineClient};
use std::{sync::Arc, time::Duration};

pub(super) fn host() -> HostState {
    let environment = online();
    HostState {
        application: environment.application,
        network: environment.network,
        device: environment.device,
    }
}

pub(super) fn operator(client: &OMachineClient, session: &SessionId) -> TestResult<OMachineClient> {
    let mut config = ClientConfig::new(client.active_endpoint(), "roamie-operator-fixture");
    config.expected_machine_id = Some(session.channel.machine_id.clone());
    Ok(OMachineClient::new(config)?)
}

pub(super) async fn open(
    directories: &RoamieLayout,
    vault: Arc<DeviceVault>,
    initial: HostState,
) -> TestResult<RoamieRuntime> {
    Ok(RoamieRuntime::open(
        directories.clone(),
        vault,
        initial,
        RuntimeConfig {
            sync_page_size: 1,
            history_window: 3,
            ..RuntimeConfig::default()
        },
        |_| {},
    )
    .await?)
}

pub(super) async fn enroll(
    runtime: &RoamieRuntime,
    admin: &OMachineClient,
    request: CreatePairingRequest,
) -> TestResult<Pairing> {
    let ticket = admin.pairing().create(&request).await?;
    Ok(runtime.pair(&ticket.uri, MobilePlatform::Ios, None).await?)
}

pub(super) async fn wait_until(
    runtime: &RoamieRuntime,
    condition: impl Fn(&SessionSnapshot) -> bool,
) -> TestResult<SessionSnapshot> {
    let mut changes = runtime.subscribe();
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            changes.latest();
            if let Some(active) = runtime.current_session()
                && let Ok(snapshot) = active.snapshot().await
                && snapshot.chat.history.synchronization == SynchronizationState::Current
                && condition(&snapshot)
            {
                return Ok(snapshot);
            }
            changes.changed().await?;
        }
    })
    .await;
    result
        .unwrap_or_else(|_| Err(format!("session did not converge: {:?}", runtime.status()).into()))
}
mod activation;
mod answers;
mod authentication;
mod bot_recovery;
mod bots;
mod capacity;
mod channels;
mod delivery;
mod faults;
mod location;
mod media;
mod media_links;
mod photo_previews;
mod progress;
mod push_visibility;
mod recovery;
mod resilience;
mod revocation;
mod services;
mod speech;
mod uploads;
mod voice;
