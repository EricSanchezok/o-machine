// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A hands-free utterance is the unit of delivery. Each provider call
//! consumes only a bounded, completed piece of that utterance.

use super::{RuntimeError, RuntimeResult, SessionHandle, require_service};
use crate::{
    RoamieError,
    capture::MicrophoneInput,
    contract::identifiers::{LocalMessageId, VoiceOperationId},
};
use om_ext_speech::{RECOGNIZE_PART, SpeechClient, SpeechState};
use std::sync::Arc;

impl SessionHandle {
    /// Drain only endpoints acknowledged by the domain. A continuation can
    /// arrive while the provider is busy or while the native queue is catching up.
    /// False means the complete utterance was skipped after a recoverable error.
    pub async fn transcribe_utterance(
        &self,
        namespace: String,
        operation: VoiceOperationId,
        message: LocalMessageId,
        input: Arc<MicrophoneInput>,
    ) -> RuntimeResult<bool> {
        loop {
            self.require_recognition(operation).await?;
            let text = match self
                .recognize_utterance(&namespace, operation, &input)
                .await
            {
                Ok(text) => text,
                Err(
                    RuntimeError::Refused
                    | RuntimeError::TimedOut
                    | RuntimeError::Interrupted
                    | RuntimeError::AtCapacity
                    | RuntimeError::Protocol
                    | RuntimeError::Domain(
                        RoamieError::SpeechUnavailable | RoamieError::InvalidAttachment,
                    ),
                ) => {
                    return self
                        .call(move |session, resources| {
                            let count = session.stored.chat()?.queued_utterances();
                            resources.store.transition(&mut session.stored, |chat| {
                                chat.resume_listening(operation, &session.id)
                            })?;
                            input.reject_group(count)?;
                            Ok(false)
                        })
                        .await;
                }
                Err(error) => return Err(error),
            };
            let microphone = Arc::clone(&input);
            let more = self
                .call(move |session, resources| {
                    let busy = microphone.has_speech()?;
                    Ok(resources.store.transition(&mut session.stored, |chat| {
                        chat.accept_utterance(operation, message, &text, busy, &session.id)
                    })?)
                })
                .await?;
            if !more {
                return Ok(true);
            }
        }
    }

    async fn recognize_utterance(
        &self,
        namespace: &str,
        operation: VoiceOperationId,
        input: &MicrophoneInput,
    ) -> RuntimeResult<String> {
        let parts = input.take_utterance()?;
        self.control(|client| async move {
            let service = require_service(&client, namespace).await?;
            let speech = SpeechClient::new(&client, namespace)?;
            let revision = if parts.len() == 1 {
                None
            } else {
                if !service
                    .actions
                    .iter()
                    .any(|action| action == RECOGNIZE_PART)
                {
                    return Err(RoamieError::SpeechUnavailable.into());
                }
                let settings = speech.status().await?;
                if settings.recognition_state != SpeechState::Configured {
                    return Err(RoamieError::SpeechUnavailable.into());
                }
                Some(settings.revision)
            };
            let mut text = String::new();
            for part in parts {
                self.require_recognition(operation).await?;
                // Mute clears the input immediately, even before the runtime
                // processes its queued interruption.
                input.require_open()?;
                let result = speech.recognize_at(&part, revision).await?;
                let next = result.trim();
                // Keep genuine repetitions. The provider does not return word times.
                if text.ends_with(|c: char| c.is_ascii_alphanumeric())
                    && next.starts_with(|c: char| c.is_ascii_alphanumeric())
                {
                    text.push(' ');
                }
                text.push_str(next);
            }
            Ok(text)
        })
        .await
    }
}
