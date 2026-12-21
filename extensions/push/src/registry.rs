// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A single supervised instance owns a small installation set. Serialize short
//! scoped OMS mutations here. Provider I/O always runs outside this lock.

use crate::{
    contract::{Proof, Register, RegistrationState},
    crypto::{Fingerprint, OpaqueId},
    state::{Credentials, Device},
};
use proto::SourceId;
use sdk::{ExtensionHandlerError, OMachineClient};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

const MAX_INSTALLATIONS: usize = 64;
const PREFIX: &str = "devices.v1.";
const SECRET_PREFIX: &str = "route.v1.";
type Result<T> = std::result::Result<T, ExtensionHandlerError>;

pub(crate) struct Registry {
    client: OMachineClient,
    devices: BTreeMap<String, Device>,
    pub(crate) generation: u64,
}

impl Registry {
    pub(crate) async fn load(client: OMachineClient, now: i64) -> Result<Self> {
        let entries = client
            .state()
            .scan_all(PREFIX)
            .await
            .map_err(|_| storage_error())?;
        let mut registry = Self {
            client,
            devices: BTreeMap::new(),
            generation: 0,
        };
        for entry in entries {
            let device: Device =
                serde_json::from_value(entry.value).map_err(|_| storage_error())?;
            if entry.key != device_key(device.installation) {
                return Err(storage_error());
            }
            registry.devices.insert(entry.key, device);
        }
        registry.prune(now).await?;
        // Reap any credentials left between a vault write and a KV transaction.
        for key in registry
            .client
            .secrets()
            .list_keys(None)
            .await
            .map_err(|_| storage_error())?
        {
            if key.starts_with(SECRET_PREFIX)
                && !registry
                    .all()
                    .any(|device| secret_key(device.registration) == key)
            {
                registry
                    .client
                    .secrets()
                    .delete(None, &key)
                    .await
                    .map_err(|_| storage_error())?;
            }
        }
        Ok(registry)
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &Device> {
        self.devices.values()
    }

    pub(crate) fn find(&self, registration: OpaqueId) -> Option<&Device> {
        self.all()
            .find(|device| device.registration == registration)
    }

    pub(crate) fn owned(&self, source: &SourceId, proof: &Proof) -> Result<Device> {
        self.devices
            .get(&device_key(proof.installation.fingerprint()))
            .filter(|device| device.owns(source, proof))
            .cloned()
            .ok_or_else(unauthorized)
    }

    pub(crate) fn suspend(&mut self, source: Option<&SourceId>) {
        self.generation = self.generation.wrapping_add(1);
        for device in self.devices.values_mut() {
            if source.is_none_or(|id| id == &device.source) {
                device.suspend();
            }
        }
    }

    pub(crate) fn suspend_outside(&mut self, origin: Option<&str>) {
        for device in self.devices.values_mut() {
            if Some(device.origin.as_str()) != origin {
                device.suspend();
            }
        }
    }

    pub(crate) async fn install(
        &mut self,
        mut device: Device,
        request: &Register,
        now: i64,
    ) -> Result<Device> {
        self.prune(now).await?;
        let key = device_key(device.installation);
        let previous = self.devices.get(&key);
        if let Some(old) = previous {
            if old.source != device.source
                || (old.registration != device.registration
                    && Some(old.registration) != request.previous)
            {
                return Err(unauthorized());
            }
            device.renew_from(old, now);
        } else if self.devices.len() >= MAX_INSTALLATIONS {
            return Err(ExtensionHandlerError::new(
                "capacity",
                "Push registration limit reached",
            ));
        }
        let replaced = previous
            .map(|d| d.registration)
            .filter(|id| *id != device.registration);
        if let Some(existing) = self.find(device.registration) {
            if existing.installation != device.installation
                || existing.origin != device.origin
                || existing.state(now) == RegistrationState::InvalidAddress
            {
                return Err(unauthorized());
            }
            self.check_credentials(request).await?;
            self.save(device.clone()).await?;
        } else {
            self.install_route(&device, request).await?;
        }
        if let Some(old) = replaced {
            self.retire_secret(old).await?;
        }
        Ok(device)
    }

    async fn check_credentials(&self, request: &Register) -> Result<()> {
        let old = self.credentials(request.grant.registration).await?;
        if !request
            .grant
            .sender
            .matches(&old.grant.sender.fingerprint())
            || !request.hint_key.matches(&old.hint_key.fingerprint())
        {
            return Err(unauthorized());
        }
        Ok(())
    }

    async fn install_route(&mut self, device: &Device, request: &Register) -> Result<()> {
        let credentials = Credentials {
            grant: request.grant.clone(),
            hint_key: request.hint_key.clone(),
        };
        let data =
            Zeroizing::new(serde_json::to_string(&credentials).map_err(|_| storage_error())?);
        let key = secret_key(device.registration);
        let inserted = self
            .client
            .secrets()
            .compare_and_set(None, &key, None, Some(&data))
            .await
            .map_err(|_| storage_error())?;
        if !inserted {
            // A previous vault or state write may have lost its acknowledgment.
            // Only the same verified route can finish a partial installation.
            self.check_credentials(request).await?;
            let stored = self
                .client
                .state()
                .scan_all(PREFIX)
                .await
                .map_err(|_| storage_error())?;
            for entry in stored {
                let owner: Device =
                    serde_json::from_value(entry.value).map_err(|_| storage_error())?;
                if owner.registration == device.registration
                    && (owner.source != device.source
                        || owner.installation != device.installation
                        || owner.origin != device.origin
                        || entry.key != device_key(device.installation))
                {
                    return Err(unauthorized());
                }
            }
        }
        if let Err(error) = self.save(device.clone()).await {
            // Never tear down a committed route on an ambiguous state write.
            // Cleanup is conditional on both a successful read and this exact
            // secret. A failed read leaves the next verified retry in charge.
            let stored = self
                .client
                .state()
                .get(&device_key(device.installation))
                .await
                .map_err(|_| storage_error())?
                .map(serde_json::from_value::<Device>)
                .transpose()
                .map_err(|_| storage_error())?;
            if inserted && stored.is_none_or(|row| row.registration != device.registration) {
                self.client
                    .secrets()
                    .compare_and_set(None, &key, Some(&data), None)
                    .await
                    .map_err(|_| storage_error())?;
            }
            return Err(error);
        }
        Ok(())
    }

    pub(crate) async fn credentials(&self, id: OpaqueId) -> Result<Credentials> {
        let data = self
            .client
            .secrets()
            .get(None, &secret_key(id))
            .await
            .map_err(|_| storage_error())?
            .ok_or_else(storage_error)?;
        let credentials: Credentials =
            serde_json::from_str(&Zeroizing::new(data)).map_err(|_| storage_error())?;
        if credentials.grant.registration != id {
            return Err(storage_error());
        }
        Ok(credentials)
    }

    pub(crate) async fn save(&mut self, device: Device) -> Result<()> {
        let key = device_key(device.installation);
        let value = serde_json::to_value(&device).map_err(|_| storage_error())?;
        let result = self.client.state().set(&key, value).await;
        if result.is_err() {
            // An ambiguous write cannot leave the old address authorized in RAM.
            self.suspend(Some(&device.source));
            return Err(storage_error());
        }
        self.devices.insert(key, device);
        Ok(())
    }

    pub(crate) async fn remove(&mut self, device: &Device) -> Result<()> {
        let key = device_key(device.installation);
        let current = self
            .devices
            .get_mut(&key)
            .filter(|current| current.registration == device.registration)
            .ok_or_else(unauthorized)?;
        // Stop delivery immediately. Keep the proof matchable until both
        // idempotent deletes succeed, even if either acknowledgement is lost.
        current.suspend();
        self.generation = self.generation.wrapping_add(1);
        self.client
            .state()
            .delete(&key)
            .await
            .map_err(|_| storage_error())?;
        self.retire_secret(device.registration).await?;
        self.devices.remove(&key);
        Ok(())
    }

    async fn prune(&mut self, now: i64) -> Result<()> {
        let expired: Vec<_> = self
            .all()
            .filter(|device| device.state(now) == RegistrationState::Expired)
            .cloned()
            .collect();
        for device in expired {
            self.remove(&device).await?;
        }
        Ok(())
    }

    async fn retire_secret(&self, id: OpaqueId) -> Result<()> {
        self.client
            .secrets()
            .delete(None, &secret_key(id))
            .await
            .map_err(|_| storage_error())?;
        Ok(())
    }
}

fn device_key(installation: Fingerprint) -> String {
    format!("{PREFIX}{}", installation.encoded())
}
fn secret_key(registration: OpaqueId) -> String {
    format!("{SECRET_PREFIX}{}", registration.encoded())
}

pub(crate) fn storage_error() -> ExtensionHandlerError {
    ExtensionHandlerError::unavailable("Push state is unavailable")
}

pub(crate) fn unauthorized() -> ExtensionHandlerError {
    ExtensionHandlerError::unauthorized("Registration is unavailable")
}
