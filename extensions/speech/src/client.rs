// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod reading;
pub use reading::{ReadingMode, SpeechReader};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sdk::{GatewayError, OMachineClient};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    contract::{
        MAX_TRANSCRIPT_BYTES, MAX_VOICE_BYTES, PREVIEW, PreviewLanguage, PreviewRequest, RECOGNIZE,
        RECOGNIZE_PART, ReadingPart, RecognitionPart, RecognitionRequest, STATUS, SYNTHESIZE,
        SpeechStatus, SynthesisRequest, SynthesizedAudio, Transcript, valid_id,
        valid_synthesis_speed, valid_utterance,
    },
    wave,
};

/// Bound to one discovered Speech service. No fallback to a different machine or voice.
pub struct SpeechClient<'a> {
    client: &'a OMachineClient,
    namespace: &'a str,
}

impl<'a> SpeechClient<'a> {
    pub fn new(client: &'a OMachineClient, namespace: &'a str) -> sdk::Result<Self> {
        if !proto::permissions::is_valid_control_namespace(namespace) {
            return Err(GatewayError::Codec("invalid speech namespace".into()));
        }
        Ok(Self { client, namespace })
    }

    pub async fn status(&self) -> sdk::Result<SpeechStatus> {
        let status: SpeechStatus = self.call(STATUS, serde_json::json!({})).await?;
        if !status.is_valid() {
            return Err(GatewayError::Codec("invalid speech settings".into()));
        }
        Ok(status)
    }

    pub async fn recognize(&self, bytes: &[u8]) -> sdk::Result<String> {
        let wave_base64 = encode_capture(bytes)?;
        let reply: Transcript = self
            .call(RECOGNIZE, RecognitionRequest { wave_base64 })
            .await?;
        validate_transcript(reply)
    }

    /// Transcribe a recording part only while `revision` remains the loaded Speech configuration.
    /// Call only when the discovered service advertises `RECOGNIZE_PART`.
    pub async fn recognize_part(&self, bytes: &[u8], revision: u64) -> sdk::Result<String> {
        let wave_base64 = encode_capture(bytes)?;
        let reply: Transcript = self
            .call(
                RECOGNIZE_PART,
                RecognitionPart {
                    wave_base64,
                    revision,
                },
            )
            .await?;
        validate_transcript(reply)
    }

    pub async fn synthesize(
        &self,
        text: String,
        revision: u64,
        reading: Option<ReadingPart>,
    ) -> sdk::Result<Vec<u8>> {
        if !valid_utterance(&text) {
            return Err(GatewayError::Codec("invalid speech utterance".into()));
        }
        let audio: SynthesizedAudio = self
            .call(
                SYNTHESIZE,
                SynthesisRequest {
                    text,
                    revision,
                    reading,
                },
            )
            .await?;
        if audio.revision != revision || !valid_id(&audio.voice, MAX_VOICE_BYTES) {
            return Err(GatewayError::Codec("speech revision changed".into()));
        }
        playback(&audio.wave_base64)
    }

    pub async fn preview(
        &self,
        voice: String,
        language: PreviewLanguage,
        revision: u64,
        synthesis_speed: Option<f64>,
    ) -> sdk::Result<Vec<u8>> {
        if !valid_id(&voice, MAX_VOICE_BYTES) || !synthesis_speed.is_none_or(valid_synthesis_speed)
        {
            return Err(GatewayError::Codec("invalid speech preview".into()));
        }
        let audio: SynthesizedAudio = self
            .call(
                PREVIEW,
                PreviewRequest {
                    voice: voice.clone(),
                    language,
                    revision: Some(revision),
                    synthesis_speed,
                },
            )
            .await?;
        if audio.revision != revision || audio.voice != voice {
            return Err(GatewayError::Codec("speech preview changed".into()));
        }
        playback(&audio.wave_base64)
    }

    async fn call<T: DeserializeOwned>(
        &self,
        action: &str,
        payload: impl Serialize,
    ) -> sdk::Result<T> {
        let operation = format!("{}.{action}", self.namespace);
        let body = serde_json::to_value(payload)
            .map_err(|_| GatewayError::Codec("invalid speech request".into()))?;
        // A service can deny a single request on a valid connection. Preserve
        // the distinction from a gateway HTTP 401, which retires the pairing.
        let response = self.client.control(&operation, body).await?;
        if !response.ok {
            return Err(GatewayError::Control {
                op: operation,
                code: response.payload["code"]
                    .as_str()
                    .unwrap_or("control_error")
                    .to_owned(),
                message: "The speech service refused this request".into(),
                retryable: response.payload["retryable"].as_bool().unwrap_or(false),
            });
        }
        serde_json::from_value(response.payload)
            .map_err(|_| GatewayError::Codec("invalid speech response".into()))
    }
}

fn encode_capture(bytes: &[u8]) -> sdk::Result<String> {
    wave::check_capture(bytes).map_err(invalid_wave)?;
    Ok(STANDARD.encode(bytes))
}

fn validate_transcript(reply: Transcript) -> sdk::Result<String> {
    if reply.text.trim().is_empty() || reply.text.len() > MAX_TRANSCRIPT_BYTES {
        return Err(GatewayError::Codec("invalid speech transcript".into()));
    }
    Ok(reply.text)
}

fn playback(encoded: &str) -> sdk::Result<Vec<u8>> {
    let wave = wave::decode(encoded, wave::MAX_PLAYBACK_BYTES).map_err(invalid_wave)?;
    wave::check_playback(&wave).map_err(invalid_wave)?;
    Ok(wave)
}

fn invalid_wave(_: wave::InvalidWave) -> GatewayError {
    GatewayError::Codec("invalid speech audio".into())
}
