// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One foreground phone, one active pairing and at most one outstanding watch.
//! No native permission query or sample until an official service is present.
use super::{
    MobilePlatform, RoamieRuntime, RuntimeError, RuntimeResult, RuntimeStatus, SessionHandle,
    control::RequestClass, now_ms,
};
use crate::contract::{lifecycle::ApplicationState, machine::SessionId};
use om_ext_location::contract::{
    self, Assignment, Fix, Outcome, Permission, Platform, Resolution, Watch,
};
use sdk::OMachineClient;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

const REFRESH_INTERVAL: Duration = Duration::from_mins(2);
const SENSOR_TIMEOUT: Duration = Duration::from_secs(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationPurpose {
    /// Inspect foreground access without starting a sensor or prompting.
    Permission,
    /// A low-cost reading only when already authorized.
    Coarse,
    /// The sole operation allowed to request system permission.
    Current,
}

pub struct LocationReading {
    pub permission: Permission,
    pub fix: Option<Fix>,
}

pub trait LocationSensor: Send + Sync {
    /// Return None when the phone is no longer visible or unlocked.
    fn observe(
        &self,
        purpose: LocationPurpose,
    ) -> impl Future<Output = Option<LocationReading>> + Send;
}

fn connected(status: &RuntimeStatus) -> Option<&SessionId> {
    let env = status.environment?;
    // A system permission sheet can briefly make the application inactive.
    // Native hosts guard focus at sampling and again before returning a fix.
    if env.application == ApplicationState::Background
        || !env.planes.control
        || env.require_delivery_connection().is_err()
    {
        return None;
    }
    Some(&status.version.as_ref()?.session_id)
}

impl RoamieRuntime {
    /// The native runtime owner cancels this task on teardown. The inner wait
    /// also ends on transport loss, backgrounding or a new session generation.
    pub async fn serve_location(
        &self,
        platform: MobilePlatform,
        sensor: impl LocationSensor,
    ) -> RuntimeResult<()> {
        let platform = match platform {
            MobilePlatform::Ios => Platform::Ios,
            MobilePlatform::Android => Platform::Android,
        };
        let mut status = self.subscribe();
        loop {
            let ready = status
                .wait_for(|s| {
                    connected(s).is_some()
                        && s.environment
                            .is_some_and(|e| e.application == ApplicationState::Foreground)
                })
                .await?;
            let Some(id) = connected(&ready) else {
                continue;
            };
            let session = SessionHandle {
                runtime: self.clone(),
                id: id.clone(),
            };
            tokio::select! {
                biased;
                changed = status.wait_for(|s| connected(s) != Some(id)) => { changed?; }
                () = session.watch_location(platform, &sensor) => {}
            }
        }
    }
}

/// Only the installed package may receive observations. Check its connection
/// epoch again after a long poll or native permission dialog.
#[derive(PartialEq, Eq)]
struct Provider {
    owner: proto::ExtensionId,
    epoch: u64,
}

impl Provider {
    async fn connected(client: &OMachineClient) -> RuntimeResult<Self> {
        let entries = client
            .extensions()
            .list_filtered(Some(contract::INTERFACE), Some(true))
            .await?;
        let mut matches = entries.into_iter().filter(|entry| {
            entry.connected
                && entry.is_supervised()
                && entry.package.as_ref().map(proto::PackageId::as_str) == Some(contract::PACKAGE)
                && entry
                    .control_namespaces
                    .iter()
                    .any(|ns| ns == entry.id.as_str())
        });
        let entry = matches.next().ok_or(RuntimeError::Refused)?;
        if matches.next().is_some() {
            return Err(RuntimeError::Refused);
        }
        Ok(Self {
            owner: entry.id,
            epoch: entry.epoch.ok_or(RuntimeError::Refused)?,
        })
    }

    async fn discover(client: &OMachineClient) -> RuntimeResult<Self> {
        let provider = Self::connected(client).await?;
        let namespace = provider.owner.as_str();
        let services = client
            .runtime()
            .controls_filtered(proto::ControlListScope::Extensions, Some(namespace))
            .await?;
        let contract = proto::InterfaceContract::parse(contract::INTERFACE)
            .map_err(|_| RuntimeError::InvalidConfiguration)?;
        if !services.iter().any(|service| {
            service.namespace == namespace
                && service.owner.as_ref() == Some(&provider.owner.source_id())
                && service
                    .interface
                    .as_ref()
                    .is_some_and(|actual| actual.satisfies(&contract))
                && contract::ACTIONS
                    .iter()
                    .all(|name| service.actions.iter().any(|action| action.name == *name))
        }) {
            return Err(RuntimeError::Refused);
        }
        Ok(provider)
    }

    async fn require_current(&self, client: &OMachineClient) -> RuntimeResult<()> {
        if *self != Self::connected(client).await? {
            return Err(RuntimeError::Interrupted);
        }
        Ok(())
    }

    async fn send(
        &self,
        client: &OMachineClient,
        action: &str,
        value: impl serde::Serialize,
    ) -> RuntimeResult<proto::Value> {
        let payload = serde_json::to_value(value).map_err(|_| RuntimeError::Protocol)?;
        let result = client
            .control(format!("{}.{action}", self.owner), payload)
            .await?;
        if !result.ok {
            // A reload interrupts an established watch. Rediscover promptly
            // without replaying the request. Only discovery can rule out a provider.
            return Err(RuntimeError::Interrupted);
        }
        Ok(result.payload)
    }
}

struct Phone<'a, S> {
    installation: String,
    platform: Platform,
    sensor: &'a S,
    refreshed: Option<Instant>,
}

impl SessionHandle {
    async fn watch_location(&self, platform: Platform, sensor: &impl LocationSensor) {
        // Keep the pairing's random local ID private. Scope the derived ID
        // to this service. Removal and re-pairing rotate it automatically.
        let Ok(instance) = self.pairing_instance_id().await else {
            return;
        };
        let digest = Sha256::new()
            .chain_update(b"roamie/location/v1\0")
            .chain_update(instance)
            .finalize();
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&digest[..16]);
        let mut phone = Phone {
            installation: format!("{:032x}", u128::from_be_bytes(bytes)),
            platform,
            sensor,
            refreshed: None,
        };
        loop {
            if let Err(error) = self
                .control_for(RequestClass::Location, |client| phone.poll(self, client))
                .await
            {
                let delay = if error == RuntimeError::Refused {
                    60
                } else {
                    3
                };
                sleep(Duration::from_secs(delay)).await;
            }
        }
    }
}

impl<S: LocationSensor> Phone<'_, S> {
    async fn poll(
        &mut self,
        session: &SessionHandle,
        client: std::sync::Arc<OMachineClient>,
    ) -> RuntimeResult<()> {
        let provider = Provider::discover(&client).await?;
        let due = self
            .refreshed
            .is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL);
        let refresh = due
            && session
                .call(|s, _| Ok(std::mem::take(&mut s.location_refresh)))
                .await?;
        let purpose = if self.refreshed.is_none() || refresh {
            LocationPurpose::Coarse
        } else {
            LocationPurpose::Permission
        };
        let reading = self.read(purpose).await?;
        let mut watch = Watch {
            installation: self.installation.clone(),
            platform: self.platform,
            permission: reading.permission,
            coarse: None,
        };
        if purpose == LocationPurpose::Coarse && reading.permission.can_sample() {
            self.refreshed = Some(Instant::now());
            if let Some(coarse) = reading.fix.and_then(Fix::coarse) {
                provider.require_current(&client).await?;
                watch.permission = self.read(LocationPurpose::Permission).await?.permission;
                if watch.permission.can_sample() {
                    watch.coarse = Some(coarse);
                }
            }
        }
        let advertised = watch.permission;
        let response = provider.send(&client, contract::WATCH, watch).await?;
        let task: Assignment =
            serde_json::from_value(response).map_err(|_| RuntimeError::Protocol)?;
        if let Some(request) = task.request {
            if !contract::valid_id(&request) || advertised == Permission::Denied {
                return Err(RuntimeError::Protocol);
            }
            timeout(
                contract::FIX_TIMEOUT.saturating_sub(Duration::from_secs(1)),
                self.answer(&provider, &client, request, advertised),
            )
            .await
            .map_err(|_| RuntimeError::TimedOut)??;
            self.refreshed = Some(Instant::now());
        }
        Ok(())
    }

    async fn read(&self, purpose: LocationPurpose) -> RuntimeResult<LocationReading> {
        let reading = match timeout(Duration::from_secs(3), self.sensor.observe(purpose)).await {
            Ok(sample) => sample,
            // A cold sensor must not keep an authorized phone out of discovery.
            Err(_) if purpose == LocationPurpose::Coarse => timeout(
                Duration::from_secs(1),
                self.sensor.observe(LocationPurpose::Permission),
            )
            .await
            .map_err(|_| RuntimeError::TimedOut)?,
            Err(_) => return Err(RuntimeError::TimedOut),
        };
        reading.ok_or(RuntimeError::Interrupted)
    }

    async fn answer(
        &self,
        provider: &Provider,
        client: &OMachineClient,
        request: String,
        advertised: Permission,
    ) -> RuntimeResult<()> {
        provider.require_current(client).await?;
        let started = now_ms()?;
        let result = timeout(
            SENSOR_TIMEOUT,
            self.sensor.observe(LocationPurpose::Current),
        )
        .await;
        provider.require_current(client).await?;
        let permission = self.read(LocationPurpose::Permission).await?.permission;
        let outcome = match result {
            Ok(None) => return Err(RuntimeError::Interrupted),
            Err(_) => Outcome::Unavailable,
            Ok(Some(reading)) => reading.outcome(advertised, permission, started),
        };
        let result = Resolution {
            installation: self.installation.clone(),
            request,
            outcome,
        };
        provider.send(client, contract::RESOLVE, result).await?;
        Ok(())
    }
}

impl LocationReading {
    fn outcome(self, advertised: Permission, current: Permission, started: i64) -> Outcome {
        if self.permission == Permission::Denied || current == Permission::Denied {
            return Outcome::Denied;
        }
        let Some(fix) = self
            .fix
            .filter(|f| f.valid() && f.observed_at_ms >= started)
        else {
            return Outcome::Unavailable;
        };
        if !current.can_sample() || !self.permission.can_sample() {
            return Outcome::Unavailable;
        }
        if [advertised, self.permission, current].contains(&Permission::Approximate) {
            return fix
                .coarse()
                .map_or(Outcome::Unavailable, Outcome::Approximate);
        }
        Outcome::Precise(fix)
    }
}
