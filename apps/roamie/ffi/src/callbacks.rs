// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreign callbacks stay on the native side of the bridge. Never surface them to JavaScript.

use o_machine_roamie_core::storage::{SecretBytes, SecretVault, VaultError, VaultSlot};

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum VaultFailure {
    #[error("device locked")]
    Locked,
    #[error("credential store unavailable")]
    Unavailable,
    #[error("invalid credential")]
    InvalidCredential,
}

impl From<VaultFailure> for VaultError {
    fn from(failure: VaultFailure) -> Self {
        match failure {
            VaultFailure::Locked => Self::Locked,
            VaultFailure::Unavailable => Self::Unavailable,
            VaultFailure::InvalidCredential => Self::InvalidCredential,
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for VaultFailure {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Unavailable
    }
}

#[uniffi::export(callback_interface)]
pub trait SecretVaultBridge: Send + Sync {
    fn read(&self, account: String) -> Result<Option<Vec<u8>>, VaultFailure>;
    fn replace(&self, account: String, secret: Vec<u8>) -> Result<(), VaultFailure>;
    fn delete(&self, account: String) -> Result<(), VaultFailure>;
}

/// Constructed by the native runtime owner. Only opaque slots cross this boundary.
#[derive(uniffi::Object)]
pub struct NativeSecretVault {
    bridge: Box<dyn SecretVaultBridge>,
}

#[uniffi::export]
impl NativeSecretVault {
    #[uniffi::constructor]
    pub fn new(bridge: Box<dyn SecretVaultBridge>) -> Self {
        Self { bridge }
    }
}

impl SecretVault for NativeSecretVault {
    fn read(&self, slot: &VaultSlot) -> Result<Option<SecretBytes>, VaultError> {
        self.bridge
            .read(slot.account().to_owned())?
            .map(SecretBytes::new)
            .transpose()
    }

    fn replace(&self, slot: &VaultSlot, secret: &SecretBytes) -> Result<(), VaultError> {
        Ok(self
            .bridge
            .replace(slot.account().to_owned(), secret.expose().to_vec())?)
    }

    fn delete(&self, slot: &VaultSlot) -> Result<(), VaultError> {
        Ok(self.bridge.delete(slot.account().to_owned())?)
    }
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum AudioFailure {
    #[error("the native audio queue is unavailable")]
    Unavailable,
}

impl From<uniffi::UnexpectedUniFFICallbackError> for AudioFailure {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Unavailable
    }
}

/// Enqueue on the native audio queue and return. Never synchronously reenter Roamie.
#[uniffi::export(callback_interface)]
pub trait AudioSink: Send + Sync {
    fn dispatch(&self, request: crate::types::AudioRequest) -> Result<(), AudioFailure>;
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MediaIoFailure {
    #[error("native media I/O failed")]
    Unavailable,
}

impl From<uniffi::UnexpectedUniFFICallbackError> for MediaIoFailure {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Unavailable
    }
}

/// Supply at most `max_bytes`. An empty buffer marks EOF. Called on a blocking thread.
#[uniffi::export(callback_interface)]
pub trait MediaReader: Send + Sync {
    fn read(&self, max_bytes: u32) -> Result<Vec<u8>, MediaIoFailure>;
}

/// Each chunk is provisional until the complete transfer passes the runtime's digest check.
/// Writes are sequential. A call in progress can outlive a cancelled transfer.
/// Keep its destination alive and avoid locks shared with the cancellation path.
#[uniffi::export(callback_interface)]
pub trait MediaWriter: Send + Sync {
    fn write(&self, offset: u64, total_bytes: u64, bytes: Vec<u8>) -> Result<(), MediaIoFailure>;
}

/// Optional native foreground location provider. Never cross the JS bridge.
#[uniffi::export(callback_interface)]
#[async_trait::async_trait]
pub trait LocationSensor: Send + Sync {
    async fn wait_interactive(&self) -> bool;
    async fn observe(
        &self,
        purpose: crate::types::LocationPurpose,
    ) -> Option<crate::types::LocationReading>;
}
