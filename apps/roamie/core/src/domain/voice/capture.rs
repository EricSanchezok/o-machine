// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capture, endpoint detection and submission share the same local delivery path as typing.

use super::{ChatSession, Projection};
use crate::{
    Result, RoamieError,
    contract::{
        blob::MessageAttachment,
        chat::{MessageDraft, SendMessageInput},
        delivery::MessageEnqueueReceipt,
        identifiers::{LocalAttachmentId, LocalMessageId, VoiceOperationId},
        machine::SessionId,
        voice::{
            SpeechPlaybackState, SpeechRecognitionState, UtteranceAcceptance, VoiceCaptureState,
            VoiceConversationState, VoiceEffect, VoiceInputFormat, VoiceInteractionMode,
            VoiceSnapshot,
        },
    },
};

impl ChatSession {
    pub fn start_voice_capture(
        &mut self,
        mode: VoiceInteractionMode,
        format: VoiceInputFormat,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_current(session_id)?;
        if self.voice.snapshot != VoiceSnapshot::default() {
            return Err(RoamieError::InvalidTransition);
        }
        let effect = self.begin_capture(mode, format)?;
        self.advance_revision(Projection::Voice);
        Ok(effect)
    }

    pub(super) fn begin_capture(
        &mut self,
        mode: VoiceInteractionMode,
        input_format: VoiceInputFormat,
    ) -> Result<VoiceEffect> {
        if mode == VoiceInteractionMode::HandsFree && input_format != VoiceInputFormat::Dictation {
            return Err(RoamieError::InvalidTransition);
        }
        if mode == VoiceInteractionMode::HandsFree && self.delivery_requires_reconnect() {
            return Err(RoamieError::DeliveryReconciliationRequired);
        }
        self.environment.require_capture(mode, input_format)?;
        let operation_id = self.next_voice_operation()?;
        self.voice.snapshot = VoiceSnapshot {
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

    fn require_listening(
        &self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<bool> {
        self.require_active(session_id)?;
        match self.voice.snapshot.capture {
            VoiceCaptureState::Listening {
                operation_id: current,
                speech_detected,
            } if current == operation_id => Ok(speech_detected),
            _ => Err(RoamieError::StaleOperation),
        }
    }

    pub fn on_speech_detected(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<()> {
        if !self.require_listening(operation_id, session_id)? {
            // Onset takes precedence even when the previous reply is still
            // queued for playback. It does not cancel a send or its trajectory.
            self.voice.clear_wait();
            self.voice.snapshot.playback = SpeechPlaybackState::Idle;
            self.voice.snapshot.capture = VoiceCaptureState::Listening {
                operation_id,
                speech_detected: true,
            };
            self.advance_revision(Projection::Voice);
        }
        Ok(())
    }

    /// The local Rust detector decides when silence has lasted long enough.
    pub fn on_speech_ended(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        if !self.require_listening(operation_id, session_id)?
            || self.voice.snapshot.mode != Some(VoiceInteractionMode::HandsFree)
        {
            return Ok(None);
        }
        let effect = if self.voice.snapshot.recognition == SpeechRecognitionState::Idle {
            let recognition = self.next_voice_operation()?;
            self.voice.snapshot.recognition = SpeechRecognitionState::Finalizing {
                operation_id: recognition,
            };
            Some(VoiceEffect::TranscribeUtterance {
                operation_id: recognition,
                capture_id: operation_id,
            })
        } else {
            self.voice.queued_utterances = self
                .voice
                .queued_utterances
                .checked_add(1)
                .ok_or(RoamieError::CounterExhausted)?;
            None
        };
        self.voice.snapshot.capture = VoiceCaptureState::Listening {
            operation_id,
            speech_detected: false,
        };
        self.advance_revision(Projection::Voice);
        Ok(effect)
    }

    pub fn finish_voice_capture(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_listening(operation_id, session_id)?;
        if self.voice.snapshot.mode != Some(VoiceInteractionMode::PushToTalk) {
            return Err(RoamieError::InvalidTransition);
        }
        let input_format = self
            .voice
            .snapshot
            .input_format
            .ok_or(RoamieError::InvalidTransition)?;
        match input_format {
            VoiceInputFormat::Dictation => {
                self.voice.snapshot.capture = VoiceCaptureState::Idle;
                self.voice.snapshot.recognition =
                    SpeechRecognitionState::Finalizing { operation_id };
            }
            VoiceInputFormat::AudioMessage => {
                self.voice.snapshot.capture = VoiceCaptureState::StagingAudio { operation_id };
            }
        }
        self.advance_revision(Projection::Voice);
        Ok(VoiceEffect::FinishCapture {
            operation_id,
            input_format,
        })
    }

    /// Accept one completed hands-free utterance transcript. Buffers the prefix
    /// while more utterances are queued or being spoken, and enqueues the complete
    /// group into the outbox once no continuation is active.
    pub fn accept_utterance(
        &mut self,
        operation_id: VoiceOperationId,
        message: LocalMessageId,
        text: &str,
        has_pending_speech: bool,
        session_id: &SessionId,
    ) -> Result<UtteranceAcceptance> {
        self.require_active(session_id)?;
        let state = self.voice.snapshot;
        if state.mode != Some(VoiceInteractionMode::HandsFree)
            || state.recognition != (SpeechRecognitionState::Finalizing { operation_id })
        {
            return Err(RoamieError::StaleOperation);
        }
        let piece = text.trim();
        if piece.is_empty() {
            return Err(RoamieError::EmptyMessage);
        }
        let mut transcript = self.voice.prefix.to_string();
        if !transcript.is_empty() {
            transcript.push('\n');
        }
        transcript.push_str(piece);
        if transcript.len() > om_ext_speech::MAX_TRANSCRIPT_BYTES * 8 {
            return Err(RoamieError::InvalidAttachment);
        }
        let more = self.voice.queued_utterances > 0;
        if more
            || has_pending_speech
            || matches!(
                state.capture,
                VoiceCaptureState::Listening {
                    speech_detected: true,
                    ..
                }
            )
        {
            self.voice.prefix = zeroize::Zeroizing::new(transcript);
            if more {
                self.voice.queued_utterances -= 1;
                self.advance_revision(Projection::Voice);
                Ok(UtteranceAcceptance::MoreQueued)
            } else {
                self.voice.snapshot.recognition = SpeechRecognitionState::Idle;
                self.advance_revision(Projection::Voice);
                Ok(UtteranceAcceptance::AwaitingContinuation)
            }
        } else {
            self.enqueue_transcript(message, transcript, session_id)?;
            Ok(UtteranceAcceptance::Enqueued)
        }
    }

    /// Submit a push-to-talk dictation transcript. Hands-free turns enter exclusively
    /// through `accept_utterance`.
    pub fn submit_transcript(
        &mut self,
        operation_id: VoiceOperationId,
        local_message_id: LocalMessageId,
        text: String,
        session_id: &SessionId,
    ) -> Result<MessageEnqueueReceipt> {
        self.require_active(session_id)?;
        if self.voice.snapshot.recognition != (SpeechRecognitionState::Finalizing { operation_id })
        {
            return Err(RoamieError::StaleOperation);
        }
        if self.voice.snapshot.mode != Some(VoiceInteractionMode::PushToTalk) {
            return Err(RoamieError::InvalidTransition);
        }
        self.enqueue_transcript(local_message_id, text, session_id)
    }

    fn enqueue_transcript(
        &mut self,
        local_message_id: LocalMessageId,
        text: String,
        session_id: &SessionId,
    ) -> Result<MessageEnqueueReceipt> {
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
    ) -> Result<MessageEnqueueReceipt> {
        self.require_active(session_id)?;
        if self.voice.snapshot.capture != (VoiceCaptureState::StagingAudio { operation_id }) {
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
    ) -> Result<MessageEnqueueReceipt> {
        let receipt = self.enqueue_message(
            SendMessageInput {
                priority: proto::Priority::High,
                local_message_id,
                draft,
                reply_to: None,
            },
            session_id,
        )?;
        if self.voice.snapshot.mode == Some(VoiceInteractionMode::HandsFree) {
            self.voice.clear_recognition();
            self.voice.snapshot.conversation =
                VoiceConversationState::AwaitingReply { local_message_id };
        } else {
            self.voice.reset();
        }
        self.mark_updated(Projection::Voice);
        Ok(receipt)
    }
}
