// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{DeviceVault, TestResult, online};
use o_machine_roamie_core::{contract::machine::SessionId, storage::VaultError};
use o_machine_roamie_ffi::{
    BridgeError, FailureCode, PairingHandle, RoamieRuntimeHandle, SessionHandle,
    callbacks::{AudioFailure, AudioSink, NativeSecretVault, SecretVaultBridge, VaultFailure},
    extension_entry::preview_pairing,
    types::{
        ApplicationState, AudioRequest, DeviceCapabilities, HostState, MobilePlatform,
        NetworkState, SpeechAvailability, StorageDirectories, SynchronizationState,
        VoiceCapabilities, default_runtime_config,
    },
};
use sdk::{ClientConfig, CreatePairingRequest, OMachineClient};
use std::{pin::Pin, sync::Arc};
use tokio::sync::mpsc;

// An unexpected success can hold a signed URL. Only print the failure code.
#[track_caller]
pub(super) fn assert_failure<T>(result: Result<T, BridgeError>, expected: FailureCode) {
    assert_eq!(
        result.err().map(|error| error.failure().code),
        Some(expected)
    );
}

/// Either waiter can win. A rejected competitor proves the other owns the
/// cursor without sleeping or assuming an executor scheduling order.
pub(super) async fn pending_read<T, F>(read: impl Fn() -> F) -> Pin<Box<F>>
where
    F: Future<Output = Result<T, BridgeError>>,
{
    let mut first = Box::pin(read());
    let mut second = Box::pin(read());
    let (rejected, pending) = tokio::select! {
        result = &mut first => (result, second),
        result = &mut second => (result, first),
    };
    assert_failure(rejected, FailureCode::AtCapacity);
    pending
}

struct Vault(Arc<DeviceVault>);

fn translate(error: VaultError) -> VaultFailure {
    match error {
        VaultError::Locked => VaultFailure::Locked,
        VaultError::Unavailable => VaultFailure::Unavailable,
        VaultError::InvalidCredential => VaultFailure::InvalidCredential,
    }
}

impl SecretVaultBridge for Vault {
    fn read(&self, account: String) -> Result<Option<Vec<u8>>, VaultFailure> {
        Ok(self.0.unlocked().map_err(translate)?.get(&account).cloned())
    }
    fn replace(&self, account: String, secret: Vec<u8>) -> Result<(), VaultFailure> {
        self.0
            .unlocked()
            .map_err(translate)?
            .insert(account, secret);
        Ok(())
    }
    fn delete(&self, account: String) -> Result<(), VaultFailure> {
        self.0.unlocked().map_err(translate)?.remove(&account);
        Ok(())
    }
}

struct Audio(mpsc::UnboundedSender<AudioRequest>);

impl AudioSink for Audio {
    fn dispatch(&self, request: AudioRequest) -> Result<(), AudioFailure> {
        self.0.send(request).map_err(|_| AudioFailure::Unavailable)
    }
}

pub(super) fn host(network: NetworkState) -> HostState {
    HostState {
        application: ApplicationState::Foreground,
        network,
        device: DeviceCapabilities {
            notifications_permitted: online().device.notifications_permitted,
            voice: VoiceCapabilities {
                microphone_permitted: true,
                allow_background_playback: false,
                recognition: SpeechAvailability::OnDevice,
                playback: SpeechAvailability::OnDevice,
            },
        },
    }
}

pub(super) struct Device {
    pub vault: Arc<DeviceVault>,
    pub paths: StorageDirectories,
    _root: tempfile::TempDir,
}

impl Device {
    pub(super) fn new() -> TestResult<Self> {
        let root = tempfile::tempdir()?;
        let directory = root.path().canonicalize()?;
        let paths = StorageDirectories {
            data_directory: directory.join("data").to_string_lossy().into_owned(),
            cache_directory: directory.join("cache").to_string_lossy().into_owned(),
            log_directory: directory.join("logs").to_string_lossy().into_owned(),
        };
        Ok(Self {
            vault: Arc::default(),
            paths,
            _root: root,
        })
    }

    pub(super) async fn open(
        &self,
        network: NetworkState,
    ) -> TestResult<(
        Arc<RoamieRuntimeHandle>,
        mpsc::UnboundedReceiver<AudioRequest>,
    )> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut config = default_runtime_config();
        config.history_window = 2;
        let runtime = RoamieRuntimeHandle::open(
            self.paths.clone(),
            Arc::new(NativeSecretVault::new(Box::new(Vault(self.vault.clone())))),
            host(network),
            config,
            Box::new(Audio(tx)),
        )
        .await?;
        Ok((runtime, rx))
    }
}

pub(super) async fn enroll(
    runtime: &RoamieRuntimeHandle,
    client: &OMachineClient,
    id: &SessionId,
) -> TestResult<Arc<PairingHandle>> {
    let uri = ticket_uri(client, id).await?;
    let preview = preview_pairing(uri.clone(), 0)?;
    let pairing = runtime
        .pair(uri, MobilePlatform::Ios, Some("native-test".into()))
        .await?;
    assert_eq!(preview.machine_id, pairing.profile().channel.machine_id);
    Ok(pairing)
}

pub(super) async fn connected(
    runtime: &RoamieRuntimeHandle,
    pairing: Arc<PairingHandle>,
) -> TestResult<Arc<SessionHandle>> {
    let subscription = runtime.subscribe();
    let session = runtime.activate(pairing).await?;
    let mut status = subscription.latest().await?;
    while !status
        .history
        .is_some_and(|history| history.synchronization == SynchronizationState::Current)
    {
        if let Some(error) = status.last_error {
            return Err(format!("connection failed: {error:?}").into());
        }
        status = subscription.changed().await?;
    }
    assert!(
        status
            .version
            .is_some_and(|version| version.session_id == session.id())
    );
    Ok(session)
}

pub(super) fn operator(client: &OMachineClient, id: &SessionId) -> TestResult<OMachineClient> {
    let mut config = ClientConfig::new(client.active_endpoint(), "roamie-operator-fixture");
    config.expected_machine_id = Some(id.channel.machine_id.clone());
    Ok(OMachineClient::new(config)?)
}

pub(super) async fn ticket_uri(client: &OMachineClient, id: &SessionId) -> TestResult<String> {
    let ticket = operator(client, id)?
        .pairing()
        .create(&CreatePairingRequest::full(None))
        .await?;
    Ok(ticket.uri)
}
