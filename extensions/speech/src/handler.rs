// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::time::Duration;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use proto::{
    ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot, InterfaceContract, Value,
    actor::Actor, event::Source, permissions::resolve_extension_control_namespace,
    wire::ExtensionRegistration,
};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::Semaphore;

use crate::{
    contract::{
        ACTIONS, INTERFACE, MAX_TEXT_CHARACTERS, PREVIEW, PreviewLanguage, PreviewRequest,
        RECOGNIZE, RecognitionRequest, STATUS, SYNTHESIZE, SpeechStatus, SynthesisRequest,
        SynthesizedAudio, Transcript, valid_utterance,
    },
    provider::{DashScope, RECOGNITION_MODEL, SYNTHESIS_MODEL, VOICES},
    readings::ActiveReadings,
    wave,
};

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

pub struct SpeechService {
    source: Source,
    namespace: String,
    provider: DashScope,
    permits: Semaphore,
    readings: ActiveReadings,
}

impl SpeechService {
    pub fn new(source: Source) -> Result<Self> {
        let namespace = resolve_extension_control_namespace(&source.id, None, "speech")
            .map_err(ExtensionHandlerError::invalid_argument)?;
        Ok(Self {
            source,
            namespace,
            provider: DashScope::new()?,
            permits: Semaphore::new(3),
            readings: ActiveReadings::default(),
        })
    }

    pub fn registration(&self) -> ExtensionRegistration {
        let mut service = ControlServiceSpec::new(&self.namespace)
            .with_description(
                "Speech recognition, shared voice synthesis and non-mutating previews",
            )
            .with_actions(actions());
        service.interface = InterfaceContract::parse(INTERFACE).ok();
        ExtensionRegistration::new(self.source.clone())
            .with_name("Speech")
            .with_description(env!("CARGO_PKG_DESCRIPTION"))
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_control_services(vec![service])
    }

    pub async fn handle_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        actor: Option<&Actor>,
        config: &ExtensionConfigSnapshot,
    ) -> Result<Value> {
        let Some(actor @ (Actor::Control { .. } | Actor::Extension { .. })) = actor else {
            return Err(ExtensionHandlerError::unauthorized(
                "Speech requires authenticated Control access",
            ));
        };
        if namespace != self.namespace || !ACTIONS.contains(&action) {
            return Err(ExtensionHandlerError::not_found("Unknown Speech operation"));
        }
        let voice = config
            .values
            .get("voice")
            .map_or(Some(VOICES[0]), Value::as_str)
            .filter(|voice| VOICES.contains(voice))
            .ok_or_else(|| {
                ExtensionHandlerError::invalid_argument("Choose a supported shared voice")
            })?;
        let key = config
            .secrets
            .get("api_key")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        if action == STATUS {
            if payload != json!({}) {
                return Err(invalid_request());
            }
            return encode(SpeechStatus {
                configured: key.is_some(),
                revision: config.revision,
                voice: voice.to_owned(),
                voices: VOICES.map(String::from).to_vec(),
                provider: "DashScope".into(),
                recognition_model: RECOGNITION_MODEL.into(),
                synthesis_model: SYNTHESIS_MODEL.into(),
            });
        }
        let key = key.ok_or_else(|| {
            ExtensionHandlerError::new("not_configured", "Set the Speech API key in OMS")
        })?;
        let _permit = self
            .permits
            .try_acquire()
            .map_err(|_| ExtensionHandlerError::unavailable("Speech is busy"))?;
        tokio::time::timeout(
            Duration::from_secs(28),
            self.perform(action, payload, key, voice, config.revision, &actor.label()),
        )
        .await
        .map_err(|_| ExtensionHandlerError::unavailable("Speech request timed out"))?
    }

    async fn perform(
        &self,
        action: &str,
        payload: Value,
        key: &str,
        voice: &str,
        revision: u64,
        actor: &str,
    ) -> Result<Value> {
        let (bytes, voice, revision) = match action {
            RECOGNIZE => {
                let request: RecognitionRequest = decode(payload)?;
                let bytes = wave::decode(&request.wave_base64, wave::MAX_CAPTURE_BYTES)
                    .map_err(|_| invalid_request())?;
                wave::check_capture(&bytes).map_err(|_| invalid_request())?;
                let text = self.provider.recognize(key, &request.wave_base64).await?;
                return encode(Transcript { text });
            }
            SYNTHESIZE => {
                let request: SynthesisRequest = decode(payload)?;
                if !valid_utterance(&request.text) {
                    return Err(invalid_request());
                }
                let selected = self.readings.select_voice(
                    actor,
                    request.reading,
                    request.revision,
                    revision,
                    voice,
                )?;
                let bytes = self
                    .provider
                    .synthesize(key, &selected.voice, &request.text)
                    .await?;
                (bytes, selected.complete()?, request.revision)
            }
            PREVIEW => {
                let request: PreviewRequest = decode(payload)?;
                if !VOICES.contains(&request.voice.as_str()) {
                    return Err(invalid_request());
                }
                let sample = match request.language {
                    PreviewLanguage::En => {
                        "Hello, this is how I will sound. What would you like to do today?"
                    }
                    PreviewLanguage::SimplifiedChinese => {
                        "你好，这是我的声音。今天我们一起做点什么呢？"
                    }
                };
                (
                    self.provider
                        .synthesize(key, &request.voice, sample)
                        .await?,
                    request.voice,
                    revision,
                )
            }
            _ => return Err(invalid_request()),
        };
        encode(SynthesizedAudio {
            wave_base64: STANDARD.encode(bytes),
            voice,
            revision,
        })
    }
}

#[async_trait]
impl ExtensionHandler for SpeechService {
    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> Result<Value> {
        let config = ctx.config();
        tokio::select! {
            biased;
            () = ctx.cancel().cancelled() => Err(ExtensionHandlerError::cancelled("Speech request cancelled")),
            result = self.handle_control(namespace, action, payload, ctx.actor(), &config) => result,
        }
    }
}

fn decode<T: DeserializeOwned>(payload: Value) -> Result<T> {
    serde_json::from_value(payload).map_err(|_| invalid_request())
}

fn encode(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|_| ExtensionHandlerError::new("codec", "Cannot encode Speech response"))
}

fn invalid_request() -> ExtensionHandlerError {
    ExtensionHandlerError::invalid_argument(
        "Invalid Speech request, check voice, utterance length and mono PCM16 audio",
    )
}

fn actions() -> Vec<ControlActionSpec> {
    let schema = |keys: &[&str], properties: Value| {
        json!({
            "type":"object", "properties":properties, "required":keys, "additionalProperties":false
        })
    };
    vec![
        ControlActionSpec::new(STATUS, "Inspect the loaded voice, revision, readiness and voice choices")
            .with_input_schema(schema(&[], json!({}))),
        ControlActionSpec::new(RECOGNIZE, "Recognize at most 30 seconds of 16 kHz mono PCM16 WAVE")
            .with_input_schema(schema(&["wave_base64"], json!({"wave_base64":{"type":"string","maxLength":wave::MAX_CAPTURE_BYTES.div_ceil(3)*4}}))),
        ControlActionSpec::new(SYNTHESIZE, "Synthesize one utterance using the loaded voice")
            .with_input_schema(schema(&["text", "revision"], json!({
                "text": {"type":"string", "minLength":1, "maxLength":MAX_TEXT_CHARACTERS},
                "revision": {"type":"integer", "minimum":0},
                "reading": schema(&["id","index","count"], json!({
                    "id": {"type":"string","pattern":"^[0-9a-fA-F]{32}$"},
                    "index": {"type":"integer", "minimum":0, "maximum":crate::MAX_READING_PARTS-1},
                    "count": {"type":"integer", "minimum":1, "maximum":crate::MAX_READING_PARTS}
                }))
            }))),
        ControlActionSpec::new(PREVIEW, "Hear a sample without changing the shared voice")
            .with_input_schema(schema(&["voice", "language"], json!({"voice":{"type":"string","enum":VOICES},"language":{"type":"string","enum":["en","zh-Hans"]}}))),
    ]
}
