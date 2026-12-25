// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod progressive;

use std::sync::Arc;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use progressive::WaitingStreams;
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
    config::{self, Route, Synthesis},
    contract::{
        ACTIONS, INTERFACE, MAX_TEXT_CHARACTERS, PREVIEW, PreviewLanguage, PreviewRequest,
        RECOGNIZE, RECOGNIZE_PART, RecognitionPart, RecognitionRequest, STATUS, SYNTHESIZE,
        SYNTHESIZE_NEXT, SynthesisRequest, SynthesizedAudio, Transcript, valid_utterance,
    },
    providers::{PROVIDER_TIMEOUT, Providers},
    readings::ActiveReadings,
    wave,
};

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

pub struct SpeechService {
    source: Source,
    namespace: String,
    providers: Providers,
    permits: Arc<Semaphore>,
    waiting: WaitingStreams,
    readings: ActiveReadings,
}

impl SpeechService {
    pub fn new(source: Source) -> Result<Self> {
        let namespace = resolve_extension_control_namespace(&source.id, None, "speech")
            .map_err(ExtensionHandlerError::invalid_argument)?;
        Ok(Self {
            source,
            namespace,
            providers: Providers::new()?,
            permits: Arc::new(Semaphore::new(3)),
            waiting: WaitingStreams::default(),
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
        if namespace != self.namespace
            || !(ACTIONS.contains(&action) || matches!(action, SYNTHESIZE_NEXT | RECOGNIZE_PART))
        {
            return Err(ExtensionHandlerError::not_found("Unknown Speech operation"));
        }
        if action == STATUS {
            if payload != json!({}) {
                return Err(invalid_request());
            }
            return encode(config::status(config));
        }
        if action == SYNTHESIZE_NEXT {
            return self
                .synthesize_next(&actor.label(), decode(payload)?, config)
                .await;
        }
        let _permit = self
            .permits
            .try_acquire()
            .map_err(|_| ExtensionHandlerError::unavailable("Speech is busy"))?;
        tokio::time::timeout(
            PROVIDER_TIMEOUT,
            self.perform(action, payload, config, &actor.label()),
        )
        .await
        .map_err(|_| ExtensionHandlerError::unavailable("Speech request timed out"))?
    }

    async fn recognize(&self, encoded: &str, config: &ExtensionConfigSnapshot) -> Result<Value> {
        let bytes =
            wave::decode(encoded, wave::MAX_CAPTURE_BYTES).map_err(|_| invalid_request())?;
        wave::check_capture(&bytes).map_err(|_| invalid_request())?;
        let recognition = Route::recognition(config);
        let text = self
            .providers
            .recognize(recognition.connection()?, recognition.model, encoded, bytes)
            .await?;
        encode(Transcript { text })
    }

    async fn perform(
        &self,
        action: &str,
        payload: Value,
        config: &ExtensionConfigSnapshot,
        actor: &str,
    ) -> Result<Value> {
        let (bytes, voice, revision) = match action {
            RECOGNIZE | RECOGNIZE_PART => {
                let encoded = if action == RECOGNIZE_PART {
                    let part: RecognitionPart = decode(payload)?;
                    if part.revision != config.revision {
                        return Err(ExtensionHandlerError::new(
                            "revision_changed",
                            "Speech settings changed during recognition. Refresh Speech settings and try again.",
                        ));
                    }
                    part.wave_base64
                } else {
                    decode::<RecognitionRequest>(payload)?.wave_base64
                };
                return self.recognize(&encoded, config).await;
            }
            SYNTHESIZE => {
                let request: SynthesisRequest = decode(payload)?;
                if !valid_utterance(&request.text) {
                    return Err(invalid_request());
                }
                if let Some(reading) = &request.reading
                    && self.waiting.discard(actor, &reading.id)
                {
                    return Err(ExtensionHandlerError::new(
                        "revision_changed",
                        "Refresh Speech settings before continuing",
                    ));
                }
                let synthesis = Synthesis::resolve(config);
                let part = self.readings.begin_part(
                    actor,
                    request.reading,
                    request.revision,
                    config.revision,
                    synthesis.plan(),
                )?;
                let bytes = self
                    .providers
                    .synthesize(&part.plan, synthesis.route.connection()?.key, &request.text)
                    .await?;
                (bytes, part.complete()?, request.revision)
            }
            PREVIEW => {
                let request: PreviewRequest = decode(payload)?;
                let synthesis = Synthesis::resolve(config);
                if request
                    .revision
                    .is_some_and(|revision| revision != config.revision)
                {
                    return Err(ExtensionHandlerError::new(
                        "revision_changed",
                        "Refresh Speech settings before previewing",
                    ));
                }
                if !synthesis.voices.contains(&request.voice) {
                    return Err(invalid_request());
                }
                let mut plan = synthesis.plan()?;
                plan.voice = request.voice;
                if let Some(speed) = request.synthesis_speed {
                    if plan.speed.is_none() || !crate::valid_synthesis_speed(speed) {
                        return Err(invalid_request());
                    }
                    plan.speed = Some(speed);
                }
                let sample = match request.language {
                    PreviewLanguage::En => {
                        "Hello, this is how I will sound. What would you like to do today?"
                    }
                    PreviewLanguage::SimplifiedChinese => {
                        "你好，这是我的声音。今天我们一起做点什么呢？"
                    }
                };
                let bytes = self
                    .providers
                    .synthesize(&plan, synthesis.route.connection()?.key, sample)
                    .await?;
                (bytes, plan.voice, config.revision)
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
            "type": "object", "properties": properties,
            "required": keys, "additionalProperties": false
        })
    };
    let revision = json!({"type": "integer", "minimum": 0});
    let wave = json!({
        "type": "string", "maxLength": wave::MAX_CAPTURE_BYTES.div_ceil(3) * 4,
        "description": "Base64-encoded mono PCM16 WAVE at 16 kHz, 100 ms to 30 seconds."
    });
    let recognition = schema(&["wave_base64"], json!({"wave_base64": wave}));
    let part = schema(
        &["wave_base64", "revision"],
        json!({
            "wave_base64": wave,
            "revision": {"type": "integer", "minimum": 0, "description": "Loaded Speech revision selected before the first part."}
        }),
    );
    let mut reading = schema(
        &["id", "index", "count"],
        json!({
            "id": {"type": "string", "pattern": "^[0-9a-fA-F]{32}$", "description": "Fresh random identifier shared by every part of one reading."},
            "index": {"type": "integer", "minimum": 0, "maximum": crate::MAX_READING_PARTS - 1, "description": "Zero-based part in the reading."},
            "count": {"type": "integer", "minimum": 1, "maximum": crate::MAX_READING_PARTS, "description": "Total parts in the reading."}
        }),
    );
    reading["description"] = json!("The original reading identifier and part position.");
    let synthesis = schema(
        &["text", "revision"],
        json!({
            "text": {"type": "string", "minLength": 1, "maxLength": MAX_TEXT_CHARACTERS},
            "revision": revision,
            "reading": reading
        }),
    );
    let preview = schema(
        &["voice", "language"],
        json!({
            "voice": {"type": "string", "minLength": 1, "maxLength": crate::MAX_VOICE_BYTES},
            "language": {"type": "string", "enum": ["en", "zh-Hans"]},
            "revision": revision,
            "synthesis_speed": {
                "type": "number",
                "minimum": crate::MIN_SYNTHESIS_SPEED,
                "maximum": crate::MAX_SYNTHESIS_SPEED
            }
        }),
    );
    vec![
        ControlActionSpec::new(
            STATUS,
            "Inspect the loaded voice, revision, readiness and voice choices",
        )
        .with_input_schema(schema(&[], json!({}))),
        ControlActionSpec::new(
            RECOGNIZE,
            "Recognize at most 30 seconds of 16 kHz mono PCM16 WAVE",
        )
        .with_input_schema(recognition),
        ControlActionSpec::new(
            RECOGNIZE_PART,
            "Transcribe a recording part only while the selected settings remain active",
        )
        .with_input_schema(part),
        ControlActionSpec::new(
            SYNTHESIZE,
            "Synthesize one utterance using the loaded voice",
        )
        .with_input_schema(synthesis),
        ControlActionSpec::new(
            SYNTHESIZE_NEXT,
            "Read one audio block. Send text only for block zero of each part. While more is true request the next block with the returned revision. Never replay a lost request.",
        )
        .with_input_schema(schema(&["reading", "block"], json!({
            "reading": reading,
            "block": {"type": "integer", "minimum": 0, "maximum": crate::MAX_BLOCKS_PER_PART - 1, "description": "Zero-based audio block within this part."},
            "text": {"type": "string", "minLength": 1, "maxLength": MAX_TEXT_CHARACTERS, "description": "The part to read, only on block zero."},
            "revision": {"type": "integer", "minimum": 0, "description": "Loaded revision from the first response. Only the very first request may omit it."}
        }))),
        ControlActionSpec::new(PREVIEW, "Hear a sample without changing the shared voice")
            .with_input_schema(preview),
    ]
}
