// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One-shot commands carry their original scope. Audio bytes take the durable media path.

use super::{RuntimeResult, SessionHandle};
use crate::{
    contract::{
        delivery::MessageEnqueueReceipt,
        identifiers::{ChannelEventId, LocalMessageId, VoiceOperationId},
        machine::SessionId,
        voice::{VoiceEffect, VoiceInputFormat, VoiceInteractionMode, VoiceSnapshot},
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
    SpeechDuringPlayback(VoiceOperationId),
    PlaybackFinished(VoiceOperationId),
    ResumeListening(VoiceOperationId),
    Failed(VoiceOperationId),
    Interrupt,
}

impl SessionHandle {
    /// Order a read with capture commands without cloning messages, quotes or attachments.
    pub async fn voice_snapshot(&self) -> RuntimeResult<VoiceSnapshot> {
        self.call(|session, _| Ok(session.stored.chat()?.voice_snapshot()))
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
                    VoiceAction::SpeechDuringPlayback(operation) => {
                        chat.on_speech_during_playback(operation, id).map(Some)
                    }
                    VoiceAction::PlaybackFinished(operation) => {
                        chat.on_playback_finished(operation, id)
                    }
                    VoiceAction::ResumeListening(operation) => {
                        chat.resume_listening(operation, id).map(Some)
                    }
                    VoiceAction::Failed(operation) => {
                        chat.on_voice_operation_failed(operation, id).map(|()| None)
                    }
                    VoiceAction::Interrupt => chat.interrupt_voice(id),
                })?;
            resources.emit(id, effect);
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
            session.admit_outbox(|stored, id| {
                Ok(resources.store.transition(stored, |chat| {
                    chat.submit_transcript(operation, message, text, id)
                })?)
            })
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
            session.admit_outbox(|stored, id| {
                Ok(resources
                    .store
                    .transition_with_media(stored, &[recording], |chat| {
                        chat.submit_recording(operation, message, attachment, id)
                    })?)
            })
        })
        .await
    }
}
