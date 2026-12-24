// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One native runtime owns the mobile worker. Child objects preserve the scope
//! established by the runtime instead of resolving the active session at dispatch.

mod audio;
mod bot;
mod chat;
mod control;
mod location;
mod media;
mod notifications;
mod presentation;
mod progress;
mod speech;

use audio::dispatch_audio;
pub use bot::*;
pub use chat::Composition;
pub use control::*;
pub use location::*;
pub use media::*;
pub use speech::SpeechReading;

use crate::{
    BridgeError,
    callbacks::{AudioSink, NativeSecretVault},
    executor::{Cursor, execute, executor},
    types::{
        HostState, MachineProfile, MobilePlatform, RemovalStatus, RuntimeConfig, RuntimeStatus,
        SessionId, StorageDirectories,
    },
};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{self, RoamieRuntime},
    storage::Pairing,
};
use std::sync::{Arc, OnceLock};
use tokio::sync::watch;
use zeroize::Zeroizing;

#[derive(uniffi::Object)]
pub struct RoamieRuntimeHandle {
    runtime: RoamieRuntime,
    identity: Arc<()>,
    shutdown: OnceLock<watch::Receiver<Option<runtime::RuntimeResult<()>>>>,
}

#[derive(uniffi::Object)]
pub struct PairingHandle {
    pairing: Pairing,
    owner: Arc<()>,
}

#[derive(uniffi::Object)]
pub struct SessionHandle {
    session: runtime::SessionHandle,
}

#[derive(uniffi::Object)]
pub struct StatusSubscription {
    cursor: Arc<Cursor<runtime::StatusSubscription>>,
}

#[uniffi::export]
impl PairingHandle {
    pub fn instance_id(&self) -> String {
        self.pairing.instance_id()
    }

    pub fn profile(&self) -> MachineProfile {
        self.pairing.profile().into()
    }
}

impl RoamieRuntimeHandle {
    // Commit to closing once, even if the first caller abandons its future.
    fn begin_shutdown(&self) -> &watch::Receiver<Option<runtime::RuntimeResult<()>>> {
        self.shutdown.get_or_init(|| {
            let (sender, receiver) = watch::channel(None);
            let runtime = self.runtime.clone();
            if let Ok(pool) = executor() {
                pool.spawn(async move {
                    sender.send_replace(Some(runtime.shutdown().await));
                });
            }
            receiver
        })
    }

    fn bind(&self, pairing: Pairing) -> Arc<PairingHandle> {
        Arc::new(PairingHandle {
            pairing,
            owner: self.identity.clone(),
        })
    }

    fn owned_pairing<'a>(&self, handle: &'a PairingHandle) -> Result<&'a Pairing, BridgeError> {
        if !Arc::ptr_eq(&handle.owner, &self.identity) {
            return Err(RoamieError::StaleOperation.into());
        }
        Ok(&handle.pairing)
    }
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    #[uniffi::constructor]
    pub async fn open(
        directories: StorageDirectories,
        vault: Arc<NativeSecretVault>,
        host: HostState,
        config: RuntimeConfig,
        audio: Box<dyn AudioSink>,
    ) -> Result<Arc<Self>, BridgeError> {
        #[cfg(target_os = "android")]
        crate::android::require_initialized()?;
        let layout = directories.try_into()?;
        let config = config.try_into()?;
        let owner = Arc::new(OnceLock::new());
        let callback_owner = owner.clone();
        let runtime = execute(async move {
            RoamieRuntime::open(layout, vault, host.into(), config, move |request| {
                dispatch_audio(&callback_owner, audio.as_ref(), request);
            })
            .await
        })
        .await?;
        let handle = Arc::new(Self {
            runtime,
            identity: Arc::new(()),
            shutdown: OnceLock::new(),
        });
        owner.get_or_init(|| Arc::downgrade(&handle));
        Ok(handle)
    }

    pub async fn pair(
        &self,
        uri: String,
        platform: MobilePlatform,
        device_label: Option<String>,
    ) -> Result<Arc<PairingHandle>, BridgeError> {
        let runtime = self.runtime.clone();
        let uri = Zeroizing::new(uri);
        let pairing =
            execute(async move { runtime.pair(&uri, platform.into(), device_label).await }).await?;
        Ok(self.bind(pairing))
    }

    pub async fn launch_pairing(&self) -> Result<Option<Arc<PairingHandle>>, BridgeError> {
        Ok(self
            .runtime
            .launch_pairing()
            .await?
            .map(|pairing| self.bind(pairing)))
    }

    pub async fn pairings(&self) -> Result<Vec<Arc<PairingHandle>>, BridgeError> {
        Ok(self
            .runtime
            .pairings()
            .await?
            .into_iter()
            .map(|item| self.bind(item))
            .collect())
    }

    pub async fn set_endpoints(
        &self,
        pairing: Arc<PairingHandle>,
        endpoints: Vec<String>,
    ) -> Result<(), BridgeError> {
        Ok(self
            .runtime
            .set_endpoints(self.owned_pairing(&pairing)?, endpoints)
            .await?)
    }

    pub async fn activate(
        &self,
        pairing: Arc<PairingHandle>,
    ) -> Result<Arc<SessionHandle>, BridgeError> {
        let session = self.runtime.activate(self.owned_pairing(&pairing)?).await?;
        Ok(Arc::new(SessionHandle { session }))
    }

    pub async fn cancel_pending_activation(
        &self,
        pairing: Arc<PairingHandle>,
    ) -> Result<bool, BridgeError> {
        Ok(self
            .runtime
            .cancel_pending_activation(self.owned_pairing(&pairing)?)
            .await?)
    }

    pub async fn abandon_blocked_outbox(
        &self,
        pairing: Arc<PairingHandle>,
        expected_count: u64,
    ) -> Result<(), BridgeError> {
        Ok(self
            .runtime
            .abandon_blocked_outbox(self.owned_pairing(&pairing)?, expected_count)
            .await?)
    }

    pub async fn remove_pairing(
        &self,
        pairing: Arc<PairingHandle>,
    ) -> Result<RemovalStatus, BridgeError> {
        let pairing = self.owned_pairing(&pairing)?.clone();
        let runtime = self.runtime.clone();
        Ok(
            execute(async move { runtime.remove_pairing(&pairing).await })
                .await?
                .into(),
        )
    }

    pub fn current_session(&self) -> Option<Arc<SessionHandle>> {
        self.runtime
            .current_session()
            .map(|session| Arc::new(SessionHandle { session }))
    }

    pub fn status(&self) -> RuntimeStatus {
        self.runtime.status().into()
    }

    pub fn subscribe(&self) -> Arc<StatusSubscription> {
        Arc::new(StatusSubscription {
            cursor: Cursor::new(self.runtime.subscribe()),
        })
    }

    pub async fn update_host(&self, host: HostState) -> Result<(), BridgeError> {
        Ok(self.runtime.update_host(host.into()).await?)
    }

    pub async fn on_network_path_changed(&self) -> Result<(), BridgeError> {
        Ok(self.runtime.on_network_path_changed().await?)
    }

    pub async fn on_unlocked(&self) -> Result<(), BridgeError> {
        Ok(self.runtime.on_unlocked().await?)
    }

    pub async fn on_memory_warning(&self, retain_latest: u32) -> Result<u64, BridgeError> {
        Ok(self
            .runtime
            .on_memory_warning(retain_latest as usize)
            .await? as u64)
    }

    pub async fn maintain_storage(&self) -> Result<u32, BridgeError> {
        Ok(self.runtime.maintain_storage().await?)
    }

    pub async fn shutdown(&self) -> Result<(), BridgeError> {
        let mut completion = self.begin_shutdown().clone();
        let result = *completion
            .wait_for(Option::is_some)
            .await
            .map_err(|_| runtime::RuntimeError::Closed)?;
        result
            .ok_or(runtime::RuntimeError::Closed)?
            .map_err(Into::into)
    }
}

impl Drop for RoamieRuntimeHandle {
    fn drop(&mut self) {
        // A retained session can outlive its parent in the native garbage collector.
        self.begin_shutdown();
    }
}

#[uniffi::export]
impl StatusSubscription {
    pub async fn latest(&self) -> Result<RuntimeStatus, BridgeError> {
        Ok(self
            .cursor
            .read(async |cursor| Ok(cursor.latest()))
            .await?
            .into())
    }

    pub async fn changed(&self) -> Result<RuntimeStatus, BridgeError> {
        Ok(self
            .cursor
            .read(async |cursor| cursor.changed().await)
            .await?
            .into())
    }

    pub fn cancel(&self) {
        self.cursor.cancel();
    }
}

#[uniffi::export]
impl SessionHandle {
    pub fn id(&self) -> SessionId {
        self.session.id().into()
    }

    pub async fn pairing_instance_id(&self) -> Result<String, BridgeError> {
        Ok(self.session.pairing_instance_id().await?)
    }

    pub async fn end(&self) -> Result<(), BridgeError> {
        Ok(self.session.end().await?)
    }
}
