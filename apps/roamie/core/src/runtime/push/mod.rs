// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The native host owns platform authorization and SDK callbacks. Rust owns
//! installation, lease, receipt and route identity across foreground sessions.

mod broker;
mod enrollment;
mod entry;
mod installation;
mod visibility;

use super::now_ms;
use super::{RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle};
use crate::{
    contract::push::{PushDirectory, PushRegistrationState, PushSnapshot},
    storage::Pairing,
};
use broker::Broker;
use installation::{Installation, snapshot};
use om_ext_push::contract::{Preferences, RegistrationState, Update};
use tokio::sync::{Mutex, MutexGuard, Notify};

pub use enrollment::PushEnrollment;
pub(super) use enrollment::Retirement;
pub use entry::recognizes_notification;
pub(super) use visibility::observe_visibility;

/// Registration and preference writes serialize with rotation, removal and
/// one-time receipt consumption. Chat and audio never acquire this lock.
#[derive(Default)]
pub(super) struct Coordination {
    changes: Mutex<()>,
    visibility: Mutex<visibility::Visibility>,
    interrupt_renewal: Notify,
    pub(super) refresh: Notify,
}

impl Coordination {
    pub(super) async fn begin_change(&self) -> MutexGuard<'_, ()> {
        // Queue the change before interrupting. Otherwise another thread can
        // start renewal between the broadcast and the first poll of lock().
        let mut change = std::pin::pin!(self.changes.lock());
        std::future::poll_fn(|cx| {
            let result = change.as_mut().poll(cx);
            if result.is_pending() {
                self.interrupt_renewal.notify_waiters();
            }
            result
        })
        .await
    }
}

impl RoamieRuntime {
    async fn save_push(&self, pairing: &Pairing, device: &Installation) -> RuntimeResult<()> {
        let pairing = pairing.clone();
        let device = device.clone();
        self.call(move |worker| device.write(&mut worker.resources, &pairing))
            .await?;
        self.notifications.refresh.notify_one();
        Ok(())
    }
}

impl SessionHandle {
    async fn push_installation(&self) -> RuntimeResult<(Pairing, Option<Installation>)> {
        self.call(|session, resources| {
            Ok((
                session.pairing.clone(),
                Installation::read(resources, &session.pairing)?,
            ))
        })
        .await
    }

    // Read both fields from the same vault revision. The broker stays in Rust.
    async fn local_push_status(&self) -> RuntimeResult<(PushSnapshot, Option<Broker>)> {
        self.call(|session, resources| {
            let pairing = &session.pairing;
            let device = Installation::read(resources, pairing)?;
            let permitted = resources.host.device.notifications_permitted;
            let view = snapshot(pairing, device.as_ref(), permitted, now_ms()?);
            Ok((view, device.map(|installation| installation.broker)))
        })
        .await
    }

    /// Local status stays readable during an outage so opt-out remains possible.
    pub async fn push_snapshot(&self) -> RuntimeResult<PushSnapshot> {
        let (device, _) = self.local_push_status().await?;
        Ok(device)
    }

    pub async fn push_directory(
        &self,
        trusted_origins: Vec<String>,
    ) -> RuntimeResult<PushDirectory> {
        let services = self
            .control(
                move |client| async move { broker::directory(&client, &trusted_origins).await },
            )
            .await?;
        let (mut device, registered) = self.local_push_status().await?;
        if let Some(broker) = registered
            && !services
                .iter()
                .any(|(owner, instance)| broker.matches(owner, instance))
        {
            device.registration = PushRegistrationState::ServiceChanged;
            device.verification_retry_at_ms = None;
        }
        let instances = services.into_iter().map(|(_, instance)| instance).collect();
        Ok(PushDirectory { device, instances })
    }

    pub async fn update_push_preferences(&self, preferences: Preferences) -> RuntimeResult<()> {
        let _change = self.runtime.notifications.begin_change().await;
        let (pairing, device) = self.push_installation().await?;
        let mut device = device.ok_or(RuntimeError::Refused)?;
        let route = device.active.as_ref().ok_or(RuntimeError::Refused)?;
        let request = Update {
            proof: device.proof(route),
            preferences: preferences.clone(),
        };
        let broker = device.broker.clone();
        let response = self
            .control(move |client| async move {
                Ok(broker.connect(&client).await?.update(&request).await?)
            })
            .await?;
        if response.id != route.grant.registration || response.state != RegistrationState::Active {
            return Err(RuntimeError::Protocol);
        }
        device.preferences = preferences;
        self.runtime.save_push(&pairing, &device).await
    }
}
