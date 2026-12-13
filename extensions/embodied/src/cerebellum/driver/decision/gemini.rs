// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Google Gemini Decisions API wire codec (`POST https://generativelanguage.googleapis.com/v1beta/decisions`).
//!
//! Uses `x-goog-api-key` authentication by default, encodes multimodal `input` blocks (`text` +
//! `image` with `data`/`mime_type`/optional `resolution`), and decodes both wrapped `answers` and
//! flat top-level question maps cleanly.
// Source: Google Gemini Decisions API (`POST /v1beta/decisions`, `gemini-decision-1`) — https://ai.google.dev/api
// Derived: multimodal `input` encoding (`{type: "image", data, mime_type}`) and response normalization.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::cerebellum::driver::decision::{
    DecisionHttpRequest, DecisionWire, NormalizedChoiceAnswer, NormalizedDecisionResponse,
    PreparedDecisionPrompt, decode_map_envelope_response, encode_criteria_question_map,
};
use crate::contract::{
    CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, EmbodiedError, Result,
};

/// Wire codec for direct Google Gemini Decisions (`gemini_decisions`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct GeminiDecisionsWire;

impl DecisionWire for GeminiDecisionsWire {
    const PROTOCOL: CerebellumProtocol = CerebellumProtocol::GeminiDecisions;

    fn resolve_url(&self, endpoint: &str) -> String {
        let trimmed = endpoint.trim().trim_end_matches('/');
        let lower_path = url::Url::parse(trimmed)
            .ok()
            .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
            .unwrap_or_default();
        if lower_path.ends_with("/decisions") {
            trimmed.to_owned()
        } else if lower_path.ends_with("/v1beta") || lower_path.ends_with("/v1") {
            format!("{trimmed}/decisions")
        } else {
            format!("{trimmed}/v1beta/decisions")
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
            .unwrap_or_else(|| "gemini-decision-1".to_owned());
        let resolution = spec
            .extra
            .get("resolution")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| matches!(*r, "low" | "medium" | "high" | "ultra_high"));

        let mut input_parts = Vec::with_capacity(
            1 + if spec.supports_vision {
                req.perception.frames.len()
            } else {
                0
            },
        );
        input_parts.push(json!({
            "type": "text",
            "text": prompt.combined_state(),
        }));
        if spec.supports_vision {
            for frame in &req.perception.frames {
                let mut part = json!({
                    "type": "image",
                    "data": frame.data_base64,
                    "mime_type": frame.mime,
                });
                if let Some(res) = resolution {
                    part["resolution"] = Value::String(res.to_owned());
                }
                input_parts.push(part);
            }
        }

        let payload = json!({
            "model": model,
            "input": input_parts,
            "questions": encode_criteria_question_map(&prompt.questions),
        });
        Ok(DecisionHttpRequest {
            payload,
            extra_headers: Vec::new(),
        })
    }

    fn decode_response(&self, raw_body: &str) -> Result<NormalizedDecisionResponse> {
        let mut normalized = decode_map_envelope_response(Self::PROTOCOL, raw_body)?;
        if !normalized.answers.is_empty() {
            return Ok(normalized);
        }

        // Some Gemini Decisions REST responses place question IDs directly at top-level alongside `usage`.
        let root: Value = serde_json::from_str(raw_body).map_err(|err| {
            EmbodiedError::Transport(format!("invalid gemini_decisions JSON response: {err}"))
        })?;
        let Some(obj) = root.as_object() else {
            return Ok(normalized);
        };
        let mut flat_answers = BTreeMap::new();
        for (key, val) in obj {
            if matches!(
                key.as_str(),
                "model" | "usage" | "answers" | "choices" | "results"
            ) {
                continue;
            }
            if val.is_object()
                && let Ok(ans) = serde_json::from_value::<NormalizedChoiceAnswer>(val.clone())
                && (ans.choice.is_some() || ans.selected.is_some() || !ans.probabilities.is_empty())
            {
                flat_answers.insert(key.clone(), ans);
            }
        }
        normalized.answers = flat_answers;
        Ok(normalized)
    }
}
