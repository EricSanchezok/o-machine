// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One-shot commands carry their original scope. Audio bytes take the durable media path.

use std::sync::Arc;

use super::{RuntimeResult, SessionHandle};
use crate::{
    RoamieError,
    capture::{CaptureMode, MicrophoneInput},
    contract::{
        delivery::MessageEnqueueReceipt,
        identifiers::{ChannelEventId, LocalMessageId, VoiceOperationId},
        machine::SessionId,
        voice::{
            VoiceCaptureState, VoiceEffect, VoiceInputFormat, VoiceInteractionMode, VoiceSnapshot,
        },
    },
    storage::StagedAttachment,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioRequest {
    pub session_id: SessionId,
    pub effect: VoiceEffect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceAction {
    Start {
        mode: VoiceInteractionMode,
        format: VoiceInputFormat,
    },
    SpeechDetected(VoiceOperationId),
    SpeechEnded(VoiceOperationId),
    Finish(VoiceOperationId),
    Play(ChannelEventId),
    PlaybackFinished(VoiceOperationId),
    ClearFailedOperation(VoiceOperationId),
    Failed(VoiceOperationId),
    Interrupt,
}

impl SessionHandle {
    /// Order a read with capture commands without cloning messages, quotes or attachments.
    pub async fn voice_snapshot(&self) -> RuntimeResult<VoiceSnapshot> {
        self.call(|session, _| Ok(session.stored.chat()?.voice_snapshot()))
            .await
    }

    /// Create and bind one `MicrophoneInput` to the active `Listening` capture operation.
    /// Hands-free transcription consumes this session-owned input without round-tripping
    /// raw capture handles across FFI.
    pub async fn open_capture(
        &self,
        operation: VoiceOperationId,
        mode: CaptureMode,
    ) -> RuntimeResult<Arc<MicrophoneInput>> {
        self.call(move |session, _| {
            let voice = session.stored.chat()?.voice_snapshot();
            let expected_mode = match mode {
                CaptureMode::Hold => VoiceInteractionMode::PushToTalk,
                CaptureMode::HandsFree => VoiceInteractionMode::HandsFree,
            };
            if voice.mode != Some(expected_mode)
                || !matches!(
                    voice.capture,
                    VoiceCaptureState::Listening { operation_id, .. } if operation_id == operation
                )
            {
                return Err(RoamieError::StaleOperation.into());
            }
            session.discard_capture();
            let input = Arc::new(MicrophoneInput::new(mode));
            session.capture = Some((operation, Arc::clone(&input)));
            Ok(input)
        })
        .await
    }

    pub async fn voice(&self, action: VoiceAction) -> RuntimeResult<()> {
        self.call(move |session, resources| {
            let id = &session.id;
            let effect = resources
                .store
                .transition(&mut session.stored, |chat| match action {
                    VoiceAction::Start { mode, format } => {
                        chat.start_voice_capture(mode, format, id).map(Some)
                    }
                    VoiceAction::SpeechDetected(operation) => {
                        chat.on_speech_detected(operation, id).map(|()| None)
                    }
                    VoiceAction::SpeechEnded(operation) => chat.on_speech_ended(operation, id),
                    VoiceAction::Finish(operation) => {
                        chat.finish_voice_capture(operation, id).map(Some)
                    }
                    VoiceAction::Play(event) => chat.read_reply_aloud(event, id).map(Some),
                    VoiceAction::PlaybackFinished(operation) => {
                        chat.on_playback_finished(operation, id).map(|()| None)
                    }
                    VoiceAction::ClearFailedOperation(operation) => {
                        chat.clear_failed_operation(operation, id).map(|()| None)
                    }
                    VoiceAction::Failed(operation) => {
                        chat.on_voice_operation_failed(operation, id).map(|()| None)
                    }
                    VoiceAction::Interrupt => chat.interrupt_voice(id),
                })?;
            if matches!(action, VoiceAction::Failed(_)) {
                session.discard_capture();
            }
            session.emit_voice_effect(resources, effect);
            Ok(())
        })
        .await
    }

    pub async fn submit_transcript(
        &self,
        operation: VoiceOperationId,
        message: LocalMessageId,
        text: String,
    ) -> RuntimeResult<MessageEnqueueReceipt> {
        self.call(move |session, resources| {
            let receipt = session.admit_outbox(|stored, id| {
                Ok(resources.store.transition(stored, |chat| {
                    chat.submit_transcript(operation, message, text, id)
                })?)
            })?;
            session.discard_capture();
            Ok(receipt)
        })
        .await
    }

    pub async fn submit_recording(
        &self,
        operation: VoiceOperationId,
        recording: StagedAttachment,
    ) -> RuntimeResult<MessageEnqueueReceipt> {
        self.call(move |session, resources| {
            let message = recording.local_message_id;
            let attachment = recording.attachment_id;
            let receipt = session.admit_outbox(|stored, id| {
                Ok(resources
                    .store
                    .transition_with_media(stored, &[recording], |chat| {
                        chat.submit_recording(operation, message, attachment, id)
                    })?)
            })?;
            session.discard_capture();
            Ok(receipt)
        })
        .await
    }
}
