// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Authenticated Control DTOs. All writes are bound to the live Control source,
//! a per-pairing installation secret and an exact registration.

use crate::{
    crypto::{OpaqueId, Secret},
    relay::Grant,
};
use proto::BotId;
use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "push@1.0";
pub const STATUS: &str = "status";
pub const REGISTER: &str = "register";
pub const UPDATE: &str = "update";
pub const PRESENCE: &str = "presence";
pub const RESOLVE: &str = "resolve";
pub const REMOVE: &str = "remove";
pub const TEST_CONFIG: &str = "test_config";
pub const ACTIONS: &[&str] = &[STATUS, REGISTER, UPDATE, PRESENCE, RESOLVE, REMOVE];
pub const FOREGROUND_LEASE_MS: i64 = 55_000;
pub const MAX_FOLLOWED_BOTS: usize = 64;
pub const RECEIPT_LIFETIME_MS: i64 = 86_400_000;
pub const MAX_REGISTRATION_MS: i64 = 7 * 86_400_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub relay_origin: Option<String>,
    pub revision: u64,
    pub active: usize,
    pub paused: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    pub time_zone: String,
    pub start_minute: u16,
    pub end_minute: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    pub replies: bool,
    pub followed_bots: Vec<BotId>,
    pub quiet_hours: Option<QuietHours>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            replies: true,
            followed_bots: vec![],
            quiet_hours: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub registration: OpaqueId,
    pub installation: Secret,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Register {
    pub installation: Secret,
    pub grant: Grant,
    pub hint_key: Secret,
    pub previous: Option<OpaqueId>,
    pub preferences: Preferences,
    pub relay_origin: String,
    /// A client may shorten the server's lease when its own token expires earlier.
    pub expires_at_ms: i64,
    pub foreground: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub proof: Proof,
    pub preferences: Preferences,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presence {
    pub proof: Proof,
    pub foreground: bool,
    /// Prevent a late background/foreground transition from overtaking a newer one.
    pub sequence: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolve {
    pub proof: Proof,
    pub receipt: OpaqueId,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationState {
    Active,
    Paused,
    Expired,
    InvalidAddress,
    Removed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub id: OpaqueId,
    pub state: RegistrationState,
    pub expires_at_ms: i64,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Destination {
    Reply { event_id: u64 },
    Bot { bot_id: BotId },
}
