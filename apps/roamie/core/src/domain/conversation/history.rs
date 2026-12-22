// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Channel facts arrive through live delivery, historical replay and storage commits.
//! Only the last path advances recovery progress.

use std::{
    collections::BTreeSet,
    ops::Bound::{Excluded, Unbounded},
};

use proto::event::{Event, EventKind, EventStream};

use super::super::{ChatSession, Projection};
use crate::{
    Result, RoamieError,
    contract::{
        chat::{ChatMessage, ChatMessageRole, ChatPart, EarlierPage, HistoryProgress},
        connection::SynchronizationState,
        delivery::{MessageDeliveryState, OutboxEntry},
        history::{CachedHistoryPage, PreparedHistoryPage},
        identifiers::{ChannelEventId, LocalMessageId},
        machine::SessionId,
        voice::{SpeechPlaybackState, VoiceConversationState},
    },
};

impl ChatSession {
    /// Validate and project before the storage transaction. Include rows that arrived live
    /// so the complete page can be written, even when nothing changes on screen.
    pub fn prepare_history_page(
        &self,
        since: Option<ChannelEventId>,
        events: Vec<Event>,
        has_more: bool,
        session_id: &SessionId,
    ) -> Result<PreparedHistoryPage> {
        self.require_active(session_id)?;
        if since != self.history_progress().last_synchronized_event_id {
            return Err(RoamieError::InvalidHistoryPage);
        }
        let messages = self.project_page(since, events, has_more)?;
        Ok(PreparedHistoryPage {
            session_id: session_id.clone(),
            since,
            messages,
            has_more,
        })
    }

    /// Publish after storage commits both the rows and the cursor against the original base.
    /// A reconnect, concurrent catch-up or conflicting observation invalidates stale work.
    pub fn apply_committed_page(&mut self, page: PreparedHistoryPage) -> Result<()> {
        self.require_active(&page.session_id)?;
        if page.since != self.history_progress().last_synchronized_event_id {
            return Err(RoamieError::InvalidHistoryPage);
        }
        for message in &page.messages {
            self.validate_row(message)?;
        }
        let mut progress = self.history_progress();
        progress.last_synchronized_event_id = page.next_cursor();
        progress.synchronization = if page.has_more {
            SynchronizationState::CatchingUp
        } else {
            SynchronizationState::Current
        };
        self.merge_validated_rows(page.messages, progress);
        Ok(())
    }

    /// Load the newest window or page backwards. Cached rows never move the sync cursor
    /// and cannot become live audio candidates.
    pub fn hydrate_cached_history(
        &mut self,
        page: CachedHistoryPage,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        if page.channel != session_id.channel {
            return Err(RoamieError::ChannelMismatch);
        }
        let committed = self.history_progress().last_synchronized_event_id;
        for message in &page.messages {
            if Some(message.event_id) > committed
                || page.before.is_some_and(|before| message.event_id >= before)
            {
                return Err(RoamieError::InvalidHistoryPage);
            }
            self.validate_row(message)?;
        }
        validate_order(None, &page.messages)?;
        let mut progress = self.history_progress();
        // An out-of-order page may add rows, but only a page adjoining the
        // contiguous tail may advance its boundary.
        let adjoining = match progress.earlier_page {
            None => page.before.is_none() && self.conversation.messages.is_empty(),
            Some(previous) => previous.before == page.before,
        };
        if page.has_earlier && page.messages.is_empty() {
            return Err(RoamieError::InvalidHistoryPage);
        }
        if adjoining {
            progress.earlier_page = if page.has_earlier {
                Some(EarlierPage {
                    before: page.messages.first().map(|first| first.event_id),
                })
            } else {
                None
            };
        }
        self.merge_validated_rows(page.messages, progress);
        Ok(())
    }

    /// Release recoverable rows under memory pressure. Keep the newest `retain_latest` rows,
    /// all uncommitted observations, outstanding deliveries and active voice references.
    pub fn trim_synchronized_history(
        &mut self,
        retain_latest: usize,
        session_id: &SessionId,
    ) -> Result<usize> {
        self.require_current(session_id)?;
        let Some(committed) = self.conversation.progress.last_synchronized_event_id else {
            return Ok(0);
        };
        let loaded = self.conversation.messages.len();
        if loaded <= retain_latest {
            return Ok(0);
        }
        let playing = match self.voice_snapshot().playback {
            SpeechPlaybackState::Playing { event_id, .. } => Some(event_id),
            SpeechPlaybackState::Idle => None,
        };
        let waiting_for = match self.voice_snapshot().conversation {
            VoiceConversationState::AwaitingReply { local_message_id } => Some(local_message_id),
            VoiceConversationState::Idle => None,
        };
        // BTreeMap visits rows in event order. No copy of the transcript is needed for eviction.
        let mut remaining = loaded;
        let mut last_evicted = None;
        self.conversation.messages.retain(|event_id, message| {
            remaining -= 1;
            if remaining < retain_latest || *event_id > committed || Some(*event_id) == playing {
                return true;
            }
            if let Some(local_id) = message.local_message_id {
                if Some(local_id) == waiting_for || self.conversation.outbox.contains_key(&local_id)
                {
                    return true;
                }
                self.conversation.bindings.evict_loaded(local_id);
            }
            last_evicted = Some(*event_id);
            false
        });
        let removed = loaded - self.conversation.messages.len();
        if let Some(last_evicted) = last_evicted {
            // A playing reply or pending echo can survive below the gap.
            // Its id still belongs in oldest_loaded_event_id, not in the cursor.
            // Releasing an even older pin must not skip a pre-existing gap.
            let moved_boundary = match self.conversation.progress.earlier_page {
                None => true,
                Some(previous) => previous.before.is_some_and(|first| last_evicted >= first),
            };
            if moved_boundary {
                let before = self
                    .conversation
                    .messages
                    .range((Excluded(last_evicted), Unbounded))
                    .next()
                    .map(|(id, _)| *id);
                self.conversation.progress.earlier_page = Some(EarlierPage { before });
            }
            self.voice
                .retain_loaded_replies(|id| self.conversation.messages.contains_key(id));
            self.conversation.progress.oldest_loaded_event_id = self
                .conversation
                .messages
                .first_key_value()
                .map(|(id, _)| *id);
            self.advance_revision(Projection::Conversation);
        }
        Ok(removed)
    }

    /// Restore our own durable echoes above the cursor without granting live playback.
    pub(crate) fn restore_local_echoes(&mut self, messages: Vec<ChatMessage>) -> Result<()> {
        validate_order(
            self.history_progress().last_synchronized_event_id,
            &messages,
        )?;
        for message in &messages {
            if message.local_message_id.is_none() {
                return Err(RoamieError::InvalidRecoveryState);
            }
            self.validate_row(message)?;
        }
        self.merge_validated_rows(messages, self.history_progress());
        Ok(())
    }

    pub(crate) fn projected_echo(&self, local_id: LocalMessageId) -> Option<&ChatMessage> {
        self.conversation
            .message(self.conversation.event_id(local_id)?)
    }

    pub(super) fn project_page(
        &self,
        since: Option<ChannelEventId>,
        events: Vec<Event>,
        has_more: bool,
    ) -> Result<Vec<ChatMessage>> {
        if has_more && events.is_empty() {
            return Err(RoamieError::InvalidHistoryPage);
        }
        let rows = events
            .into_iter()
            .map(|event| self.project_channel_event(event))
            .collect::<Result<Vec<_>>>()?;
        validate_order(since, &rows)?;
        Ok(rows)
    }

    pub(super) fn merge_validated_rows(
        &mut self,
        messages: Vec<ChatMessage>,
        progress: HistoryProgress,
    ) {
        let previous = self.history_progress();
        self.conversation.progress = progress;
        let loaded = self.conversation.messages.len();
        for message in messages {
            if !self.conversation.messages.contains_key(&message.event_id) {
                self.insert_message(message);
            }
        }
        if previous != self.history_progress() || loaded != self.conversation.messages.len() {
            self.advance_revision(Projection::Conversation);
        }
    }

    pub(super) fn project_channel_event(&self, mut event: Event) -> Result<ChatMessage> {
        let key = event.idempotency_key.take();
        let mut message =
            ChatMessage::from_channel_event(&self.version.session_id.channel.source_id, event)?;
        if message.role == ChatMessageRole::User {
            let event_id = message.event_id;
            message.local_message_id = match key {
                Some(key) => LocalMessageId::from_key(&key),
                None => self
                    .conversation
                    .bindings
                    .unloaded_owner(event_id)
                    .or_else(|| self.conversation.message(event_id)?.local_message_id),
            };
        }
        self.validate_row(&message)?;
        Ok(message)
    }

    fn validate_row(&self, message: &ChatMessage) -> Result<()> {
        let event_id = message.event_id;
        let local_message_id = message.local_message_id;
        if message.reply_to.is_some_and(|target| target >= event_id)
            || (message.role != ChatMessageRole::User && local_message_id.is_some())
            || self
                .conversation
                .messages
                .get(&event_id)
                .is_some_and(|known| known != message)
        {
            return Err(RoamieError::ConflictingEvent);
        }
        self.conversation
            .bindings
            .validate(event_id, local_message_id)?;
        if local_message_id
            .and_then(|id| self.conversation.outbox.get(&id))
            .is_some_and(|entry| entry.attempts == 0)
        {
            return Err(RoamieError::ConflictingEvent);
        }
        Ok(())
    }

    pub(super) fn insert_message(&mut self, message: ChatMessage) {
        let event_id = message.event_id;
        if let Some(local_id) = message.local_message_id {
            self.conversation.bindings.bind_loaded(local_id, event_id);
            if let Some(entry) = self.conversation.outbox.get_mut(&local_id)
                && entry.record_echo(event_id)
            {
                self.conversation.outbox.shift_remove(&local_id);
            }
        }
        self.conversation.record_observation(event_id);
        self.conversation.progress.oldest_loaded_event_id = Some(
            self.conversation
                .progress
                .oldest_loaded_event_id
                .map_or(event_id, |oldest| oldest.min(event_id)),
        );
        self.conversation.messages.insert(event_id, message);
    }
}

impl OutboxEntry {
    /// Both the history transaction and its in-memory publication use the same retirement rule.
    /// Returns true once the echo completes an acknowledged delivery.
    pub(crate) fn record_echo(&mut self, event_id: ChannelEventId) -> bool {
        if matches!(self.delivery, MessageDeliveryState::Acknowledged { .. }) {
            return true;
        }
        self.observed_event_id = Some(event_id);
        false
    }
}

fn validate_order(mut previous: Option<ChannelEventId>, messages: &[ChatMessage]) -> Result<()> {
    let mut local_ids = BTreeSet::new();
    for message in messages {
        if Some(message.event_id) <= previous
            || message
                .local_message_id
                .is_some_and(|id| !local_ids.insert(id))
        {
            return Err(RoamieError::InvalidHistoryPage);
        }
        previous = Some(message.event_id);
    }
    Ok(())
}

impl ChatMessage {
    /// Only the paired conversation can interpret an event's local delivery key.
    pub(crate) fn from_channel_event(source_id: &proto::SourceId, event: Event) -> Result<Self> {
        if !matches!(&event.stream, EventStream::Channel(id) if id == source_id) {
            return Err(RoamieError::ChannelMismatch);
        }
        let event_id = ChannelEventId::new(event.id)?;
        let reply_to = event.reply_to.map(ChannelEventId::new).transpose()?;
        let (role, parts) = match event.kind {
            EventKind::User { parts } => (ChatMessageRole::User, parts),
            EventKind::Assistant(turn) => (ChatMessageRole::Assistant, turn.parts),
            EventKind::CapabilityResult { .. } => return Err(RoamieError::ConflictingEvent),
        };
        if reply_to.is_some_and(|target| target >= event_id) {
            return Err(RoamieError::ConflictingEvent);
        }
        Ok(Self {
            event_id,
            local_message_id: None,
            reply_to,
            role,
            interrupted: event.interrupted,
            created_at_ms: event.created_at,
            parts: parts.into_iter().map(ChatPart::from).collect(),
        })
    }
}
