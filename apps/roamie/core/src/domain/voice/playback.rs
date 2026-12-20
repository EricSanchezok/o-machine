// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bind playback to a live, readable channel row. Tool output never supplies speech content.

use super::{ChatSession, MAX_REPLY_CANDIDATES, Projection};
use crate::{
    Result, RoamieError,
    contract::{
        chat::{ChatMessage, ChatMessageRole, ChatPart},
        identifiers::{ChannelEventId, VoiceOperationId},
        machine::SessionId,
        voice::{
            SpeechPlaybackState, VoiceConversationState, VoiceEffect, VoiceInteractionMode,
            VoiceSnapshot,
        },
    },
};

impl ChatMessage {
    fn can_read_aloud(&self) -> bool {
        self.role == ChatMessageRole::Assistant
            && !self.interrupted
            && self
                .parts
                .iter()
                .any(|part| matches!(part, ChatPart::Text { text } if !text.trim().is_empty()))
    }
}

impl ChatSession {
    /// Manual playback also works for history and does not reopen the microphone.
    pub fn read_reply_aloud(
        &mut self,
        event_id: ChannelEventId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_current(session_id)?;
        self.environment.require_playback()?;
        let message = self
            .conversation
            .message(event_id)
            .ok_or(RoamieError::MessageNotFound)?;
        if self.voice.snapshot != VoiceSnapshot::default() || !message.can_read_aloud() {
            return Err(RoamieError::InvalidTransition);
        }
        let effect = self.begin_playback(event_id)?;
        self.advance_revision(Projection::Voice);
        Ok(effect)
    }

    pub(in crate::domain) fn remember_live_reply(&mut self, message: &ChatMessage) {
        if self.voice.waiting_for().is_none() || !message.can_read_aloud() {
            return;
        }
        if self.voice.live_replies.len() == MAX_REPLY_CANDIDATES {
            self.voice.live_replies.remove(0);
        }
        self.voice.live_replies.push(message.event_id);
    }

    pub(in crate::domain) fn confirm_voice_answer(
        &mut self,
        input: ChannelEventId,
        output: ChannelEventId,
    ) -> Result<Option<VoiceEffect>> {
        if self.voice.waiting_for().is_none() {
            return Ok(None);
        }
        if self.voice.confirmed_answers.len() == MAX_REPLY_CANDIDATES {
            self.voice.confirmed_answers.remove(0);
        }
        self.voice.confirmed_answers.push((input, output));
        self.try_play_live_reply()
    }

    /// Re-evaluate a live candidate when its local Ack or execution proof arrives late.
    /// An explicit reference to another input always rules out inferred attribution.
    pub(in crate::domain) fn try_play_live_reply(&mut self) -> Result<Option<VoiceEffect>> {
        let Some(input) = self
            .voice
            .waiting_for()
            .and_then(|id| self.conversation.event_id(id))
        else {
            return Ok(None);
        };
        let mut inferred = None;
        for &event_id in &self.voice.live_replies {
            let Some(row) = self.conversation.message(event_id) else {
                continue;
            };
            if row.reply_to == Some(input) {
                inferred = Some(event_id);
                break;
            }
            if row.reply_to.is_none() && self.voice.confirmed_answers.contains(&(input, event_id)) {
                inferred = Some(event_id);
            }
        }
        let Some(event_id) = inferred else {
            return Ok(None);
        };
        let effect = self.begin_playback(event_id)?;
        self.mark_updated(Projection::Voice);
        Ok(Some(effect))
    }

    fn begin_playback(&mut self, event_id: ChannelEventId) -> Result<VoiceEffect> {
        let operation_id = self.next_voice_operation()?;
        self.voice.live_replies.clear();
        self.voice.confirmed_answers.clear();
        self.voice.snapshot.conversation = VoiceConversationState::Idle;
        self.voice.snapshot.playback = SpeechPlaybackState::Playing {
            operation_id,
            event_id,
        };
        Ok(VoiceEffect::PlayReply {
            operation_id,
            event_id,
        })
    }

    /// Native output has already stopped and the detector retained the leading
    /// samples. The playback ID arbitrates with a concurrent natural completion.
    pub fn on_speech_during_playback(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_active(session_id)?;
        if self.voice.snapshot.mode != Some(VoiceInteractionMode::HandsFree) {
            return Err(RoamieError::StaleOperation);
        }
        let Some(
            effect @ VoiceEffect::StartCapture {
                operation_id: next, ..
            },
        ) = self.on_playback_finished(operation_id, session_id)?
        else {
            return Err(RoamieError::InvalidTransition);
        };
        self.on_speech_detected(next, session_id)?;
        Ok(effect)
    }

    pub fn on_playback_finished(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        self.require_active(session_id)?;
        let SpeechPlaybackState::Playing {
            operation_id: active,
            ..
        } = self.voice.snapshot.playback
        else {
            return Err(RoamieError::StaleOperation);
        };
        if active != operation_id {
            return Err(RoamieError::StaleOperation);
        }
        let effect = if let (Some(VoiceInteractionMode::HandsFree), Some(format)) =
            (self.voice.snapshot.mode, self.voice.snapshot.input_format)
        {
            Some(self.begin_capture(VoiceInteractionMode::HandsFree, format)?)
        } else {
            self.voice.reset();
            None
        };
        self.advance_revision(Projection::Voice);
        Ok(effect)
    }
}
