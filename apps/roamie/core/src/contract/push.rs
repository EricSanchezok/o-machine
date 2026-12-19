// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Optional notification readiness. Delivery tokens and payloads stay out of view state.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushRegistrationState {
    Unavailable,
    PermissionRequired,
    Unregistered,
    Registering,
    Registered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSnapshot {
    pub channel: super::machine::ChannelIdentity,
    pub registration: PushRegistrationState,
}
