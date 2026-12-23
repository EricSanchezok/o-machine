// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One versioned vault record per pairing. Keep the proven route active while
//! another platform address is waiting for its own challenge.

use super::{Broker, RuntimeError, RuntimeResult};
use crate::{
    contract::push::{PushRegistrationState, PushSnapshot},
    runtime::worker::Resources,
    storage::{CredentialKind, Pairing, SecretBytes, VaultError},
};
use om_ext_push::{
    contract::{Preferences, Proof},
    crypto::{OpaqueId, Secret},
    relay::{Address, CHALLENGE_LIFETIME_MS, Grant, Language, Provider, RevokeRequest},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installation {
    version: u8,
    pub broker: Broker,
    pub secret: Secret,
    pub preferences: Preferences,
    pub active: Option<Route>,
    pub pending: Option<Route>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    pub grant: Grant,
    pub administrator: Secret,
    pub hint_key: Secret,
    pub provider: Provider,
    pub language: Language,
    address_fingerprint: [u8; 32],
    pub challenge_until: i64,
    pub confirmed_until: Option<i64>,
    pub registered_until: Option<i64>,
    pub renew_after: Option<i64>,
}

impl Route {
    pub(super) fn new(
        address: &Address,
        language: Language,
        challenge_until: i64,
    ) -> RuntimeResult<Self> {
        Ok(Self {
            grant: Grant {
                registration: OpaqueId::random(),
                sender: Secret::generate(),
            },
            administrator: Secret::generate(),
            hint_key: Secret::generate(),
            provider: address.provider,
            language,
            address_fingerprint: fingerprint(address)?,
            challenge_until,
            confirmed_until: None,
            registered_until: None,
            renew_after: None,
        })
    }

    pub(super) fn matches(&self, address: &Address, language: Language) -> RuntimeResult<bool> {
        Ok(self.language == language && self.address_fingerprint == fingerprint(address)?)
    }

    pub(super) fn verification_retry_at_ms(&self) -> i64 {
        const RESEND_DELAY_MS: i64 = 45_000;
        const _: () = assert!(RESEND_DELAY_MS < CHALLENGE_LIFETIME_MS);
        self.challenge_until
            .saturating_sub(CHALLENGE_LIFETIME_MS - RESEND_DELAY_MS)
    }

    pub(super) fn pending_at(&self, now: i64) -> bool {
        self.confirmed_until.unwrap_or(self.challenge_until) > now
    }

    pub(super) fn revoke_request(&self) -> RevokeRequest {
        RevokeRequest {
            registration: self.grant.registration,
            administrator: self.administrator.clone(),
        }
    }
}

fn fingerprint(address: &Address) -> RuntimeResult<[u8; 32]> {
    let encoded = Zeroizing::new(serde_json::to_vec(address).map_err(|_| RuntimeError::Protocol)?);
    Ok(Sha256::digest(&*encoded).into())
}

impl Installation {
    pub(super) fn new(broker: Broker) -> Self {
        Self {
            version: 1,
            broker,
            secret: Secret::generate(),
            preferences: Preferences::default(),
            active: None,
            pending: None,
        }
    }

    pub(super) fn proof(&self, route: &Route) -> Proof {
        Proof {
            registration: route.grant.registration,
            installation: self.secret.clone(),
        }
    }

    pub(super) fn read(resources: &Resources, pairing: &Pairing) -> RuntimeResult<Option<Self>> {
        let Some(bytes) = resources.store.read_credential(
            pairing,
            CredentialKind::PushPrivateKey,
            resources.vault.as_ref(),
        )?
        else {
            return Ok(None);
        };
        Self::decode(&bytes).map(Some)
    }

    pub(super) fn decode(bytes: &SecretBytes) -> RuntimeResult<Self> {
        let value: Self =
            serde_json::from_slice(bytes.expose()).map_err(|_| VaultError::InvalidCredential)?;
        if value.version != 1 || (value.active.is_none() && value.pending.is_none()) {
            return Err(VaultError::InvalidCredential.into());
        }
        Ok(value)
    }

    pub(super) fn write(&self, resources: &mut Resources, pairing: &Pairing) -> RuntimeResult<()> {
        if self.active.is_none() && self.pending.is_none() {
            return Self::erase(resources, pairing);
        }
        let encoded =
            SecretBytes::new(serde_json::to_vec(self).map_err(|_| RuntimeError::Protocol)?)?;
        resources.store.set_credential(
            pairing,
            CredentialKind::PushPrivateKey,
            Some(&encoded),
            resources.vault.as_ref(),
        )?;
        Ok(())
    }

    pub(super) fn erase(resources: &mut Resources, pairing: &Pairing) -> RuntimeResult<()> {
        resources.store.set_credential(
            pairing,
            CredentialKind::PushPrivateKey,
            None,
            resources.vault.as_ref(),
        )?;
        Ok(())
    }
}

pub(super) fn snapshot(
    pairing: &Pairing,
    installation: Option<&Installation>,
    permitted: bool,
    now: i64,
) -> PushSnapshot {
    let active = installation.and_then(|device| device.active.as_ref());
    let pending = installation
        .and_then(|device| device.pending.as_ref())
        .filter(|route| route.pending_at(now));
    let expires = active.and_then(|route| route.registered_until);
    let registration = if !pairing.profile().planes.control {
        PushRegistrationState::Unavailable
    } else if !permitted {
        PushRegistrationState::PermissionRequired
    } else if pending.is_some_and(|route| route.confirmed_until.is_some()) {
        PushRegistrationState::RenewalRequired
    } else if pending.is_some() {
        PushRegistrationState::Registering
    } else if expires.is_some_and(|until| until > now) {
        PushRegistrationState::Registered
    } else if installation.is_some() {
        PushRegistrationState::RenewalRequired
    } else {
        PushRegistrationState::Unregistered
    };
    PushSnapshot {
        channel: pairing.channel().clone(),
        registration,
        namespace: installation.map(|device| device.broker.namespace.clone()),
        provider: pending
            .or(active)
            .or_else(|| installation.and_then(|device| device.pending.as_ref()))
            .map(|route| route.provider),
        preferences: installation
            .map(|device| device.preferences.clone())
            .unwrap_or_default(),
        expires_at_ms: expires,
        verification_retry_at_ms: if registration == PushRegistrationState::Registering {
            pending.map(Route::verification_retry_at_ms)
        } else {
            None
        },
    }
}
