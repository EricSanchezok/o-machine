// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end mock-SSE tests for the `OpenAI` Responses API (`/responses`) protocol driver.

use std::sync::Mutex;

use kernel::CancelToken;
use kernel::oracle::{Context, FinishReason, InferDelta, InferRequest, Oracle};
use oracle::{OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use proto::event::{AssistantTurn, EventKind, Part, ReasoningBlock};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_responses_streams_encrypted_reasoning_tool_calls_and_usage() -> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Plan step\"}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"encrypted_content\":\"enc_sig_xyz\",\"summary\":[{\"text\":\"Plan step\"}]}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Running lookup\"}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"call_id\":\"fc_9\",\"name\":\"search\",\"arguments\":\"\"}}\n\n",
        "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"delta\":\"{\\\"q\\\":\\\"rust\\\"}\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":200,\"output_tokens\":60,\"input_tokens_details\":{\"cached_tokens\":80},\"output_tokens_details\":{\"reasoning_tokens\":20}}}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiResponses,
            server.url(),
            Some("sk-oa-test".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;

    let ctx = Context {
        system: vec![Part::text("Static Zone 0")],
        items: vec![
            EventKind::User {
                parts: vec![Part::text("Hello")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: vec![ReasoningBlock {
                    text: Some("prev summary".to_owned()),
                    signature: Some("enc_prev_sig".to_owned()),
                }],
                calls: Vec::new(),
            }),
            EventKind::User {
                parts: vec![Part::text("Search rust")],
            },
        ],
    };
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let deltas = Mutex::new(Vec::new());

    let outcome = router
        .infer(
            InferRequest {
                model: "openai/gpt-5.6",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: Some(1024),
                reasoning_effort: Some("medium"),
                extra: None,
            },
            &blobs,
            &cancel,
            &|d| {
                deltas
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(match d {
                        InferDelta::Text(t) => format!("T:{t}"),
                        InferDelta::Reasoning(r) => format!("R:{r}"),
                    });
            },
        )
        .await?;

    let recorded = server.recorded();
    assert_eq!(recorded[0].path, "/responses");
    let req_json = recorded[0].json_body()?;
    assert_eq!(req_json["instructions"], "Static Zone 0");
    assert_eq!(req_json["include"][0], "reasoning.encrypted_content");
    assert_eq!(req_json["input"][1]["type"], "reasoning");
    assert_eq!(req_json["input"][1]["encrypted_content"], "enc_prev_sig");

    assert_eq!(
        *deltas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["R:Plan step", "T:Running lookup"]
    );
    assert_eq!(outcome.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        outcome.turn.reasoning[0].signature.as_deref(),
        Some("enc_sig_xyz")
    );
    assert_eq!(outcome.turn.calls[0].call_id, "fc_9");
    assert_eq!(outcome.turn.calls[0].args, json!({"q": "rust"}));
    assert_eq!(outcome.usage.input_tokens, 120);
    assert_eq!(outcome.usage.cached_read_tokens, 80);
    assert_eq!(outcome.usage.output_tokens, 40);
    assert_eq!(outcome.usage.reasoning_tokens, 20);
    Ok(())
}
