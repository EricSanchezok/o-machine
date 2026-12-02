// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ModelSpec::supports_mime` pattern matching, `FinishReason`, and `GenerateRequest` builders.

use kernel::oracle::{FinishReason, GenerateRequest, InferOutcome, ModelSpec};
use kernel::telemetry::Usage;
use proto::Map;
use proto::event::AssistantTurn;
use serde_json::json;

#[test]
fn model_spec_matches_wildcards_parameters_and_case_insensitively() {
    let spec = ModelSpec {
        id: "claude-sonnet-4-5".to_owned(),
        vendor: "anthropic".to_owned(),
        supported_mimes: vec!["image/*".to_owned(), "application/pdf".to_owned()],
        max_context_tokens: 200_000,
        max_output_tokens: 16_384,
    };

    assert!(spec.supports_mime("image/png"));
    assert!(spec.supports_mime("IMAGE/JPEG; quality=90"));
    assert!(spec.supports_mime("application/pdf; version=1.7"));
    assert!(!spec.supports_mime("audio/mpeg"));
    assert!(!spec.supports_mime("image/"));
    assert!(!spec.supports_mime("/png"));
    assert!(!spec.supports_mime("malformed"));

    let omni = ModelSpec {
        supported_mimes: vec!["*/*".to_owned()],
        ..spec
    };
    assert!(omni.supports_mime("video/mp4"));
    assert!(!omni.supports_mime("not-a-mime"));
}

#[test]
fn generate_request_builders_and_finish_reason_predicates_hold() {
    let mut extra = Map::new();
    extra.insert("response_format".to_owned(), json!({"type": "json_object"}));

    let req = GenerateRequest::prompt("kernel:compactor", "fast", "sys", "usr")
        .with_temperature(0.1)
        .with_max_tokens(1_024)
        .with_reasoning_effort("low")
        .with_extra(&extra);

    assert_eq!(req.caller, "kernel:compactor");
    assert_eq!(req.temperature, Some(0.1));
    assert_eq!(req.max_tokens, Some(1_024));
    assert_eq!(req.reasoning_effort, Some("low"));
    assert_eq!(req.extra, Some(&extra));

    let truncated = InferOutcome {
        turn: AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: Vec::new(),
        },
        usage: Usage {
            model: "fast".to_owned(),
            vendor: "test".to_owned(),
            input_tokens: 10,
            cached_read_tokens: 0,
            cached_write_tokens: 0,
            output_tokens: 1_024,
            reasoning_tokens: 0,
            cost_usd: None,
            ttft_ms: Some(15),
            latency_ms: 120,
        },
        finish_reason: FinishReason::MaxTokens,
    };
    assert!(truncated.is_truncated());
    assert!(!truncated.is_cancelled());
}
