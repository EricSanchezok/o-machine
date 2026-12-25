// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider credentials and URLs stay on OMS. Read-aloud can access only the text
//! the voice state machine has already authorized for that operation.

mod dictation;
mod phrases;
mod settings;
pub use dictation::{UtteranceOutcome, append_part_text};
pub use phrases::split_for_reading;
pub use settings::{SpeechDirectory, SpeechProfile};

use super::{RuntimeError, RuntimeResult, SessionHandle, extension::instances};
use crate::{
    RoamieError,
    contract::{
        chat::ChatPart,
        extension::ExtensionService,
        identifiers::VoiceOperationId,
        voice::{
            SpeechAvailability, SpeechPlaybackState, SpeechRecognitionState, VoiceInteractionMode,
        },
    },
};
use om_ext_speech::{
    ACTIONS, INTERFACE, PreviewLanguage, ReadingMode, SYNTHESIZE_NEXT, SpeechClient, SpeechReader,
    SpeechState,
};
use sdk::OMachineClient;

/// Runtime facts for opening the microphone or starting playback. Looking up a
/// target never needs permission to read the managed extension configuration.
pub struct SpeechTarget {
    pub namespace: String,
    pub revision: u64,
    pub recognition: SpeechAvailability,
    pub playback: SpeechAvailability,
}

fn availability(state: SpeechState) -> SpeechAvailability {
    if state == SpeechState::Configured {
        SpeechAvailability::OnlineOnly
    } else {
        SpeechAvailability::Unavailable
    }
}

fn select_service<'a>(
    services: &'a [ExtensionService],
    preferred: Option<&str>,
) -> Option<&'a ExtensionService> {
    match preferred {
        Some(name) => services.iter().find(|service| service.namespace == name),
        None if services.len() == 1 => services.first(),
        None => None,
    }
}

/// Single source of truth for transient Speech service/transport errors that can
/// be skipped during a live hands-free turn without ending the call.
pub(super) fn is_recoverable_hands_free_speech_error(error: RuntimeError) -> bool {
    matches!(
        error,
        RuntimeError::Refused
            | RuntimeError::TimedOut
            | RuntimeError::Interrupted
            | RuntimeError::AtCapacity
            | RuntimeError::Protocol
            | RuntimeError::Domain(RoamieError::SpeechUnavailable)
    )
}

impl SessionHandle {
    /// Recover from a playback error on an open hands-free call when the failure
    /// is a transient Speech error. Returns true if the failed playback was cleared
    /// and the call stays listening, or false if the error must terminate the call.
    pub async fn recover_failed_playback(
        &self,
        operation: VoiceOperationId,
        error: RuntimeError,
    ) -> RuntimeResult<bool> {
        if !is_recoverable_hands_free_speech_error(error) {
            return Ok(false);
        }
        self.call(move |session, resources| {
            resources.store.transition(&mut session.stored, |chat| {
                chat.clear_failed_operation(operation, &session.id)
            })?;
            Ok(true)
        })
        .await
    }

    pub async fn resolve_speech(&self, preferred: Option<String>) -> RuntimeResult<SpeechTarget> {
        self.control(|client| async move {
            let services = instances(&client, INTERFACE, &ACTIONS).await?;
            let service = select_service(&services, preferred.as_deref())
                .ok_or(RoamieError::SpeechUnavailable)?;
            let status = SpeechClient::new(&client, &service.namespace)?
                .status()
                .await?;
            Ok(SpeechTarget {
                namespace: service.namespace.clone(),
                revision: status.revision,
                recognition: availability(status.recognition_state),
                playback: availability(status.synthesis_state),
            })
        })
        .await
    }

    pub async fn preview_voice(
        &self,
        namespace: String,
        voice: String,
        chinese: bool,
        revision: u64,
        synthesis_speed: Option<f64>,
    ) -> RuntimeResult<Vec<u8>> {
        self.control(|client| async move {
            require_service(&client, &namespace).await?;
            let language = if chinese {
                PreviewLanguage::SimplifiedChinese
            } else {
                PreviewLanguage::En
            };
            Ok(SpeechClient::new(&client, &namespace)?
                .preview(voice, language, revision, synthesis_speed)
                .await?)
        })
        .await
    }

    pub async fn recognize_capture(
        &self,
        namespace: String,
        operation: VoiceOperationId,
        audio: Vec<u8>,
    ) -> RuntimeResult<String> {
        self.require_recognition(operation).await?;
        self.control(|client| async move {
            require_service(&client, &namespace).await?;
            Ok(SpeechClient::new(&client, &namespace)?
                .recognize(&audio)
                .await?)
        })
        .await
    }

    async fn require_recognition(&self, operation: VoiceOperationId) -> RuntimeResult<()> {
        self.call(move |session, _| {
            if session.stored.chat()?.voice_snapshot().recognition
                != (SpeechRecognitionState::Finalizing {
                    operation_id: operation,
                })
            {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok(())
        })
        .await
    }

    pub async fn prepare_reading(
        &self,
        namespace: String,
        operation: VoiceOperationId,
    ) -> RuntimeResult<SpeechReading> {
        let parts = self
            .call(move |session, _| {
                let chat = session.stored.chat()?;
                let voice = chat.voice_snapshot();
                let SpeechPlaybackState::Playing {
                    operation_id,
                    event_id,
                } = voice.playback
                else {
                    return Err(RoamieError::StaleOperation.into());
                };
                if operation_id != operation {
                    return Err(RoamieError::StaleOperation.into());
                }
                let message = chat
                    .messages()
                    .rev()
                    .find(|item| item.event_id == event_id)
                    .ok_or(RoamieError::MessageNotFound)?;
                let parts: Vec<_> = message
                    .parts
                    .iter()
                    .filter_map(|item| match item {
                        ChatPart::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect();
                Ok(parts)
            })
            .await?;
        let selected = &namespace;
        let mode = self
            .control(|client| async move {
                let service = require_service(&client, selected).await?;
                if service
                    .actions
                    .iter()
                    .any(|action| action == SYNTHESIZE_NEXT)
                {
                    return Ok(ReadingMode::Progressive);
                }
                let status = SpeechClient::new(&client, selected)?.status().await?;
                if status.synthesis_state != SpeechState::Configured {
                    return Err(RoamieError::SpeechUnavailable.into());
                }
                Ok(ReadingMode::WholeParts {
                    revision: status.revision,
                })
            })
            .await?;
        let hands_free = self
            .call(move |session, _| {
                let voice = session.stored.chat()?.voice_snapshot();
                if !matches!(
                    voice.playback,
                    SpeechPlaybackState::Playing { operation_id, .. } if operation_id == operation
                ) {
                    return Err(RoamieError::StaleOperation.into());
                }
                Ok(voice.mode == Some(VoiceInteractionMode::HandsFree))
            })
            .await?;
        let utterances = split_for_reading(&parts.join("\n"), mode)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| RuntimeError::RuntimeUnavailable)?;
        let reading_id = format!("{:032x}", u128::from_le_bytes(random));
        Ok(SpeechReading {
            session: self.clone(),
            operation,
            reader: SpeechReader::new(namespace, reading_id, utterances, mode)?,
            state: ReadingState::Active,
            hands_free,
        })
    }
}

async fn require_service(
    client: &OMachineClient,
    namespace: &str,
) -> RuntimeResult<ExtensionService> {
    instances(client, INTERFACE, &ACTIONS)
        .await?
        .into_iter()
        .find(|item| item.namespace == namespace)
        .ok_or(RoamieError::StaleOperation.into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadingState {
    Active,
    Completed,
    Retired,
}

/// A serial, operation-scoped reading. The device can pull audio for this
/// message only. The same session must still own the playback after each pull.
pub struct SpeechReading {
    session: SessionHandle,
    operation: VoiceOperationId,
    reader: SpeechReader,
    state: ReadingState,
    pub hands_free: bool,
}

impl SpeechReading {
    pub async fn next_wave(&mut self) -> RuntimeResult<Option<Vec<u8>>> {
        match self.state {
            ReadingState::Retired => return Err(RoamieError::OperationCancelled.into()),
            ReadingState::Completed => {
                self.require_playback().await?;
                return Ok(None);
            }
            ReadingState::Active => {}
        }
        // Mark retired before any `.await` so a dropped/aborted future or error
        // can never look like a completed reading on a subsequent pull.
        self.state = ReadingState::Retired;
        self.require_playback().await?;
        let reader = &mut self.reader;
        let wave = self
            .session
            .control(|client| async move { Ok(reader.next_wave(&client).await?) })
            .await?;
        self.require_playback().await?;
        self.state = if wave.is_none() || self.reader.is_finished() {
            ReadingState::Completed
        } else {
            ReadingState::Active
        };
        Ok(wave)
    }

    async fn require_playback(&self) -> RuntimeResult<()> {
        let operation = self.operation;
        self.session.call(move |session, _| {
            let playback = session.stored.chat()?.voice_snapshot().playback;
            if !matches!(playback, SpeechPlaybackState::Playing { operation_id, .. } if operation_id == operation) {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok(())
        }).await
    }
}
