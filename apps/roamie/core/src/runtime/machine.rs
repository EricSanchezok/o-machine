// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pairing is an explicit host action. Only a verified SDK response can install a new bearer.

use super::{RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle, worker::Resources};
use crate::{
    RoamieError,
    contract::machine::{ChannelIdentity, MachineProfile, PairingPreview},
    storage::{CredentialKind, Pairing, RemovalStatus, SecretBytes, VaultError},
};
use sdk::{ClientConfig, OMachineClient, PairOptions};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobilePlatform {
    Ios,
    Android,
}

impl RoamieRuntime {
    pub async fn pair(
        &self,
        uri: &str,
        platform: MobilePlatform,
        device_label: Option<String>,
    ) -> RuntimeResult<Pairing> {
        PairingPreview::from_uri(uri, super::now_ms()?)?;
        let cancelled = self
            .call(|worker| {
                worker.resources.host.require_online()?;
                Ok(worker.resources.pairing_cancelled.clone())
            })
            .await?;
        let kind = match platform {
            MobilePlatform::Ios => "ios",
            MobilePlatform::Android => "android",
        };
        let options = PairOptions::for_surface(kind, device_label);
        let paired = tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(RoamieError::OperationCancelled.into()),
            result = OMachineClient::pair_from_uri(uri, options) => result?,
        };
        let secret = SecretBytes::new(paired.token.into_bytes())?;
        if !paired.planes.data || paired.extension.is_some() {
            return Err(RuntimeError::PermissionDenied);
        }
        let endpoints = routes(paired.client.endpoints())?;
        let profile = MachineProfile {
            display_name: paired
                .identity
                .profile
                .profile
                .display_name
                .unwrap_or_else(|| paired.machine_id.as_str().to_owned()),
            channel: ChannelIdentity {
                machine_id: paired.machine_id,
                source_id: paired.source_id,
            },
            planes: paired.planes,
        };
        self.call(move |worker| {
            let resources = &mut worker.resources;
            Ok(resources
                .store
                .enroll(profile, &endpoints, &secret, resources.vault.as_ref())?)
        })
        .await
    }

    pub async fn pairings(&self) -> RuntimeResult<Vec<Pairing>> {
        self.call(|worker| Ok(worker.resources.store.pairings()?))
            .await
    }

    pub async fn launch_pairing(&self) -> RuntimeResult<Option<Pairing>> {
        self.call(|worker| Ok(worker.resources.store.launch_pairing()?))
            .await
    }

    /// Supply routes for an existing verified pairing, including profiles created before schema v4.
    /// The new candidates take effect on the next connection. The pinned machine cannot change.
    pub async fn set_endpoints(
        &self,
        pairing: &Pairing,
        endpoints: Vec<String>,
    ) -> RuntimeResult<()> {
        let endpoints = routes(endpoints)?;
        let pairing = pairing.clone();
        self.call(move |worker| {
            Ok(worker
                .resources
                .store
                .save_endpoints(&pairing, &endpoints)?)
        })
        .await
    }

    pub async fn activate(&self, pairing: &Pairing) -> RuntimeResult<SessionHandle> {
        let pairing = pairing.clone();
        let id = self.call(move |worker| worker.activate(pairing)).await?;
        Ok(SessionHandle {
            runtime: self.clone(),
            id,
        })
    }

    /// Cancel this pairing's deferred open before a session handle exists.
    /// A newer selection or an already open session is left untouched.
    pub async fn cancel_pending_activation(&self, pairing: &Pairing) -> RuntimeResult<bool> {
        let pairing = pairing.clone();
        self.call(move |worker| {
            if worker.selection.active().is_some() || worker.selection.pairing() != Some(&pairing) {
                return Ok(false);
            }
            worker.deactivate();
            Ok(true)
        })
        .await
    }

    /// Clear only the blocked local queue after an explicit count-checked confirmation.
    pub async fn abandon_blocked_outbox(
        &self,
        pairing: &Pairing,
        expected_count: u64,
    ) -> RuntimeResult<()> {
        let pairing = pairing.clone();
        self.call(move |worker| {
            Ok(worker
                .resources
                .store
                .abandon_blocked_outbox(&pairing, expected_count)?)
        })
        .await
    }

    pub async fn remove_pairing(&self, pairing: &Pairing) -> RuntimeResult<RemovalStatus> {
        let _change = self.notifications.begin_change().await;
        let pairing = pairing.clone();
        let (status, cleanup) = self
            .call(move |worker| {
                let resources = &mut worker.resources;
                // Vault failures must not prevent local retirement. LocalStore journals
                // protected slots for erasure after unlock.
                let cleanup = super::push::Retirement::prepare(resources, &pairing)
                    .ok()
                    .flatten();
                let result = resources
                    .store
                    .remove_pairing(&pairing, resources.vault.as_ref())?;
                resources.clear_progress_owner(&pairing);
                if worker.selection.pairing() == Some(&pairing) {
                    worker.deactivate();
                }
                Ok((result, cleanup))
            })
            .await?;
        self.notifications.refresh.notify_one();
        if let Some(cleanup) = cleanup {
            cleanup.revoke().await;
        }
        Ok(status)
    }
}

fn routes(candidates: Vec<String>) -> RuntimeResult<Vec<String>> {
    let mut endpoints = Vec::new();
    for raw in candidates {
        let endpoint =
            sdk::normalize_endpoint_url(&raw).map_err(|_| RuntimeError::InvalidEndpoint)?;
        if !sdk::is_secure_or_loopback_endpoint(&endpoint) {
            return Err(RuntimeError::InvalidEndpoint);
        }
        if !endpoints.contains(&endpoint) {
            endpoints.push(endpoint);
        }
    }
    if endpoints.is_empty() {
        return Err(RuntimeError::InvalidEndpoint);
    }
    Ok(endpoints)
}

pub(super) fn client(
    resources: &Resources,
    pairing: &Pairing,
) -> RuntimeResult<Arc<OMachineClient>> {
    if !pairing.profile().planes.data {
        return Err(RoamieError::ReadOnlyChannel.into());
    }
    let bearer = resources
        .store
        .read_credential(
            pairing,
            CredentialKind::BearerToken,
            resources.vault.as_ref(),
        )?
        .ok_or(RuntimeError::MissingCredential)?;
    let token = std::str::from_utf8(bearer.expose()).map_err(|_| VaultError::InvalidCredential)?;
    if token.trim().is_empty() {
        return Err(VaultError::InvalidCredential.into());
    }
    let endpoints = routes(resources.store.endpoints(pairing)?)?;
    let mut config = ClientConfig::with_endpoints(endpoints, token);
    if pairing.profile().planes.control {
        config.presentation_formats = om_ext_ui::contract::formats();
    }
    config.expected_machine_id = Some(pairing.channel().machine_id.clone());
    config.request_timeout = resources.config.response_timeout;
    config.connect_timeout = config.connect_timeout.min(config.request_timeout);
    config.write_timeout = config.write_timeout.min(config.request_timeout);
    Ok(Arc::new(OMachineClient::new(config)?))
}

/// Data-only tokens cannot call `token.whoami`. Their `SourceId` is bound at redemption and
/// channel checks on every projected event still apply.
pub(super) async fn authenticate(
    client: &OMachineClient,
    profile: &MachineProfile,
    server_clock: &super::server_clock::ServerClock,
) -> RuntimeResult<()> {
    server_clock.sample(client).await?;
    if profile.planes.control {
        control_expiration(client, profile).await?;
    }
    Ok(())
}

/// Notification leases use the same identity check as a Data connection. Their
/// lifetime must also end when this exact pairing's control credential expires.
pub(super) async fn control_expiration(
    client: &OMachineClient,
    profile: &MachineProfile,
) -> RuntimeResult<Option<i64>> {
    if !profile.planes.control {
        return Err(RuntimeError::PermissionDenied);
    }
    let identity = client.tokens().whoami().await?;
    if identity.machine_id.as_ref() != Some(&profile.channel.machine_id) {
        return Err(RoamieError::MachineIdentityMismatch.into());
    }
    if identity.source_id != profile.channel.source_id {
        return Err(RoamieError::ChannelMismatch.into());
    }
    if identity.extension.is_some() || !identity.planes.data || !identity.planes.control {
        return Err(RuntimeError::PermissionDenied);
    }
    Ok(identity.expires_at)
}
