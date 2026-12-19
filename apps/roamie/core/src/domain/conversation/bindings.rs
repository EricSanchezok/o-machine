// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep local-to-cloud bindings and their temporary reverse lookup consistent.
//! Once a row is loaded it is itself the reverse lookup.

use std::collections::BTreeMap;

use crate::{
    Result, RoamieError,
    contract::identifiers::{ChannelEventId, LocalMessageId},
};

#[derive(Default)]
pub(super) struct MessageBindings {
    event_id_by_local_id: BTreeMap<LocalMessageId, ChannelEventId>,
    unloaded_local_id_by_event_id: BTreeMap<ChannelEventId, LocalMessageId>,
}

impl MessageBindings {
    pub(super) fn event_id(&self, local_id: LocalMessageId) -> Option<ChannelEventId> {
        self.event_id_by_local_id.get(&local_id).copied()
    }

    pub(super) fn unloaded_owner(&self, event_id: ChannelEventId) -> Option<LocalMessageId> {
        self.unloaded_local_id_by_event_id.get(&event_id).copied()
    }

    pub(super) fn validate(
        &self,
        event_id: ChannelEventId,
        local_id: Option<LocalMessageId>,
    ) -> Result<()> {
        if self
            .unloaded_owner(event_id)
            .is_some_and(|known| Some(known) != local_id)
            || local_id
                .and_then(|id| self.event_id(id))
                .is_some_and(|known| known != event_id)
        {
            return Err(RoamieError::ConflictingEvent);
        }
        Ok(())
    }

    pub(super) fn bind_unloaded(&mut self, local_id: LocalMessageId, event_id: ChannelEventId) {
        self.event_id_by_local_id.insert(local_id, event_id);
        self.unloaded_local_id_by_event_id
            .insert(event_id, local_id);
    }

    pub(super) fn bind_loaded(&mut self, local_id: LocalMessageId, event_id: ChannelEventId) {
        self.event_id_by_local_id.insert(local_id, event_id);
        self.unloaded_local_id_by_event_id.remove(&event_id);
    }

    pub(super) fn evict_loaded(&mut self, local_id: LocalMessageId) {
        self.event_id_by_local_id.remove(&local_id);
    }
}
