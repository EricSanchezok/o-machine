// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end mock-SSE tests for Google Gemini (`:streamGenerateContent?alt=sse`): header-only
//! `x-goog-api-key`, `functionResponse.name` back-resolution, `thoughtSignature`, and `inlineData`.

use kernel::CancelToken;
use kernel::oracle::{Context, FinishReason, InferRequest, Oracle};
use kernel::store::BlobStore;
use oracle::{OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, BlobData, EventKind, Part, ReasoningBlock};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_uses_header_auth_resolves_function_names_and_separates_cached_and_thought_tokens()
-> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"analyzing image\",\"thoughtSignature\":\"gem_sig_7\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"g_1\",\"name\":\"send\",\"args\":{\"target\":\"cli:1\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":300,\"cachedContentTokenCount\":120,\"candidatesTokenCount\":25,\"thoughtsTokenCount\":45}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "google".to_owned(),
        ProviderConfig::new(
            WireProtocol::Gemini,
            server.url(),
            Some("gm-header-key".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;

    let blobs = InMemoryBlobStore::new();
    let img_id = blobs
        .put(BlobData::new(
            "image/png",
            Some("chart.png".to_owned()),
            b"\x89PNG-gem".as_slice(),
        ))
        .await?;

    let ctx = Context {
        system: vec![Part::text("Gemini system")],
        items: vec![
            EventKind::User {
                parts: vec![
                    Part::text("Check chart"),
                    Part::blob(img_id, "image/png", Some("chart.png".to_owned())),
                ],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: vec![ReasoningBlock {
                    text: Some("prev gem thought".to_owned()),
                    signature: Some("prev_gem_sig".to_owned()),
                }],
                calls: vec![CapabilityCall {
                    call_id: "call_prev_1".to_owned(),
                    name: "query_bots".to_owned(),
                    args: json!({}),
                }],
            }),
            EventKind::CapabilityResult {
                call_id: "call_prev_1".to_owned(),
                parts: vec![Part::text("ok")],
                is_error: false,
            },
        ],
    };
    let cancel = CancelToken::new();

    let outcome = router
        .infer(
            InferRequest {
                model: "google/gemini-2.5-pro",
                context: &ctx,
                capabilities: &[],
                temperature: Some(0.1),
                max_tokens: Some(1024),
                reasoning_effort: Some("high"),
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;

    // API key is sent strictly via header, NEVER leaked in query string.
    let recorded = server.recorded();
    assert_eq!(
        recorded[0].path,
        "/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert!(!recorded[0].path.contains("gm-header-key"));
    assert_eq!(recorded[0].header("x-goog-api-key"), Some("gm-header-key"));

    let req_json = recorded[0].json_body()?;
    assert_eq!(
        req_json["contents"][0]["parts"][1]["inlineData"]["mimeType"],
        "image/png"
    );
    assert_eq!(
        req_json["contents"][1]["parts"][0]["thoughtSignature"],
        "prev_gem_sig"
    );
    // `functionResponse.name` resolved back from prior Assistant call_id!
    assert_eq!(
        req_json["contents"][2]["parts"][0]["functionResponse"]["name"],
        "query_bots"
    );

    assert_eq!(outcome.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        outcome.turn.reasoning[0].signature.as_deref(),
        Some("gem_sig_7")
    );
    assert_eq!(outcome.turn.calls[0].name, "send");
    assert_eq!(outcome.usage.input_tokens, 180);
    assert_eq!(outcome.usage.cached_read_tokens, 120);
    assert_eq!(outcome.usage.output_tokens, 25);
    assert_eq!(outcome.usage.reasoning_tokens, 45);
    Ok(())
}
