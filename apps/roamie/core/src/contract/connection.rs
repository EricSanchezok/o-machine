// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A usable channel can have an unavailable Signal connection or be catching up.

use proto::PlaneAccess;
use serde::{Deserialize, Serialize};

use super::lifecycle::{ApplicationState, DeviceCapabilities, NetworkState};
use crate::{Result, RoamieError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthenticationState {
    Authenticated,
    Expired,
    Revoked,
    IdentityMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynchronizationState {
    Pending,
    CatchingUp,
    Current,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionEnvironment {
    pub application: ApplicationState,
    pub network: NetworkState,
    pub authentication: AuthenticationState,
    pub planes: PlaneAccess,
    pub data: ConnectionState,
    pub signal: ConnectionState,
    pub device: DeviceCapabilities,
}

impl AuthenticationState {
    pub(crate) fn require_authenticated(self) -> Result<()> {
        match self {
            AuthenticationState::Authenticated => Ok(()),
            AuthenticationState::Expired => Err(RoamieError::AuthenticationExpired),
            AuthenticationState::Revoked => Err(RoamieError::TokenRevoked),
            AuthenticationState::IdentityMismatch => Err(RoamieError::MachineIdentityMismatch),
        }
    }
}

impl SessionEnvironment {
    pub fn require_authenticated(self) -> Result<()> {
        self.authentication.require_authenticated()
    }

    pub fn require_writable_channel(self) -> Result<()> {
        self.require_authenticated()?;
        if !self.planes.data {
            return Err(RoamieError::ReadOnlyChannel);
        }
        Ok(())
    }

    pub fn require_delivery_connection(self) -> Result<()> {
        self.require_writable_channel()?;
        if self.network == NetworkState::Offline {
            return Err(RoamieError::NetworkUnavailable);
        }
        if self.data != ConnectionState::Connected {
            return Err(RoamieError::ConnectionUnavailable);
        }
        Ok(())
    }
}
