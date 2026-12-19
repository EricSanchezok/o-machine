// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native callbacks are valid only for their original session, operation and phase.

use super::ChatSession;
use crate::{
    Result, RoamieError,
    contract::{
        blob::MessageAttachment,
        chat::{ChatMessage, ChatMessageRole, ChatPart, MessageDraft, SendMessageInput},
        connection::SessionEnvironment,
        identifiers::{ChannelEventId, LocalAttachmentId, LocalMessageId, VoiceOperationId},
        lifecycle::{ApplicationState, NetworkState},
        machine::SessionId,
        voice::{
            SpeechAvailability, SpeechPlaybackState, SpeechRecognitionState, VoiceCaptureState,
            VoiceConversationState, VoiceEffect, VoiceInputFormat, VoiceInteractionMode,
            VoiceSnapshot,
        },
    },
};

impl SpeechAvailability {
    fn require_available(self, network: NetworkState) -> Result<()> {
        match self {
            Self::Unavailable => Err(RoamieError::SpeechUnavailable),
            Self::OnlineOnly if network != NetworkState::Online => {
                Err(RoamieError::NetworkUnavailable)
            }
            _ => Ok(()),
        }
    }
}

impl SessionEnvironment {
    fn require_capture(self, mode: VoiceInteractionMode, format: VoiceInputFormat) -> Result<()> {
        self.require_writable_channel()?;
        if self.application != ApplicationState::Foreground {
            return Err(RoamieError::SpeechUnavailable);
        }
        if !self.device.voice.microphone_permitted {
            return Err(RoamieError::MicrophonePermissionDenied);
        }
        if mode == VoiceInteractionMode::HandsFree {
            self.require_delivery_connection()?;
            self.device.voice.playback.require_available(self.network)?;
        }
        match format {
            VoiceInputFormat::Dictation => self
                .device
                .voice
                .recognition
                .require_available(self.network),
            VoiceInputFormat::AudioMessage if !self.planes.control => {
                Err(RoamieError::SpeechUnavailable)
            }
            VoiceInputFormat::AudioMessage => Ok(()),
        }
    }

    fn require_playback(self) -> Result<()> {
        self.require_authenticated()?;
        if self.application != ApplicationState::Foreground {
            return Err(RoamieError::SpeechUnavailable);
        }
        self.device.voice.playback.require_available(self.network)
    }
}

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
    pub fn start_voice_capture(
        &mut self,
        mode: VoiceInteractionMode,
        format: VoiceInputFormat,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_current(session_id)?;
        if self.voice != VoiceSnapshot::default() {
            return Err(RoamieError::InvalidTransition);
        }
        let effect = self.begin_capture(mode, format)?;
        self.changed();
        Ok(effect)
    }

    fn begin_capture(
        &mut self,
        mode: VoiceInteractionMode,
        input_format: VoiceInputFormat,
    ) -> Result<VoiceEffect> {
        self.environment.require_capture(mode, input_format)?;
        let operation_id = self.next_voice_operation()?;
        self.voice = VoiceSnapshot {
            mode: Some(mode),
            input_format: Some(input_format),
            capture: VoiceCaptureState::Listening {
                operation_id,
                speech_detected: false,
            },
            ..VoiceSnapshot::default()
        };
        Ok(VoiceEffect::StartCapture {
            operation_id,
            input_format,
        })
    }

    fn next_voice_operation(&mut self) -> Result<VoiceOperationId> {
        self.last_voice_operation = self
            .last_voice_operation
            .checked_add(1)
            .ok_or(RoamieError::CounterExhausted)?;
        VoiceOperationId::new(self.last_voice_operation)
    }

    fn require_listening(
        &self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<bool> {
        self.require_active(session_id)?;
        match self.voice.capture {
            VoiceCaptureState::Listening {
                operation_id: current,
                speech_detected,
            } if current == operation_id => Ok(speech_detected),
            _ => Err(RoamieError::StaleOperation),
        }
    }

    pub fn speech_detected(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<()> {
        if !self.require_listening(operation_id, session_id)? {
            self.voice.capture = VoiceCaptureState::Listening {
                operation_id,
                speech_detected: true,
            };
            self.changed();
        }
        Ok(())
    }

    /// The native detector decides when silence has lasted long enough.
    pub fn speech_ended(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        if self.require_listening(operation_id, session_id)?
            && self.voice.mode == Some(VoiceInteractionMode::HandsFree)
        {
            return self
                .finish_voice_capture(operation_id, session_id)
                .map(Some);
        }
        Ok(None)
    }

    pub fn finish_voice_capture(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_listening(operation_id, session_id)?;
        let input_format = self
            .voice
            .input_format
            .ok_or(RoamieError::InvalidTransition)?;
        match input_format {
            VoiceInputFormat::Dictation => {
                self.voice.capture = VoiceCaptureState::Idle;
                self.voice.recognition = SpeechRecognitionState::Finalizing { operation_id };
            }
            VoiceInputFormat::AudioMessage => {
                self.voice.capture = VoiceCaptureState::StagingAudio { operation_id };
            }
        }
        self.changed();
        Ok(VoiceEffect::FinishCapture {
            operation_id,
            input_format,
        })
    }

    pub fn submit_transcript(
        &mut self,
        operation_id: VoiceOperationId,
        local_message_id: LocalMessageId,
        text: String,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_active(session_id)?;
        if self.voice.recognition != (SpeechRecognitionState::Finalizing { operation_id }) {
            return Err(RoamieError::StaleOperation);
        }
        self.submit_voice_message(
            local_message_id,
            MessageDraft {
                text,
                attachments: Vec::new(),
            },
            session_id,
        )
    }

    pub fn submit_recording(
        &mut self,
        operation_id: VoiceOperationId,
        local_message_id: LocalMessageId,
        attachment_id: LocalAttachmentId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_active(session_id)?;
        if self.voice.capture != (VoiceCaptureState::StagingAudio { operation_id }) {
            return Err(RoamieError::StaleOperation);
        }
        let draft = MessageDraft {
            text: String::new(),
            attachments: vec![MessageAttachment::Staged { attachment_id }],
        };
        self.submit_voice_message(local_message_id, draft, session_id)
    }

    fn submit_voice_message(
        &mut self,
        local_message_id: LocalMessageId,
        draft: MessageDraft,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        let receipt = self.enqueue_message(
            SendMessageInput {
                local_message_id,
                draft,
                reply_to: None,
            },
            session_id,
        )?;
        if self.voice.mode == Some(VoiceInteractionMode::HandsFree) {
            self.voice.capture = VoiceCaptureState::Idle;
            self.voice.recognition = SpeechRecognitionState::Idle;
            self.voice.conversation = VoiceConversationState::AwaitingReply { local_message_id };
        } else {
            self.voice = VoiceSnapshot::default();
        }
        Ok(VoiceEffect::MessageQueued { receipt })
    }

    /// Manual playback also works for history and does not reopen the microphone.
    pub fn read_reply_aloud(
        &mut self,
        event_id: ChannelEventId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_current(session_id)?;
        self.environment.require_playback()?;
        let message = self
            .messages
            .get(&event_id)
            .ok_or(RoamieError::MessageNotFound)?;
        if self.voice != VoiceSnapshot::default() || !message.can_read_aloud() {
            return Err(RoamieError::InvalidTransition);
        }
        let effect = self.begin_playback(event_id)?;
        self.changed();
        Ok(effect)
    }

    pub(super) fn offer_live_reply(
        &mut self,
        message: &ChatMessage,
    ) -> Result<Option<VoiceEffect>> {
        let VoiceConversationState::AwaitingReply { local_message_id } = self.voice.conversation
        else {
            return Ok(None);
        };
        // Never guess from arrival time, the only active turn, or a missing pair of IDs.
        let Some(trigger) = self.local_events.get(&local_message_id) else {
            return Ok(None);
        };
        if message.reply_to != Some(*trigger) || !message.can_read_aloud() {
            return Ok(None);
        }
        self.begin_playback(message.event_id).map(Some)
    }

    fn begin_playback(&mut self, event_id: ChannelEventId) -> Result<VoiceEffect> {
        let operation_id = self.next_voice_operation()?;
        self.voice.conversation = VoiceConversationState::Idle;
        self.voice.playback = SpeechPlaybackState::Playing {
            operation_id,
            event_id,
        };
        Ok(VoiceEffect::PlayReply {
            operation_id,
            event_id,
        })
    }

    pub fn playback_finished(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        self.require_active(session_id)?;
        let SpeechPlaybackState::Playing {
            operation_id: active,
            ..
        } = self.voice.playback
        else {
            return Err(RoamieError::StaleOperation);
        };
        if active != operation_id {
            return Err(RoamieError::StaleOperation);
        }
        let effect = if let (Some(VoiceInteractionMode::HandsFree), Some(format)) =
            (self.voice.mode, self.voice.input_format)
        {
            Some(self.begin_capture(VoiceInteractionMode::HandsFree, format)?)
        } else {
            self.voice = VoiceSnapshot::default();
            None
        };
        self.changed();
        Ok(effect)
    }

    /// A timer for an unanswered request may expire after a subsequent voice turn has started.
    pub fn expire_reply_wait(
        &mut self,
        local_message_id: LocalMessageId,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        if self.voice.conversation != (VoiceConversationState::AwaitingReply { local_message_id }) {
            return Err(RoamieError::StaleOperation);
        }
        self.voice = VoiceSnapshot::default();
        self.changed();
        Ok(())
    }

    /// Ignore delayed platform errors from capture, transcription or playback that already stopped.
    pub fn voice_operation_failed(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        let active = match self.voice.capture {
            VoiceCaptureState::Listening { operation_id, .. }
            | VoiceCaptureState::StagingAudio { operation_id } => Some(operation_id),
            VoiceCaptureState::Idle => match (self.voice.recognition, self.voice.playback) {
                (SpeechRecognitionState::Finalizing { operation_id }, _)
                | (_, SpeechPlaybackState::Playing { operation_id, .. }) => Some(operation_id),
                _ => None,
            },
        };
        if active != Some(operation_id) {
            return Err(RoamieError::StaleOperation);
        }
        self.voice = VoiceSnapshot::default();
        self.changed();
        Ok(())
    }

    /// Explicit user interruption ends the loop without retracting an already queued message.
    pub fn interrupt_voice(&mut self, session_id: &SessionId) -> Result<Option<VoiceEffect>> {
        self.require_current(session_id)?;
        let effect = self.interrupt_audio();
        if effect.is_some() {
            self.changed();
        }
        Ok(effect)
    }

    pub(super) fn interrupt_audio(&mut self) -> Option<VoiceEffect> {
        if self.voice == VoiceSnapshot::default() {
            return None;
        }
        self.voice = VoiceSnapshot::default();
        Some(VoiceEffect::StopAudio)
    }

    pub(super) fn stop_waiting_for(&mut self, id: LocalMessageId) {
        if self.voice.conversation
            == (VoiceConversationState::AwaitingReply {
                local_message_id: id,
            })
        {
            self.voice = VoiceSnapshot::default();
        }
    }

    pub(super) fn voice_is_supported(&self) -> bool {
        match (self.voice.mode, self.voice.input_format) {
            (Some(mode), Some(format)) => self.environment.require_capture(mode, format).is_ok(),
            _ if self.voice.playback != SpeechPlaybackState::Idle => {
                self.environment.require_playback().is_ok()
            }
            _ => true,
        }
    }
}
