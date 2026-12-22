// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider data never crosses the mobile bridge. Read-aloud can access only the text
//! the voice state machine has already authorized for that operation.

use super::{
    RuntimeError, RuntimeResult, SessionHandle,
    extension::{instances, supervised_owner},
};
use crate::{
    RoamieError,
    contract::{
        chat::ChatPart,
        extension::ExtensionService,
        identifiers::VoiceOperationId,
        voice::{SpeechPlaybackState, SpeechRecognitionState},
    },
};
use om_ext_speech::{
    ACTIONS, INTERFACE, MAX_READING_PARTS, MAX_TEXT_CHARACTERS, PreviewLanguage, ReadingPart,
    SpeechClient,
};
use proto::ExtensionConfigPatchRequest;
use sdk::OMachineClient;
use serde::Serialize;

#[derive(Serialize)]
pub struct SpeechDirectory {
    pub instances: Vec<String>,
    pub selected: Option<SpeechProfile>,
}

#[derive(Serialize)]
pub struct SpeechProfile {
    pub namespace: String,
    pub configured: bool,
    pub voice: String,
    pub voices: Vec<String>,
    pub revision: String,
    pub saved_voice: Option<String>,
    pub saved_revision: Option<String>,
    pub provider: String,
    pub recognition_model: String,
    pub synthesis_model: String,
}

impl SessionHandle {
    pub async fn speech_directory(
        &self,
        preferred: Option<String>,
    ) -> RuntimeResult<SpeechDirectory> {
        self.control(|client| async move {
            let available = instances(&client, INTERFACE, &ACTIONS).await?;
            let service = match preferred {
                Some(name) => available.iter().find(|service| service.namespace == name),
                None if available.len() == 1 => available.first(),
                None => None,
            };
            let selected = if let Some(service) = service {
                Some(profile(&client, service).await?)
            } else {
                None
            };
            Ok(SpeechDirectory {
                instances: available
                    .into_iter()
                    .map(|service| service.namespace)
                    .collect(),
                selected,
            })
        })
        .await
    }

    pub async fn change_shared_voice(
        &self,
        namespace: String,
        expected_revision: u64,
        voice: String,
    ) -> RuntimeResult<SpeechProfile> {
        self.control(|client| async move {
            let service = require_service(&client, &namespace).await?;
            let owner = supervised_owner(&client, &service)
                .await?
                .ok_or(RuntimeError::PermissionDenied)?;
            let active = SpeechClient::new(&client, &namespace)?.status().await?;
            if !active.voices.contains(&voice) {
                return Err(RoamieError::InvalidTransition.into());
            }
            // ext.config.patch has no CAS. Reject known stale forms and re-read after the write.
            let before = client.extensions().config_get(owner.as_str()).await?;
            if before.extension_id != owner || before.revision != expected_revision {
                return Err(RoamieError::StaleOperation.into());
            }
            let patch = ExtensionConfigPatchRequest {
                id: owner,
                set: [("voice".into(), serde_json::Value::String(voice.clone()))].into(),
                unset: std::collections::BTreeSet::new(),
            };
            let saved = client.extensions().config_patch(&patch).await?;
            let current = profile(&client, &service).await?;
            if current.saved_revision.as_deref() != Some(saved.config.revision.to_string().as_str())
                || current.saved_voice.as_ref() != Some(&voice)
            {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok(current)
        })
        .await
    }

    pub async fn preview_voice(
        &self,
        namespace: String,
        voice: String,
        chinese: bool,
    ) -> RuntimeResult<Vec<u8>> {
        self.control(|client| async move {
            require_service(&client, &namespace).await?;
            let language = if chinese {
                PreviewLanguage::SimplifiedChinese
            } else {
                PreviewLanguage::En
            };
            Ok(SpeechClient::new(&client, &namespace)?
                .preview(voice, language)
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

async fn profile(
    client: &OMachineClient,
    service: &ExtensionService,
) -> RuntimeResult<SpeechProfile> {
    let status = SpeechClient::new(client, &service.namespace)?
        .status()
        .await?;
    let mut profile = SpeechProfile {
        namespace: service.namespace.clone(),
        voice: status.voice,
        voices: status.voices,
        revision: status.revision.to_string(),
        configured: status.configured,
        saved_voice: None,
        saved_revision: None,
        provider: status.provider,
        recognition_model: status.recognition_model,
        synthesis_model: status.synthesis_model,
    };
    if let Some(owner) = supervised_owner(client, service).await?
        && let Ok(config) = client.extensions().config_get(owner.as_str()).await
        && config.extension_id == owner
        && let Some(voice) = config
            .effective_values
            .get("voice")
            .and_then(serde_json::Value::as_str)
    {
        profile.saved_revision = Some(config.revision.to_string());
        profile.saved_voice = Some(voice.into());
    }
    Ok(profile)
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
