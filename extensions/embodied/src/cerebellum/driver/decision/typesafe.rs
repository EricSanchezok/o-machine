// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `TypeSafe` AI `SystemOne` API wire codec (`POST https://api.typesafe.ai/v1/systemone`).
// Source: TypeSafe AI SystemOne API (`POST /v1/systemone`, `TypeSafe-Danger-Zone-Images` header) — https://api.typesafe.ai/v1/systemone
// Derived: wire payload construction (`state`, `questions.<name>.criteria`, `images`) and response parsing.

use serde_json::json;

use crate::cerebellum::driver::decision::{
    DecisionHttpRequest, DecisionWire, NormalizedDecisionResponse, PreparedDecisionPrompt,
    decode_map_envelope_response, encode_criteria_question_map,
};
use crate::contract::{CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, Result};

/// Wire codec for direct `TypeSafe` AI `SystemOne` (`typesafe_systemone`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct TypeSafeSystemOneWire;

impl DecisionWire for TypeSafeSystemOneWire {
    const PROTOCOL: CerebellumProtocol = CerebellumProtocol::TypeSafeSystemOne;

    fn resolve_url(&self, endpoint: &str) -> String {
        let trimmed = endpoint.trim().trim_end_matches('/');
        let lower_path = url::Url::parse(trimmed)
            .ok()
            .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
            .unwrap_or_default();
        if lower_path.ends_with("/v1/systemone") || lower_path.ends_with("/systemone") {
            trimmed.to_owned()
        } else if lower_path.ends_with("/v1") {
            format!("{trimmed}/systemone")
        } else {
            format!("{trimmed}/v1/systemone")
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
            .unwrap_or_else(|| "jev-latest".to_owned());
        let has_images = spec.supports_vision && !req.perception.frames.is_empty();
        let mut payload = json!({
            "model": model,
            "state": prompt.combined_state(),
            "questions": encode_criteria_question_map(&prompt.questions),
        });
        let mut extra_headers = Vec::new();
        if has_images {
            let data_urls: Vec<String> = req
                .perception
                .frames
                .iter()
                .map(|f| format!("data:{};base64,{}", f.mime, f.data_base64))
                .collect();
            payload["images"] = json!(data_urls);
            extra_headers.push(("TypeSafe-Danger-Zone-Images", "true"));
        }
        Ok(DecisionHttpRequest {
            payload,
            extra_headers,
        })
    }

    fn decode_response(&self, raw_body: &str) -> Result<NormalizedDecisionResponse> {
        decode_map_envelope_response(Self::PROTOCOL, raw_body)
    }
}
