// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Redact remote messages and endpoint details at the SDK boundary.

use crate::{
    RoamieError,
    storage::{StorageError, VaultError},
};
use sdk::GatewayError;
use thiserror::Error;

pub type RuntimeResult<T> = Result<T, RuntimeError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Domain(#[from] RoamieError),
    #[error(transparent)]
    Storage(StorageError),
    #[error("the runtime has stopped")]
    Closed,
    #[error("a worker or asynchronous runtime is unavailable")]
    RuntimeUnavailable,
    #[error("the mobile limits are invalid")]
    InvalidConfiguration,
    #[error("supply a secure machine endpoint")]
    InvalidEndpoint,
    #[error("the paired credential is missing")]
    MissingCredential,
    #[error("the paired token does not grant this operation")]
    PermissionDenied,
    #[error("the gateway refused this request")]
    Refused,
    #[error("the connection was interrupted")]
    Interrupted,
    #[error("the gateway response timed out")]
    TimedOut,
    #[error("the gateway returned invalid data")]
    Protocol,
    #[error("the session is at its request limit")]
    AtCapacity,
}

impl From<StorageError> for RuntimeError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Domain(domain) => Self::Domain(domain),
            other => Self::Storage(other),
        }
    }
}

impl From<VaultError> for RuntimeError {
    fn from(error: VaultError) -> Self {
        StorageError::Vault(error).into()
    }
}

impl From<GatewayError> for RuntimeError {
    fn from(error: GatewayError) -> Self {
        match error {
            GatewayError::Unauthorized(_) | GatewayError::Http { status: 401, .. } => {
                RoamieError::AuthenticationExpired.into()
            }
            GatewayError::IdentityMismatch { .. } | GatewayError::IdentityVerification(_) => {
                RoamieError::MachineIdentityMismatch.into()
            }
            GatewayError::Forbidden(_) | GatewayError::Http { status: 403, .. } => {
                Self::PermissionDenied
            }
            GatewayError::InsecureEndpoint(_) => Self::InvalidEndpoint,
            GatewayError::Closed(_) => Self::Interrupted,
            GatewayError::Timeout(_) => Self::TimedOut,
            GatewayError::Codec(_) | GatewayError::FrameTooLarge { .. } => Self::Protocol,
            GatewayError::PayloadTooLarge { .. } => StorageError::MediaTooLarge.into(),
            other if other.is_retryable() => Self::Interrupted,
            _ => Self::Refused,
        }
    }
}

impl RuntimeError {
    pub(super) fn ends_authentication(self) -> bool {
        matches!(
            self,
            Self::Domain(
                RoamieError::AuthenticationExpired
                    | RoamieError::TokenRevoked
                    | RoamieError::MachineIdentityMismatch
                    | RoamieError::ChannelMismatch
            )
        )
    }

    pub(super) fn transient(self) -> bool {
        matches!(
            self,
            Self::Interrupted
                | Self::TimedOut
                | Self::Storage(StorageError::Busy | StorageError::ReloadRequired)
                | Self::Domain(
                    RoamieError::DeliveryReconciliationRequired
                        | RoamieError::UnattributedDataError
                )
        )
    }
}
