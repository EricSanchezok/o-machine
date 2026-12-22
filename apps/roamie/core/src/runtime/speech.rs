// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider credentials and URLs stay on OMS. Read-aloud can access only the text
//! the voice state machine has already authorized for that operation.

mod settings;
pub use settings::{SpeechDirectory, SpeechProfile};

use super::{RuntimeError, RuntimeResult, SessionHandle, extension::instances};
use crate::{
    RoamieError,
    contract::{
        chat::ChatPart,
        extension::ExtensionService,
        identifiers::VoiceOperationId,
        voice::{SpeechAvailability, SpeechPlaybackState, SpeechRecognitionState},
    },
};
use om_ext_speech::{
    ACTIONS, INTERFACE, MAX_READING_PARTS, MAX_TEXT_CHARACTERS, PreviewLanguage, ReadingPart,
    SpeechClient, SpeechState,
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

impl SessionHandle {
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
        self.call(move |session, _| {
            let voice = session.stored.chat()?.voice_snapshot();
            if voice.recognition
                != (SpeechRecognitionState::Finalizing {
                    operation_id: operation,
                })
            {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok(())
        })
        .await?;
        self.control(|client| async move {
            require_service(&client, &namespace).await?;
            Ok(SpeechClient::new(&client, &namespace)?
                .recognize(&audio)
                .await?)
        })
        .await
    }

    pub async fn prepare_reading(
        &self,
        namespace: String,
        operation: VoiceOperationId,
    ) -> RuntimeResult<SpeechReading> {
        let (parts, hands_free) = self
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
                Ok((
                    parts,
                    voice.mode == Some(crate::contract::voice::VoiceInteractionMode::HandsFree),
                ))
            })
            .await?;
        let utterances = split_for_reading(&parts.join("\n"))?;
        let (namespace, revision) = self
            .control(|client| async move {
                require_service(&client, &namespace).await?;
                let status = SpeechClient::new(&client, &namespace)?.status().await?;
                if status.synthesis_state != SpeechState::Configured {
                    return Err(RoamieError::SpeechUnavailable.into());
                }
                Ok((namespace, status.revision))
            })
            .await?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| RuntimeError::RuntimeUnavailable)?;
        Ok(SpeechReading {
            reading_id: format!("{:032x}", u128::from_le_bytes(random)),
            session: self.clone(),
            namespace,
            operation,
            revision,
            utterances,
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

/// An immutable, operation-scoped reading. The UI cannot pass arbitrary text for playback.
pub struct SpeechReading {
    reading_id: String,
    session: SessionHandle,
    namespace: String,
    operation: VoiceOperationId,
    revision: u64,
    utterances: Vec<String>,
    pub hands_free: bool,
}

impl SpeechReading {
    pub fn part_count(&self) -> usize {
        self.utterances.len()
    }

    pub async fn synthesize_part(&self, index: usize) -> RuntimeResult<Vec<u8>> {
        let text = self
            .utterances
            .get(index)
            .ok_or(RoamieError::InvalidTransition)?
            .clone();
        let operation = self.operation;
        self.session.call(move |session, _| {
            let playback = session.stored.chat()?.voice_snapshot().playback;
            if !matches!(playback, SpeechPlaybackState::Playing { operation_id, .. } if operation_id == operation) {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok(())
        }).await?;
        self.session
            .control(|client| async move {
                Ok(SpeechClient::new(&client, &self.namespace)?
                    .synthesize(
                        text,
                        self.revision,
                        Some(ReadingPart {
                            id: self.reading_id.clone(),
                            index,
                            count: self.part_count(),
                        }),
                    )
                    .await?)
            })
            .await
    }
}

/// Break on sentence boundaries, then words. Leave headroom for slower spoken Chinese.
/// Reject an oversized reading as a whole before any provider call.
pub fn split_for_reading(text: &str) -> RuntimeResult<Vec<String>> {
    let mut remaining = text.trim();
    let mut parts = Vec::new();
    while !remaining.is_empty() {
        if parts.len() == MAX_READING_PARTS {
            return Err(RuntimeError::AtCapacity);
        }
        let mut weight = 0;
        let mut end = 0;
        let mut sentence = None;
        let mut space = None;
        for (offset, character) in remaining.char_indices() {
            weight += if character.is_ascii() { 1 } else { 2 };
            if weight > MAX_TEXT_CHARACTERS {
                break;
            }
            end = offset + character.len_utf8();
            if matches!(character, '。' | '！' | '？' | '?' | '!' | '.' | '\n') {
                sentence = Some(end);
            } else if character.is_whitespace() || matches!(character, ',' | '，' | '、') {
                space = Some(end);
            }
        }
        if end < remaining.len() {
            end = sentence.or(space).unwrap_or(end);
        }
        parts.push(remaining[..end].trim().to_owned());
        remaining = remaining[end..].trim_start();
    }
    if parts.is_empty() {
        return Err(RoamieError::EmptyMessage.into());
    }
    Ok(parts)
}
