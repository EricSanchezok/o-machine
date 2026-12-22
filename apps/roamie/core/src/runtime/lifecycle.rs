// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only the host supplies OS facts. Authentication and connection state are owned here.

use super::{RoamieRuntime, RuntimeResult, worker::Resources};
use crate::{
    RoamieError,
    contract::{
        connection::AuthenticationState,
        lifecycle::{ApplicationState, DeviceCapabilities, NetworkState},
    },
    storage::{Pairing, RemovalStatus},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostState {
    pub application: ApplicationState,
    pub network: NetworkState,
    pub device: DeviceCapabilities,
}

impl HostState {
    pub(super) fn can_connect(self) -> bool {
        self.application == ApplicationState::Foreground && self.network != NetworkState::Offline
    }

    pub(super) fn require_online(self) -> RuntimeResult<()> {
        if !self.can_connect() {
            return Err(RoamieError::NetworkUnavailable.into());
        }
        Ok(())
    }
}

impl Resources {
    pub(super) fn deny_access(
        &mut self,
        pairing: &Pairing,
        reason: AuthenticationState,
    ) -> RuntimeResult<()> {
        self.clear_progress_owner(pairing);
        // The journal resumes any pending erasure after unlock or restart.
        let _retirement = self
            .store
            .deny_access(pairing, reason, self.vault.as_ref())?;
        Ok(())
    }

    pub(super) fn cleanup(&mut self) -> RuntimeResult<()> {
        self.store.retire_incomplete_enrollments()?;
        let credentials = self.store.retry_credential_cleanup(self.vault.as_ref())?;
        self.store.retry_media_cleanup()?;
        if let RemovalStatus::CredentialsPending(error) = credentials {
            return Err(error.into());
        }
        Ok(())
    }

    pub(super) fn maintain(&mut self) -> RuntimeResult<u32> {
        let cleanup = self.cleanup();
        let remaining_free_pages = self.store.reclaim_unused_space()?;
        cleanup?;
        Ok(remaining_free_pages)
    }
}

impl RoamieRuntime {
    /// Inactive can be a transient OS interruption. Background closes network work.
    pub async fn update_host(&self, host: HostState) -> RuntimeResult<()> {
        self.call(move |worker| {
            let previous = worker.resources.host;
            worker.resources.host = host;
            if previous.can_connect() && !host.can_connect() {
                worker.resources.cancel_pairing();
            }
            if host.can_connect()
                && !previous.can_connect()
                && worker
                    .selection
                    .active()
                    .is_none_or(|session| session.transport.is_none())
            {
                worker.resume_network()?;
            }
            let Some(session) = worker.selection.active_mut() else {
                return Ok(());
            };
            let mut environment = session.stored.chat()?.environment();
            if environment.authentication != AuthenticationState::Authenticated {
                // Keep the final reason visible. A new route, permission change
                // or foreground transition cannot reopen a closed channel.
                return Ok(());
            }
            if host.application == ApplicationState::Background
                || host.network == NetworkState::Offline
            {
                let error = session
                    .recovery
                    .last_error
                    .filter(|error| !error.transient_network());
                return session.disconnect(&mut worker.resources, error);
            }
            environment.application = host.application;
            environment.network = host.network;
            environment.device = host.device;
            session.update_environment(&mut worker.resources, environment)
        })
        .await
    }

    /// Notify a change of route even if both paths report online, such as Wi-Fi to cellular.
    pub async fn on_network_path_changed(&self) -> RuntimeResult<()> {
        self.call(super::worker::Worker::resume_network).await
    }

    /// Retry protected storage after first unlock without reviving a revoked identity.
    pub async fn on_unlocked(&self) -> RuntimeResult<()> {
        self.call(|worker| {
            let cleanup = worker.resources.cleanup();
            worker.maintenance_error = cleanup.as_ref().err().copied();
            if worker.selection.last_error() == Some(crate::storage::VaultError::Locked.into()) {
                // Local access can resume while offline. Session::open still gates network work.
                worker.reopen_selected()?;
            }
            cleanup
        })
        .await
    }

    pub async fn on_memory_warning(&self, retain_latest: usize) -> RuntimeResult<usize> {
        self.call(move |worker| {
            let Some(session) = worker.selection.active_mut() else {
                return Ok(0);
            };
            Ok(worker
                .resources
                .store
                .transition(&mut session.stored, |chat| {
                    chat.trim_synchronized_history(retain_latest, &session.id)
                })?)
        })
        .await
    }

    /// Run cleanup and a compaction pass. Return the remaining number of free pages.
    pub async fn maintain_storage(&self) -> RuntimeResult<u32> {
        self.call(|worker| {
            let result = worker.resources.maintain();
            worker.maintenance_error = result.as_ref().err().copied();
            result
        })
        .await
    }
}
