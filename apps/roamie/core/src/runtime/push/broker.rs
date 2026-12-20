// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bind a service to its namespace, owner and relay. A replacement service
//! cannot silently inherit a different instance's device or grant.

use super::{
    RuntimeError, RuntimeResult,
    installation::{Installation, Route},
};
use crate::{
    contract::push::PushInstance,
    runtime::{extension::instances, machine::control_expiration},
    storage::Pairing,
};
use om_ext_push::{
    client::PushClient,
    contract::{ACTIONS, INTERFACE, Register, RegistrationState},
    relay::parse_origin,
};
use proto::SourceId;
use sdk::OMachineClient;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Broker {
    pub namespace: String,
    pub owner: SourceId,
    pub origin: String,
}

pub(super) async fn directory(
    client: &OMachineClient,
    trusted_origins: &[String],
) -> RuntimeResult<Vec<(SourceId, PushInstance)>> {
    let mut views = Vec::new();
    for service in instances(client, INTERFACE, ACTIONS).await? {
        let Some(owner) = service.owner else {
            continue;
        };
        let status = PushClient::new(client, &service.namespace)?
            .status()
            .await?;
        let configured = status.relay_origin.is_some();
        let trusted_origin = status
            .relay_origin
            .filter(|value| trusted(value, trusted_origins));
        views.push((
            owner,
            PushInstance {
                namespace: service.namespace,
                trusted_origin,
                configured,
            },
        ));
    }
    Ok(views)
}

pub(super) fn trusted(origin: &str, trusted_origins: &[String]) -> bool {
    parse_origin(origin).as_deref() == Some(origin)
        && trusted_origins.iter().any(|allowed| allowed == origin)
}

impl Broker {
    pub(super) fn matches(&self, owner: &SourceId, instance: &PushInstance) -> bool {
        self.owner == *owner
            && self.namespace == instance.namespace
            && instance.trusted_origin.as_ref() == Some(&self.origin)
    }

    pub(super) async fn select(
        client: &OMachineClient,
        namespace: &str,
        trusted_origins: &[String],
    ) -> RuntimeResult<Self> {
        let owner = owner(client, namespace).await?;
        let status = PushClient::new(client, namespace)?.status().await?;
        let origin = status
            .relay_origin
            .filter(|value| trusted(value, trusted_origins))
            .ok_or(RuntimeError::PermissionDenied)?;
        Ok(Self {
            namespace: namespace.to_owned(),
            owner,
            origin,
        })
    }

    pub(super) async fn connect<'a>(
        &'a self,
        client: &'a OMachineClient,
    ) -> RuntimeResult<PushClient<'a>> {
        if owner(client, &self.namespace).await? != self.owner {
            return Err(RuntimeError::PermissionDenied);
        }
        Ok(PushClient::new(client, &self.namespace)?)
    }
}

async fn owner(client: &OMachineClient, namespace: &str) -> RuntimeResult<SourceId> {
    instances(client, INTERFACE, ACTIONS)
        .await?
        .into_iter()
        .find(|service| service.namespace == namespace)
        .and_then(|service| service.owner)
        .ok_or(RuntimeError::Refused)
}

impl Installation {
    pub(super) async fn register(
        &self,
        client: &OMachineClient,
        pairing: &Pairing,
        route: &Route,
        foreground: bool,
    ) -> RuntimeResult<i64> {
        let token_expiry = control_expiration(client, pairing.profile()).await?;
        let expires_at_ms = route
            .confirmed_until
            .ok_or(RuntimeError::Refused)?
            .min(token_expiry.unwrap_or(i64::MAX));
        let request = Register {
            installation: self.secret.clone(),
            grant: route.grant.clone(),
            hint_key: route.hint_key.clone(),
            previous: self
                .active
                .as_ref()
                .map(|previous| previous.grant.registration),
            preferences: self.preferences.clone(),
            relay_origin: self.broker.origin.clone(),
            expires_at_ms,
            foreground,
        };
        let response = self
            .broker
            .connect(client)
            .await?
            .register(&request)
            .await?;
        if response.id != route.grant.registration
            || response.state != RegistrationState::Active
            || response.expires_at_ms > expires_at_ms
        {
            return Err(RuntimeError::Protocol);
        }
        Ok(response.expires_at_ms)
    }
}
