// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Channel facts arrive through live delivery, historical replay and storage commits.
//! Only the last path advances recovery progress.

use std::collections::BTreeSet;

use proto::{
    event::{Event, EventKind, EventStream, Part},
    wire::DataServerFrame,
};

use super::ChatSession;
use crate::{
    Result, RoamieError,
    contract::{
        blob::UploadedBlob,
        chat::{ChatMessage, ChatMessageRole, ChatPart},
        connection::SynchronizationState,
        delivery::MessageDeliveryState,
        identifiers::{ChannelEventId, LocalMessageId},
        machine::SessionId,
        voice::{SpeechPlaybackState, VoiceConversationState, VoiceEffect},
    },
};

#[derive(Clone, Copy)]
enum PageOrigin {
    Replay,
    Committed { since: Option<ChannelEventId> },
}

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
                self.acknowledge_delivery(&idempotency_key, ChannelEventId::new(event_id)?)?;
            }
            DataServerFrame::Event { event } => {
                let message = self.project_channel_event(event)?;
                if self.messages.contains_key(&message.event_id) {
                    return Ok(None);
                }
                // A late duplicate may arrive after its original row left the in-memory window.
                let effect = if Some(message.event_id) > self.progress.last_synchronized_event_id {
                    self.offer_live_reply(&message)?
                } else {
                    None
                };
                self.insert_message(message);
                self.changed();
                return Ok(effect);
            }
            DataServerFrame::Sync { events, has_more } => {
                self.merge_history(events, has_more, PageOrigin::Replay)?;
            }
            DataServerFrame::Stream { turn_id, frame } => {
                if self.apply_trajectory_frame(turn_id, frame)? {
                    self.changed();
                }
            }
        }
        Ok(None)
    }

    /// Called by the storage owner only after the ordered page and its cursor commit together.
    /// The caller retains the original request base. Channel IDs can have gaps.
    pub fn apply_committed_page(
        &mut self,
        since: Option<ChannelEventId>,
        events: Vec<Event>,
        has_more: bool,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        if since != self.progress.last_synchronized_event_id {
            return Err(RoamieError::InvalidHistoryPage);
        }
        self.merge_history(events, has_more, PageOrigin::Committed { since })
    }

    /// Release recoverable rows under memory pressure. Keep the newest `retain_latest` rows,
    /// all uncommitted observations, outstanding deliveries and active voice references.
    pub fn trim_synchronized_history(
        &mut self,
        retain_latest: usize,
        session_id: &SessionId,
    ) -> Result<usize> {
        self.require_current(session_id)?;
        let Some(committed) = self.progress.last_synchronized_event_id else {
            return Ok(0);
        };
        let loaded = self.messages.len();
        if loaded <= retain_latest {
            return Ok(0);
        }
        let playing = match self.voice.playback {
            SpeechPlaybackState::Playing { event_id, .. } => Some(event_id),
            SpeechPlaybackState::Idle => None,
        };
        let waiting_for = match self.voice.conversation {
            VoiceConversationState::AwaitingReply { local_message_id } => Some(local_message_id),
            VoiceConversationState::Idle => None,
        };
        // BTreeMap visits rows in event order. No copy of the transcript is needed for eviction.
        let mut remaining = loaded;
        self.messages.retain(|event_id, message| {
            remaining -= 1;
            if remaining < retain_latest || *event_id > committed || Some(*event_id) == playing {
                return true;
            }
            if let Some(local_id) = message.local_message_id {
                if Some(local_id) == waiting_for || self.outbox.contains_key(&local_id) {
                    return true;
                }
                self.local_events.remove(&local_id);
            }
            false
        });
        let removed = loaded - self.messages.len();
        if removed > 0 {
            self.progress.oldest_loaded_event_id =
                self.messages.first_key_value().map(|(id, _)| *id);
            self.changed();
        }
        Ok(removed)
    }

    fn merge_history(
        &mut self,
        events: Vec<Event>,
        has_more: bool,
        origin: PageOrigin,
    ) -> Result<()> {
        if has_more && events.is_empty() {
            return Err(RoamieError::InvalidHistoryPage);
        }
        let mut previous = match origin {
            PageOrigin::Replay => None,
            PageOrigin::Committed { since } => since,
        };
        let mut local_ids = BTreeSet::new();
        let mut additions = Vec::new();
        // Validate the complete page, including intra-page conflicts, before changing any state.
        for event in events {
            let message = self.project_channel_event(event)?;
            if Some(message.event_id) <= previous
                || message
                    .local_message_id
                    .is_some_and(|id| !local_ids.insert(id))
            {
                return Err(RoamieError::InvalidHistoryPage);
            }
            previous = Some(message.event_id);
            if !self.messages.contains_key(&message.event_id) {
                additions.push(message);
            }
        }
        let old_progress = self.progress;
        let has_additions = !additions.is_empty();
        for message in additions {
            self.insert_message(message);
        }
        if matches!(origin, PageOrigin::Committed { .. }) {
            self.progress.last_synchronized_event_id = previous;
            self.progress.synchronization = if has_more {
                SynchronizationState::CatchingUp
            } else {
                SynchronizationState::Current
            };
        }
        if has_additions || old_progress != self.progress {
            self.changed();
        }
        Ok(())
    }

    fn project_channel_event(&self, event: Event) -> Result<ChatMessage> {
        let source_id = &self.version.session_id.channel.source_id;
        if !matches!(&event.stream, EventStream::Channel(id) if id == source_id) {
            return Err(RoamieError::ChannelMismatch);
        }
        let event_id = ChannelEventId::new(event.id)?;
        let reply_to = event.reply_to.map(ChannelEventId::new).transpose()?;
        if reply_to.is_some_and(|target| target >= event_id) {
            return Err(RoamieError::ConflictingEvent);
        }
        let (role, parts) = match event.kind {
            EventKind::User { parts } => (ChatMessageRole::User, parts),
            EventKind::Assistant(turn) => (ChatMessageRole::Assistant, turn.parts),
            EventKind::CapabilityResult { .. } => return Err(RoamieError::ConflictingEvent),
        };
        let acknowledged = self.pending_event_owners.get(&event_id).copied();
        let local_message_id = if role == ChatMessageRole::User {
            match event.idempotency_key.as_deref() {
                Some(key) => LocalMessageId::from_key(key),
                None => acknowledged.or_else(|| self.messages.get(&event_id)?.local_message_id),
            }
        } else {
            None
        };
        if acknowledged.is_some() && acknowledged != local_message_id {
            return Err(RoamieError::ConflictingEvent);
        }
        if let Some(id) = local_message_id {
            self.check_event_binding(id, event_id)?;
            if self
                .outbox
                .get(&id)
                .is_some_and(|entry| entry.attempts == 0)
            {
                return Err(RoamieError::ConflictingEvent);
            }
        }
        let message = ChatMessage {
            event_id,
            local_message_id,
            reply_to,
            role,
            interrupted: event.interrupted,
            created_at_ms: event.created_at,
            parts: parts
                .into_iter()
                .map(|part| match part {
                    Part::Text { text } => ChatPart::Text { text },
                    Part::Blob { id, mime, name } => ChatPart::Blob {
                        blob: UploadedBlob {
                            blob_id: id,
                            mime,
                            name,
                        },
                    },
                    Part::Data { .. } => ChatPart::Unsupported,
                })
                .collect(),
        };
        if self
            .messages
            .get(&event_id)
            .is_some_and(|known| known != &message)
        {
            return Err(RoamieError::ConflictingEvent);
        }
        Ok(message)
    }

    fn insert_message(&mut self, message: ChatMessage) {
        let event_id = message.event_id;
        if let Some(local_id) = message.local_message_id {
            self.pending_event_owners.remove(&event_id);
            self.local_events.insert(local_id, event_id);
            if let Some(entry) = self.outbox.get_mut(&local_id) {
                if matches!(entry.delivery, MessageDeliveryState::Acknowledged { .. }) {
                    self.outbox.shift_remove(&local_id);
                } else {
                    entry.observed_event_id = Some(event_id);
                }
            }
        }
        self.progress.last_seen_event_id = self.progress.last_seen_event_id.max(Some(event_id));
        self.progress.oldest_loaded_event_id = Some(
            self.progress
                .oldest_loaded_event_id
                .map_or(event_id, |oldest| oldest.min(event_id)),
        );
        self.messages.insert(event_id, message);
    }
}
