// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `OpenAI` Decisions API wire codec (`POST https://api.openai.com/v1/decisions`).
//!
//! Encodes `input` (compact string or multimodal `input_text`/`input_image` message array) and
//! array-form `questions` (`[{type, name, instructions, choices: [{value, description}]}]`), and
//! decodes array-form `answers` (`[{name, choice, probabilities, confidence}]`).
// Source: OpenAI Decisions API (`POST /v1/decisions`, `gpt-6-luna`) — https://platform.openai.com/docs/api-reference/decisions
// Derived: array-form question/answer wire translation and multimodal input encoding.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cerebellum::driver::decision::{
    DecisionHttpRequest, DecisionWire, NormalizedChoiceAnswer, NormalizedDecisionResponse,
    PreparedDecisionPrompt,
};
use crate::contract::{
    CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, EmbodiedError, Result,
};

/// Wire codec for direct `OpenAI` Decisions (`open_ai_decisions`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct OpenAiDecisionsWire;

#[derive(Debug, Deserialize)]
struct OpenAiDecisionsResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<OpenAiDecisionsUsage>,
    #[serde(default)]
    answers: Vec<OpenAiDecisionAnswer>,
}

#[derive(Debug, Deserialize)]
struct OpenAiDecisionsUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoiceProbability {
    value: String,
    probability: f32,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OpenAiProbabilities {
    Array(Vec<OpenAiChoiceProbability>),
    Map(BTreeMap<String, f32>),
}

#[derive(Debug, Deserialize)]
struct OpenAiDecisionAnswer {
    name: String,
    #[serde(default)]
    choice: Option<String>,
    #[serde(default)]
    selected: Option<String>,
    #[serde(default)]
    probabilities: Option<OpenAiProbabilities>,
    #[serde(default)]
    confidence: Option<f32>,
}

impl DecisionWire for OpenAiDecisionsWire {
    const PROTOCOL: CerebellumProtocol = CerebellumProtocol::OpenAiDecisions;

    fn resolve_url(&self, endpoint: &str) -> String {
        let trimmed = endpoint.trim().trim_end_matches('/');
        let lower_path = url::Url::parse(trimmed)
            .ok()
            .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
            .unwrap_or_default();
        if lower_path.ends_with("/decisions") {
            trimmed.to_owned()
        } else if lower_path.ends_with("/v1") {
            format!("{trimmed}/decisions")
        } else {
            format!("{trimmed}/v1/decisions")
        }
    }

    fn encode_request(
        &self,
        spec: &CerebellumSpec,
        req: &CerebellumStepRequest,
        prompt: &PreparedDecisionPrompt,
    ) -> Result<DecisionHttpRequest> {
        let model = self
            .resolve_model(spec)
            .unwrap_or_else(|| "gpt-6-luna".to_owned());
        let has_images = spec.supports_vision && !req.perception.frames.is_empty();
        let input = if has_images {
            let mut content = Vec::with_capacity(1 + req.perception.frames.len());
            content.push(json!({
                "type": "input_text",
                "text": prompt.combined_state(),
            }));
            for frame in &req.perception.frames {
                content.push(json!({
                    "type": "input_image",
                    "image_url": format!("data:{};base64,{}", frame.mime, frame.data_base64),
                }));
            }
            json!([{ "role": "user", "content": content }])
        } else {
            Value::String(prompt.combined_state())
        };

        let questions: Vec<Value> = prompt
            .questions
            .iter()
            .map(|q| {
                let choices: Vec<Value> = q
                    .choices
                    .iter()
                    .map(|(value, desc)| {
                        json!({
                            "value": value,
                            "description": desc.as_str().unwrap_or(value.as_str()),
                        })
                    })
                    .collect();
                json!({
                    "type": "choice",
                    "name": q.name,
                    "instructions": q.instructions,
                    "choices": choices,
                })
            })
            .collect();

        let payload = json!({
            "model": model,
            "input": input,
            "questions": questions,
        });
        Ok(DecisionHttpRequest {
            payload,
            extra_headers: Vec::new(),
        })
    }

    fn decode_response(&self, raw_body: &str) -> Result<NormalizedDecisionResponse> {
        let parsed: OpenAiDecisionsResponse = serde_json::from_str(raw_body).map_err(|err| {
            EmbodiedError::Transport(format!("invalid open_ai_decisions JSON response: {err}"))
        })?;
        let mut answers = BTreeMap::new();
        for item in parsed.answers {
            let probabilities = match item.probabilities {
                Some(OpenAiProbabilities::Array(entries)) => entries
                    .into_iter()
                    .map(|e| (e.value, e.probability))
                    .collect(),
                Some(OpenAiProbabilities::Map(map)) => map,
                None => BTreeMap::new(),
            };
            answers.insert(
                item.name,
                NormalizedChoiceAnswer {
                    choice: item.choice,
                    selected: item.selected,
                    probabilities,
                    candidate_mass: None,
                    confidence: item.confidence,
                },
            );
        }
        Ok(NormalizedDecisionResponse {
            model: parsed.model,
            input_tokens: parsed.usage.and_then(|u| u.input_tokens),
            answers,
        })
    }
}
