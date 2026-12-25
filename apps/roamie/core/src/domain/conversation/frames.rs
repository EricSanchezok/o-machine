// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Route SDK observations without attributing channel-wide failures to a trajectory.

use super::super::{ChatSession, Projection};
use crate::{
    Result,
    contract::{identifiers::ChannelEventId, machine::SessionId, voice::VoiceEffect},
};
use proto::{StreamFrame, wire::DataServerFrame};

impl ChatSession {
    /// An SDK Sync can be an unsolicited catch-up. It conveys no durable cursor or playback intent.
    pub fn apply_data_frame(
        &mut self,
        frame: DataServerFrame,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        self.require_active(session_id)?;
        match frame {
            DataServerFrame::Ack {
                idempotency_key,
                event_id,
            } => {
                if self.acknowledge_delivery(&idempotency_key, ChannelEventId::new(event_id)?)? {
                    return self.try_play_live_reply();
                }
            }
            DataServerFrame::Event { event } => {
                let message = self.project_channel_event(event)?;
                if self.conversation.messages.contains_key(&message.event_id) {
                    return Ok(None);
                }
                // An evicted row can arrive again. Only a new, live observation can authorize speech.
                if Some(message.event_id) > self.history_progress().last_synchronized_event_id {
                    self.remember_live_reply(&message);
                }
                self.insert_message(message);
                self.advance_revision(Projection::Conversation);
                return self.try_play_live_reply();
            }
            DataServerFrame::Sync { events, has_more } => {
                let messages = self.project_page(None, events, has_more)?;
                self.merge_validated_rows(messages, self.history_progress());
            }
            DataServerFrame::Stream {
                turn_id: 0,
                frame:
                    StreamFrame::Error {
                        code, retryable, ..
                    },
            } => {
                if let Some(stop) = self.handle_data_error(&code, retryable)? {
                    return Ok(Some(stop));
                }
                if self.delivery_requires_reconnect()
                    && self.voice_snapshot().mode
                        == Some(crate::contract::voice::VoiceInteractionMode::HandsFree)
                {
                    let effect = self.reset_voice_state();
                    self.mark_updated(Projection::Voice);
                    return Ok(effect);
                }
            }
            DataServerFrame::Stream { turn_id, frame } => {
                return self.apply_trajectory_frame(turn_id, frame);
            }
        }
        Ok(None)
    }
}
