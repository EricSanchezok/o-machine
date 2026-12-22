// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve only the requested direction. Status can inspect a partial setup, and
//! a malformed voice or a missing synthesis key never disables dictation.

use std::collections::{BTreeMap, BTreeSet};

use proto::ExtensionConfigSnapshot;
use sdk::ExtensionHandlerError;
use serde_json::Value;

use crate::{
    MAX_MODEL_BYTES, MAX_VOICE_BYTES, MAX_VOICE_CHOICES, SpeechState, SpeechStatus,
    providers::{Connection, compatible, dashscope},
    route::{Destination, SynthesisPlan},
    valid_id, valid_synthesis_speed,
};

#[derive(Clone, Copy)]
enum Direction {
    Recognition,
    Synthesis,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    DashScope,
    OpenAiCompatible,
    Disabled,
    Unknown,
}

impl Provider {
    fn label(self) -> &'static str {
        match self {
            Self::DashScope => "DashScope",
            Self::OpenAiCompatible => "OpenAI-compatible",
            Self::Disabled | Self::Unknown => "",
        }
    }
}

pub(crate) struct Route<'a> {
    provider: Provider,
    pub model: &'a str,
    connection: Result<Connection<'a>, SpeechState>,
}

pub(crate) struct Synthesis<'a> {
    pub route: Route<'a>,
    pub voice: String,
    pub voices: Vec<String>,
    pub speed: Option<f64>,
}

pub(crate) fn status(snapshot: &ExtensionConfigSnapshot) -> SpeechStatus {
    let recognition = Route::recognition(snapshot);
    let synthesis = Synthesis::resolve(snapshot);
    let recognition_state = recognition.state();
    let synthesis_state = synthesis.route.state();
    let recognition_provider = recognition.provider.label();
    let synthesis_provider = synthesis.route.provider.label();
    let provider = match (recognition_provider, synthesis_provider) {
        (name, "") | ("", name) => name.to_owned(),
        (a, b) if a == b => a.to_owned(),
        (a, b) => format!("{a} / {b}"),
    };
    let mut voice_labels = BTreeMap::new();
    if synthesis.route.uses_qwen_catalog() {
        let choices: BTreeSet<_> = synthesis.voices.iter().map(String::as_str).collect();
        let labels: BTreeMap<_, _> = dashscope::voices()
            .filter(|(id, _)| choices.contains(id))
            .map(|(id, label)| (id.to_owned(), label.to_owned()))
            .collect();
        if !labels.is_empty() {
            voice_labels.insert("zh-Hans".into(), labels);
        }
    }
    SpeechStatus {
        revision: snapshot.revision,
        configured: recognition_state == SpeechState::Configured
            && synthesis_state == SpeechState::Configured,
        provider,
        recognition_provider: recognition_provider.to_owned(),
        synthesis_provider: synthesis_provider.to_owned(),
        recognition_model: recognition.model.to_owned(),
        synthesis_model: synthesis.route.model.to_owned(),
        recognition_state,
        synthesis_state,
        synthesis_speed: synthesis.speed,
        voice: synthesis.voice,
        voices: synthesis.voices,
        voice_labels,
    }
}

impl<'a> Route<'a> {
    pub(crate) fn recognition(snapshot: &'a ExtensionConfigSnapshot) -> Self {
        Self::resolve(snapshot, Direction::Recognition)
    }

    fn uses_qwen_catalog(&self) -> bool {
        self.provider == Provider::DashScope && self.model == dashscope::SYNTHESIS_MODEL
    }

    fn resolve(snapshot: &'a ExtensionConfigSnapshot, direction: Direction) -> Self {
        let (direction, default_model) = match direction {
            Direction::Recognition => ("recognition", dashscope::RECOGNITION_MODEL),
            Direction::Synthesis => ("synthesis", dashscope::SYNTHESIS_MODEL),
        };
        let values = &snapshot.values;
        let provider = match values
            .get(&format!("{direction}_provider"))
            .map_or(Some("dashscope"), Value::as_str)
        {
            Some("dashscope") => Provider::DashScope,
            Some("openai-compatible") => Provider::OpenAiCompatible,
            Some("disabled") => Provider::Disabled,
            _ => Provider::Unknown,
        };
        let model = values
            .get(&format!("{direction}_model"))
            .map_or_else(
                || (provider == Provider::DashScope).then_some(default_model),
                Value::as_str,
            )
            .filter(|id| valid_id(id, MAX_MODEL_BYTES));
        let connection = match provider {
            Provider::Disabled => {
                return Self {
                    provider,
                    model: "",
                    connection: Err(SpeechState::Disabled),
                };
            }
            Provider::DashScope => {
                let key = snapshot
                    .secrets
                    .get("api_key")
                    .map(|value| value.trim())
                    .filter(|key| !key.is_empty());
                match key {
                    None => Err(SpeechState::MissingCredential),
                    Some(key) if valid_key(key) => Ok(Connection {
                        destination: Destination::DashScope,
                        key: Some(key),
                    }),
                    Some(_) => Err(SpeechState::InvalidConfiguration),
                }
            }
            Provider::OpenAiCompatible => {
                let base = values
                    .get(&format!("{direction}_base_url"))
                    .and_then(Value::as_str);
                let credential = snapshot
                    .secrets
                    .get(&format!("{direction}_credential"))
                    .map(String::as_str);
                compatible_connection(base, credential)
            }
            Provider::Unknown => Err(SpeechState::InvalidConfiguration),
        };
        Self {
            provider,
            model: model.unwrap_or_default(),
            connection: if model.is_none() {
                Err(SpeechState::InvalidConfiguration)
            } else {
                connection
            },
        }
    }

    fn state(&self) -> SpeechState {
        self.connection
            .as_ref()
            .err()
            .copied()
            .unwrap_or(SpeechState::Configured)
    }

    pub(crate) fn connection(&self) -> Result<&Connection<'a>, ExtensionHandlerError> {
        self.connection.as_ref().map_err(|_| {
            ExtensionHandlerError::new(
                "not_configured",
                "Check this speech operation in OMS settings",
            )
        })
    }
}

impl<'a> Synthesis<'a> {
    pub(crate) fn resolve(snapshot: &'a ExtensionConfigSnapshot) -> Self {
        let mut route = Route::resolve(snapshot, Direction::Synthesis);
        if route.state() != SpeechState::Disabled {
            let speed = match route.provider {
                Provider::OpenAiCompatible => snapshot
                    .values
                    .get("synthesis_speed")
                    .map_or(Some(1.0), Value::as_f64)
                    .filter(|&speed| valid_synthesis_speed(speed)),
                _ => None,
            };
            if (route.provider != Provider::OpenAiCompatible || speed.is_some())
                && let Some((voice, voices)) = voice_choices(snapshot, route.uses_qwen_catalog())
            {
                return Self {
                    route,
                    voice,
                    voices,
                    speed,
                };
            }
            route.connection = Err(SpeechState::InvalidConfiguration);
        }
        Self {
            route,
            voice: String::new(),
            voices: Vec::new(),
            speed: None,
        }
    }

    pub(crate) fn plan(&self) -> Result<SynthesisPlan, ExtensionHandlerError> {
        Ok(SynthesisPlan {
            destination: self.route.connection()?.destination.clone(),
            model: self.route.model.to_owned(),
            voice: self.voice.clone(),
            speed: self.speed,
        })
    }
}

/// Preserve the operator's order. The model catalogue is a default, not an
/// allowlist. An explicitly configured custom voice must remain selectable.
fn voice_choices(
    snapshot: &ExtensionConfigSnapshot,
    use_catalog: bool,
) -> Option<(String, Vec<String>)> {
    let mut voices = Vec::new();
    if let Some(list) = snapshot.values.get("voices") {
        let choices = list
            .as_array()
            .filter(|items| items.len() <= MAX_VOICE_CHOICES)?;
        let mut seen = BTreeSet::new();
        for item in choices {
            let id = item.as_str().filter(|id| valid_id(id, MAX_VOICE_BYTES))?;
            if seen.insert(id) {
                voices.push(id.to_owned());
            }
        }
    }
    if voices.is_empty() && use_catalog {
        voices.extend(dashscope::voices().map(|(id, _)| id.to_owned()));
    }
    let voice = match snapshot.values.get("voice") {
        Some(value) => value
            .as_str()
            .filter(|id| valid_id(id, MAX_VOICE_BYTES))?
            .to_owned(),
        None => voices.first()?.clone(),
    };
    if !voices.contains(&voice) {
        voices.insert(0, voice.clone());
    }
    Some((voice, voices))
}

fn compatible_connection<'a>(
    base: Option<&str>,
    credential: Option<&'a str>,
) -> Result<Connection<'a>, SpeechState> {
    let invalid = SpeechState::InvalidConfiguration;
    let url = compatible::base_url(base.ok_or(invalid)?).ok_or(invalid)?;
    // A configuration patch can edit a public endpoint without reading the vault.
    // A key authorizes exactly one normalized API prefix, including its port and path.
    let key = match credential {
        None => None,
        Some(value) => {
            let (bound, token) = value.trim().split_once(' ').ok_or(invalid)?;
            if url.scheme() != "https"
                || compatible::base_url(bound).as_ref() != Some(&url)
                || !valid_key(token)
            {
                return Err(invalid);
            }
            Some(token)
        }
    };
    Ok(Connection {
        destination: Destination::OpenAiCompatible(url),
        key,
    })
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_graphic())
}
