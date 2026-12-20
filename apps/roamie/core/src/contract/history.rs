// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Storage exchanges only mobile projections. The storage owner versions the disk representation.

use serde::{Deserialize, Serialize};

use super::{
    chat::ChatMessage,
    identifiers::ChannelEventId,
    machine::{ChannelIdentity, SessionId},
};

/// Ascending rows from one channel. `before` is exclusive, or absent for the newest window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedHistoryPage {
    pub channel: ChannelIdentity,
    pub before: Option<ChannelEventId>,
    /// The store observed another committed row below this page.
    #[serde(default)]
    pub has_earlier: bool,
    pub messages: Vec<ChatMessage>,
}

/// A validated page for one compare-and-set transaction. Only the domain constructs this value.
/// Write all rows and the new cursor together. Drop it on rollback.
#[derive(Debug)]
#[must_use]
pub struct PreparedHistoryPage {
    pub(crate) session_id: SessionId,
    pub(crate) since: Option<ChannelEventId>,
    pub(crate) messages: Vec<ChatMessage>,
    pub(crate) has_more: bool,
}

impl PreparedHistoryPage {
    pub fn channel(&self) -> &ChannelIdentity {
        &self.session_id.channel
    }

    pub const fn previous_cursor(&self) -> Option<ChannelEventId> {
        self.since
    }

    pub fn next_cursor(&self) -> Option<ChannelEventId> {
        self.messages.last().map(|row| row.event_id).or(self.since)
    }

    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }
}
