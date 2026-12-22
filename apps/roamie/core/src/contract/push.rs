// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Operator-visible notification settings. Device addresses and proof material
//! are never part of these views. Event numbers cross the UI boundary as strings.

use super::{bot::BotActivity, machine::ChannelIdentity};
pub use om_ext_push::{
    contract::Preferences as PushPreferences,
    relay::{Address as PushAddress, Language as PushLanguage, Provider as PushProvider},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushRegistrationState {
    Unavailable,
    PermissionRequired,
    Unregistered,
    Registering,
    Registered,
    /// The live directory no longer contains the approved owner and relay.
    ServiceChanged,
    RenewalRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSnapshot {
    pub channel: ChannelIdentity,
    pub registration: PushRegistrationState,
    pub namespace: Option<String>,
    pub provider: Option<PushProvider>,
    pub preferences: PushPreferences,
    pub expires_at_ms: Option<i64>,
    /// A new challenge can supersede an unacknowledged one after this time.
    #[serde(default)]
    pub verification_retry_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushDirectory {
    pub device: PushSnapshot,
    pub instances: Vec<PushInstance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushInstance {
    pub namespace: String,
    /// Display only the exact configured origin accepted by the signed host.
    pub trusted_origin: Option<String>,
    pub configured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotificationEntry {
    Confirmed {
        pairing: String,
    },
    Reply {
        pairing: String,
        generation: String,
        event_id: String,
    },
    Bot {
        pairing: String,
        generation: String,
        #[serde(flatten)]
        activity: BotActivity,
    },
}
