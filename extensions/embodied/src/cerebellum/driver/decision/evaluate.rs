// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Self-hosted parallel choice evaluation wire codec (`POST /api/evaluate`, e.g. `DJev-serve`,
//! `NanoJev`, or local vLLM / `SGLang` logprob decision gateways).

use serde_json::{Value, json};

use crate::cerebellum::driver::decision::{
    DecisionHttpRequest, DecisionWire, NormalizedDecisionResponse, PreparedDecisionPrompt,
    decode_map_envelope_response,
};
use crate::contract::{CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, Result};

/// Wire codec for self-hosted `POST /api/evaluate` endpoints (`decision_evaluate`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct DecisionEvaluateWire;

impl DecisionWire for DecisionEvaluateWire {
    const PROTOCOL: CerebellumProtocol = CerebellumProtocol::DecisionEvaluate;

    fn resolve_url(&self, endpoint: &str) -> String {
        let trimmed = endpoint.trim().trim_end_matches('/');
        let lower_path = url::Url::parse(trimmed)
            .ok()
            .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
            .unwrap_or_default();
        if lower_path.ends_with("/api/evaluate") || lower_path.ends_with("/evaluate") {
            trimmed.to_owned()
        } else if lower_path.ends_with("/api") {
            format!("{trimmed}/evaluate")
        } else {
            format!("{trimmed}/api/evaluate")
        }
    }

    fn encode_request(
        &self,
        spec: &CerebellumSpec,
        req: &CerebellumStepRequest,
        prompt: &PreparedDecisionPrompt,
    ) -> Result<DecisionHttpRequest> {
        let q_array: Vec<Value> = prompt
            .questions
            .iter()
            .map(|q| {
                json!({
                    "name": q.name,
                    "type": "choice",
                    "instructions": q.instructions,
                    "choices": q.choices,
                })
            })
            .collect();
        let mut payload = json!({
            "request_id": req.request_id,
            "session_id": req.session_id,
            "prefix_cache_key": req.prefix_cache_key,
            "prefix": prompt.prefix,
            "suffix": prompt.suffix,
            "questions": q_array,
        });
        if let Some(ref model) = spec.model {
            payload["model"] = Value::String(model.clone());
        }
        if spec.supports_vision && !req.perception.frames.is_empty() {
            payload["images"] = serde_json::to_value(&req.perception.frames).unwrap_or(Value::Null);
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
