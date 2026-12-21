// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Redact remote messages and endpoint details at the SDK boundary.

use crate::{
    RoamieError,
    contract::connection::AuthenticationState,
    storage::{StorageError, VaultError},
};
use sdk::GatewayError;
use std::time::Duration;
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
    /// Control POSTs can lose their response after submission. Only a read-only
    /// operation can safely recover by repeating the request without a receipt.
    pub(super) fn control_read_failure(error: GatewayError) -> Self {
        match error {
            GatewayError::OutcomeUnknown(_) => Self::Interrupted,
            other => other.into(),
        }
    }

    /// Both upgraded sockets use a policy close to report revocation.
    /// A refusal during the HTTP handshake reports an expired credential.
    pub(super) fn stream_failure(error: GatewayError) -> Self {
        match error {
            GatewayError::Unauthorized(_) => RoamieError::TokenRevoked.into(),
            other => other.into(),
        }
    }

    pub(super) fn authentication_failure(self) -> Option<AuthenticationState> {
        match self {
            Self::Domain(RoamieError::AuthenticationExpired) => Some(AuthenticationState::Expired),
            Self::Domain(RoamieError::TokenRevoked) => Some(AuthenticationState::Revoked),
            Self::Domain(RoamieError::MachineIdentityMismatch | RoamieError::ChannelMismatch) => {
                Some(AuthenticationState::IdentityMismatch)
            }
            _ => None,
        }
    }

    pub(super) fn ends_authentication(self) -> bool {
        self.authentication_failure().is_some()
    }

    /// Preserve SDK jitter while avoiding a tight loop on a zero-delay draw.
    pub(super) fn retry_delay(
        self,
        policy: &sdk::ReconnectPolicy,
        attempts: u32,
    ) -> Option<Duration> {
        if !self.transient() {
            return None;
        }
        policy
            .next_delay(attempts)
            .map(|delay| delay.max(Duration::from_millis(10)))
    }

    pub(super) fn transient_storage(self) -> bool {
        matches!(
            self,
            Self::Storage(StorageError::Busy | StorageError::ReloadRequired)
        )
    }

    pub(super) fn transient(self) -> bool {
        self.transient_storage() || self.transient_network()
    }

    pub(super) fn transient_network(self) -> bool {
        matches!(
            self,
            Self::Interrupted
                | Self::TimedOut
                | Self::Domain(
                    RoamieError::DeliveryReconciliationRequired
                        | RoamieError::UnattributedDataError
                )
        )
    }
}
