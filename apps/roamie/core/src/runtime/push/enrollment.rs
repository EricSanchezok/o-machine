// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Save challenge material before publishing the platform address. A failed
//! rotation never destroys the last proven route. Retry a confirmed enrollment
//! after an ambiguous OMS response without sending another challenge.

use super::{
    Broker, Installation, RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle,
    installation::Route, now_ms,
};
use crate::{
    runtime::{control::RequestClass, machine, worker::Resources},
    storage::Pairing,
};
use om_ext_push::{
    client::EnrollmentClient,
    crypto::Secret,
    relay::{Address, CHALLENGE_LIFETIME_MS, ChallengeRequest, ConfirmRequest, Language, Outcome},
};
use sdk::OMachineClient;
use std::{sync::Arc, time::Duration};

/// This input is native-only. It has no Debug, serialization or UI command.
pub struct PushEnrollment {
    pub namespace: String,
    pub trusted_origins: Vec<String>,
    pub address: Address,
    pub language: Language,
}

impl SessionHandle {
    pub async fn enroll_push(&self, request: PushEnrollment) -> RuntimeResult<()> {
        let change = self.runtime.notifications.begin_change().await;
        let (pairing, stored) = self.push_installation().await?;
        self.call(|_, resources| {
            resources.host.require_online()?;
            if !resources.host.device.notifications_permitted {
                return Err(RuntimeError::PermissionDenied);
            }
            Ok(())
        })
        .await?;
        let PushEnrollment {
            namespace,
            trusted_origins,
            address,
            language,
        } = request;
        let broker = self
            .control(move |client| async move {
                Broker::select(&client, &namespace, &trusted_origins).await
            })
            .await?;
        let mut device = match stored {
            Some(device) if device.broker == broker => device,
            Some(_) => return Err(RuntimeError::PermissionDenied),
            None => Installation::new(broker),
        };
        let now = now_ms()?;
        if let Some(pending) = device.pending.as_ref()
            && pending.pending_at(now)
            && pending.matches(&address, language)?
        {
            if pending.confirmed_until.is_some() {
                let route = device.pending.take().ok_or(RuntimeError::Refused)?;
                let expiry = self.register_push(&pairing, &device, &route).await?;
                self.runtime
                    .finish_push_activation(&pairing, device, route, expiry)
                    .await?;
                drop(change);
                self.runtime.synchronize_visibility().await;
                return Ok(());
            }
            if now < pending.verification_retry_at_ms() {
                return Ok(());
            }
        }
        if device.pending.is_none()
            && let Some(mut active) = device.active.clone()
            && active.registered_until.is_some()
            && active.matches(&address, language)?
            && active
                .confirmed_until
                .is_some_and(|expiry| expiry > now.saturating_add(86_400_000))
        {
            let expiry = self.register_push(&pairing, &device, &active).await?;
            active.registered_until = Some(expiry);
            device.active = Some(active);
            self.runtime.save_push(&pairing, &device).await?;
            drop(change);
            self.runtime.synchronize_visibility().await;
            return Ok(());
        }
        let relay = EnrollmentClient::new(&device.broker.origin)?;
        let route = Route::new(
            &address,
            language,
            now.saturating_add(CHALLENGE_LIFETIME_MS),
        )?;
        let challenge = ChallengeRequest {
            registration: route.grant.registration,
            administrator: route.administrator.fingerprint(),
            sender: route.grant.sender.fingerprint(),
            address,
            language,
        };
        let superseded = device.pending.replace(route);
        self.runtime.save_push(&pairing, &device).await?;
        if let Some(previous) = superseded {
            let _ = relay.revoke(&previous.revoke_request()).await;
        }
        let outcome = relay.challenge(&challenge).await.outcome;
        match outcome {
            Outcome::Accepted => return Ok(()),
            // A reply may have been lost after submission. Preserve the pending
            // proof so a late push can complete enrollment without resending.
            Outcome::Unknown => return Err(RuntimeError::Interrupted),
            _ => {}
        }
        device.pending = None;
        self.runtime.save_push(&pairing, &device).await?;
        Err(match outcome {
            Outcome::Retryable => RuntimeError::AtCapacity,
            Outcome::Unavailable => RuntimeError::InvalidConfiguration,
            _ => RuntimeError::Refused,
        })
    }

    async fn register_push(
        &self,
        pairing: &Pairing,
        device: &Installation,
        route: &Route,
    ) -> RuntimeResult<i64> {
        let pairing = pairing.clone();
        let device = device.clone();
        let route = route.clone();
        self.control_with_admission(
            |_, link, resources| {
                if !resources.host.device.notifications_permitted {
                    return Err(RuntimeError::PermissionDenied);
                }
                link.requests.reserve(RequestClass::Interactive)
            },
            move |client, _| async move { device.register(&client, &pairing, &route, false).await },
        )
        .await
    }

    /// Erase locally even when the network is unavailable. The return value
    /// indicates whether the relay acknowledged every revoke request.
    pub async fn disable_push(&self) -> RuntimeResult<bool> {
        let _change = self.runtime.notifications.begin_change().await;
        let cleanup = self
            .call(|session, resources| {
                let cleanup = Retirement::prepare(resources, &session.pairing)?;
                Installation::erase(resources, &session.pairing)?;
                Ok(cleanup)
            })
            .await?;
        self.runtime.notifications.refresh.notify_one();
        Ok(match cleanup {
            Some(cleanup) => cleanup.revoke().await,
            None => true,
        })
    }
}

impl RoamieRuntime {
    pub(super) async fn confirm_push(
        &self,
        client: &OMachineClient,
        pairing: &Pairing,
        mut device: Installation,
        challenge: Secret,
    ) -> RuntimeResult<()> {
        let pending = device.pending.as_mut().ok_or(RuntimeError::Refused)?;
        if !pending.pending_at(now_ms()?) {
            return Err(RuntimeError::Refused);
        }
        let relay = EnrollmentClient::new(&device.broker.origin)?;
        let response = relay
            .confirm(&ConfirmRequest {
                registration: pending.grant.registration,
                administrator: pending.administrator.clone(),
                challenge,
            })
            .await;
        let expires = response
            .expires_at_ms
            .filter(|_| response.outcome == Outcome::Accepted)
            .ok_or(RuntimeError::Refused)?;
        pending.confirmed_until = Some(expires);
        self.save_push(pairing, &device).await?;
        self.activate_push(client, pairing, device).await
    }

    async fn activate_push(
        &self,
        client: &OMachineClient,
        pairing: &Pairing,
        mut device: Installation,
    ) -> RuntimeResult<()> {
        self.call(|worker| {
            let host = worker.resources.host;
            host.require_online()?;
            if !host.device.notifications_permitted {
                return Err(RuntimeError::PermissionDenied);
            }
            Ok(())
        })
        .await?;
        let route = device.pending.take().ok_or(RuntimeError::Refused)?;
        let expiry = device.register(client, pairing, &route, false).await?;
        self.finish_push_activation(pairing, device, route, expiry)
            .await
    }

    async fn finish_push_activation(
        &self,
        pairing: &Pairing,
        mut device: Installation,
        mut route: Route,
        expiry: i64,
    ) -> RuntimeResult<()> {
        route.registered_until = Some(expiry);
        let previous = device.active.replace(route);
        self.save_push(pairing, &device).await?;
        if let Some(previous) = previous {
            let relay = EnrollmentClient::new(&device.broker.origin)?;
            let _ = relay.revoke(&previous.revoke_request()).await;
        }
        Ok(())
    }
}

pub(in crate::runtime) struct Retirement {
    device: Installation,
    client: Option<Arc<OMachineClient>>,
}

impl Retirement {
    pub(in crate::runtime) fn prepare(
        resources: &Resources,
        pairing: &Pairing,
    ) -> RuntimeResult<Option<Self>> {
        Ok(Installation::read(resources, pairing)?.map(|device| Self {
            device,
            client: machine::client(resources, pairing).ok(),
        }))
    }

    pub(in crate::runtime) async fn revoke(self) -> bool {
        let revoke_relay = async {
            let Ok(relay) = EnrollmentClient::new(&self.device.broker.origin) else {
                return false;
            };
            let mut revoked = true;
            for route in self.device.active.iter().chain(self.device.pending.iter()) {
                revoked &= relay.revoke(&route.revoke_request()).await.outcome == Outcome::Accepted;
            }
            revoked
        };
        let remove_registration = async {
            if let Some(client) = &self.client
                && let Ok(broker) = self.device.broker.connect(client).await
            {
                for route in self.device.active.iter().chain(self.device.pending.iter()) {
                    let _ = broker.remove(&self.device.proof(route)).await;
                }
            }
        };
        let timeout = Duration::from_secs(5);
        let (relay, _) = tokio::join!(
            tokio::time::timeout(timeout, revoke_relay),
            tokio::time::timeout(timeout, remove_registration),
        );
        relay.unwrap_or(false)
    }
}
