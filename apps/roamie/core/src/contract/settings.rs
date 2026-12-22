// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cleanup requests have separate authority over cache, session and pairing data.

use super::machine::{ChannelIdentity, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CleanupRequest {
    /// Only recoverable media. Never includes staged files or outbox entries.
    ClearMediaCache {
        channel: ChannelIdentity,
    },
    EndSession {
        session_id: SessionId,
    },
    /// Removal must report pending work before any destructive action.
    RemovePairing {
        channel: ChannelIdentity,
    },
}
