// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Subscribers compare scoped revisions and refresh the whole snapshot after a gap.

use super::{
    avatar::AvatarIntent, chat::ChatSnapshot, connection::SessionEnvironment, machine::SessionId,
    voice::VoiceSnapshot,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotVersion {
    pub session_id: SessionId,
    pub revision: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoamieEvent {
    SnapshotChanged { version: SnapshotVersion },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub version: SnapshotVersion,
    pub environment: SessionEnvironment,
    pub chat: ChatSnapshot,
    pub voice: VoiceSnapshot,
    pub avatar: AvatarIntent,
}
