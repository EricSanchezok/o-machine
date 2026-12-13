// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `OpenRouter` unified Decisions API wire codec (`POST https://openrouter.ai/api/alpha/decisions`).
//!
//! Supports multimodal `state` parts (`image_url` data URLs), strict `criteria` choice maps, and
//! safe top-level `extra` pass-through (such as `provider` routing preferences).
// Source: OpenRouter Decisions API (`POST /api/alpha/decisions`, multimodal `state` + `image_url`) — https://openrouter.ai/docs/api/reference/decisions
// Derived: wire payload construction and map response normalization.

use serde_json::{Value, json};

use crate::cerebellum::driver::decision::{
    DecisionHttpRequest, DecisionWire, NormalizedDecisionResponse, PreparedDecisionPrompt,
    decode_map_envelope_response, encode_criteria_question_map,
};
use crate::contract::{
    CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, EmbodiedError, Result,
};

/// Wire codec for `OpenRouter` Decisions (`openrouter_decisions`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct OpenRouterDecisionsWire;

impl DecisionWire for OpenRouterDecisionsWire {
    const PROTOCOL: CerebellumProtocol = CerebellumProtocol::OpenRouterDecisions;

    fn resolve_url(&self, endpoint: &str) -> String {
        let trimmed = endpoint.trim().trim_end_matches('/');
        let lower_path = url::Url::parse(trimmed)
            .ok()
            .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
            .unwrap_or_default();
        if lower_path.ends_with("/decisions") || lower_path.ends_with("/systemone") {
            trimmed.to_owned()
        } else if lower_path.ends_with("/api/alpha") {
            format!("{trimmed}/decisions")
        } else if lower_path.ends_with("/api") {
            format!("{trimmed}/alpha/decisions")
        } else {
            format!("{trimmed}/api/alpha/decisions")
        }
    }

    fn encode_request(
        &self,
        spec: &CerebellumSpec,
        req: &CerebellumStepRequest,
        prompt: &PreparedDecisionPrompt,
    ) -> Result<DecisionHttpRequest> {
        let model = self.resolve_model(spec).ok_or_else(|| {
            EmbodiedError::InvalidArgument(format!(
                "cerebellum '{}' with protocol '{}' requires non-empty 'model'",
                spec.id,
                Self::PROTOCOL.as_str()
            ))
        })?;
        let has_images = spec.supports_vision && !req.perception.frames.is_empty();
        let state = if has_images {
            let mut parts = Vec::with_capacity(1 + req.perception.frames.len());
            parts.push(Value::String(prompt.combined_state()));
            for frame in &req.perception.frames {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:{};base64,{}", frame.mime, frame.data_base64),
                    }
                }));
            }
            Value::Array(parts)
        } else {
            Value::String(prompt.combined_state())
        };

        let mut payload = json!({
            "model": model,
            "state": state,
            "questions": encode_criteria_question_map(&prompt.questions),
        });
        if let Some(obj) = payload.as_object_mut() {
            for (key, val) in &spec.extra {
                if matches!(key.as_str(), "model" | "state" | "questions" | "assets") {
                    continue;
                }
                obj.insert(key.clone(), val.clone());
            }
        }
        Ok(DecisionHttpRequest {
            payload,
            extra_headers: Vec::new(),
        })
    }

    fn decode_response(&self, raw_body: &str) -> Result<NormalizedDecisionResponse> {
        decode_map_envelope_response(Self::PROTOCOL, raw_body)
    }
}
