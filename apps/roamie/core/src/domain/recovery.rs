// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rebuild from durable facts only. The caller supplies a fresh authenticated session and
//! independently hydrates the visible history window from its committed cache.

use super::ChatSession;
use crate::{
    Result, RoamieError,
    contract::{
        blob::MessageAttachment,
        connection::SessionEnvironment,
        delivery::{ChannelRecovery, MessageDeliveryState, OutboxEntry},
        identifiers::ChannelEventId,
        machine::SessionId,
    },
};

impl ChatSession {
    pub fn recovery_state(&self) -> ChannelRecovery {
        ChannelRecovery {
            channel: self.version.session_id.channel.clone(),
            last_synchronized_event_id: self.progress.last_synchronized_event_id,
            outbox: self.outbox.values().cloned().collect(),
        }
    }

    /// Validate the whole queue before exposing a session. No automatic network or audio effects.
    pub fn recover(
        state: ChannelRecovery,
        session_id: SessionId,
        environment: SessionEnvironment,
    ) -> Result<Self> {
        if state.channel != session_id.channel {
            return Err(RoamieError::ChannelMismatch);
        }
        environment.require_authenticated()?;
        let mut session = Self::new(session_id, environment);
        session.progress.last_seen_event_id = state.last_synchronized_event_id;
        session.progress.last_synchronized_event_id = state.last_synchronized_event_id;
        for mut entry in state.outbox {
            let local_id = entry.message.local_message_id;
            if let Some(event_id) = entry.recover_delivery()? {
                if session
                    .pending_event_owners
                    .insert(event_id, local_id)
                    .is_some()
                {
                    return Err(RoamieError::InvalidRecoveryState);
                }
                session.local_events.insert(local_id, event_id);
                session.progress.last_seen_event_id =
                    session.progress.last_seen_event_id.max(Some(event_id));
            }
            if session.outbox.insert(local_id, entry).is_some() {
                return Err(RoamieError::InvalidRecoveryState);
            }
        }
        Ok(session)
    }
}

impl OutboxEntry {
    fn recover_delivery(&mut self) -> Result<Option<ChannelEventId>> {
        self.message
            .content
            .validate_submission()
            .map_err(|_| RoamieError::InvalidRecoveryState)?;
        if self.delivery == MessageDeliveryState::Queued {
            return if self.attempts == 0 && self.observed_event_id.is_none() {
                Ok(None)
            } else {
                Err(RoamieError::InvalidRecoveryState)
            };
        }
        if self.attempts == 0
            || self
                .message
                .content
                .attachments
                .iter()
                .any(|attachment| matches!(attachment, MessageAttachment::Staged { .. }))
        {
            return Err(RoamieError::InvalidRecoveryState);
        }
        if let MessageDeliveryState::Acknowledged { event_id } = self.delivery {
            // Entries with both facts have already left the outbox.
            if self.observed_event_id.is_some() {
                return Err(RoamieError::InvalidRecoveryState);
            }
            return Ok(Some(event_id));
        }
        if self.delivery == MessageDeliveryState::Sending {
            self.delivery = MessageDeliveryState::OutcomeUnknown;
        }
        Ok(self.observed_event_id)
    }
}
