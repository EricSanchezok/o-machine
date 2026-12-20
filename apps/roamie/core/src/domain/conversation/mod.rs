// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Channel rows and delivery indexes form a single consistency boundary. Only this module
//! mutates them, including when hydrating from disk or retiring an optimistic row.

mod bindings;
mod delivery;
mod frames;
mod history;
mod recovery;

use std::collections::BTreeMap;

use indexmap::IndexMap;

use crate::contract::{
    chat::{ChatMessage, HistoryProgress},
    connection::SynchronizationState,
    delivery::{MessageDeliveryState, OutboxEntry},
    identifiers::{ChannelEventId, LocalMessageId},
};

use super::ChatSession;
use bindings::MessageBindings;

pub(super) struct ConversationState {
    messages: BTreeMap<ChannelEventId, ChatMessage>,
    outbox: IndexMap<LocalMessageId, OutboxEntry>,
    progress: HistoryProgress,
    bindings: MessageBindings,
    has_unresolved_attempt: bool,
    reconnect_required: bool,
}

impl Default for ConversationState {
    fn default() -> Self {
        Self {
            messages: BTreeMap::new(),
            outbox: IndexMap::new(),
            progress: HistoryProgress {
                last_seen_event_id: None,
                last_synchronized_event_id: None,
                oldest_loaded_event_id: None,
                earlier_page: None,
                synchronization: SynchronizationState::Pending,
            },
            bindings: MessageBindings::default(),
            has_unresolved_attempt: false,
            reconnect_required: false,
        }
    }
}

impl ConversationState {
    pub(super) fn event_id(&self, local_id: LocalMessageId) -> Option<ChannelEventId> {
        self.bindings.event_id(local_id)
    }

    pub(super) fn message(&self, id: ChannelEventId) -> Option<&ChatMessage> {
        self.messages.get(&id)
    }

    fn record_observation(&mut self, id: ChannelEventId) {
        self.progress.last_seen_event_id = self.progress.last_seen_event_id.max(Some(id));
    }

    fn mark_in_flight_unknown(&mut self) -> bool {
        let mut changed = false;
        for entry in self.outbox.values_mut() {
            if entry.delivery == MessageDeliveryState::Sending {
                entry.delivery = MessageDeliveryState::OutcomeUnknown;
                changed = true;
            }
        }
        self.has_unresolved_attempt |= changed;
        changed
    }

    pub(super) fn connection_lost(&mut self) -> bool {
        let changed = self.mark_in_flight_unknown()
            || self.progress.synchronization != SynchronizationState::Pending;
        self.progress.synchronization = SynchronizationState::Pending;
        changed
    }

    pub(super) fn start_connection(&mut self) {
        self.connection_lost();
        self.has_unresolved_attempt = false;
        self.reconnect_required = false;
    }
}

impl ChatSession {
    pub const fn history_progress(&self) -> HistoryProgress {
        self.conversation.progress
    }

    /// Borrow the loaded history in channel order. Readers can take a window from either end.
    pub fn messages(&self) -> impl DoubleEndedIterator<Item = &ChatMessage> + ExactSizeIterator {
        self.conversation.messages.values()
    }

    pub(crate) fn loaded_message(&self, id: ChannelEventId) -> Option<&ChatMessage> {
        self.conversation.message(id)
    }

    pub fn outbox_entries(
        &self,
    ) -> impl DoubleEndedIterator<Item = &OutboxEntry> + ExactSizeIterator {
        self.conversation.outbox.values()
    }

    /// A fresh session generation is required after an unkeyed failure with uncertain ownership.
    pub const fn delivery_requires_reconnect(&self) -> bool {
        self.conversation.reconnect_required
    }
}
