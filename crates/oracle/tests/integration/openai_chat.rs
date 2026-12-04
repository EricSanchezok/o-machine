// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end mock-SSE tests for the `OpenAI` Chat Completions protocol driver (including `DeepSeek`
//! `interleaved` `reasoning_content` replay, tool-call assembly, and 5-bucket usage normalization).

use std::sync::Mutex;

use kernel::CancelToken;
use kernel::oracle::{Context, FinishReason, InferDelta, InferRequest, Oracle};
use oracle::{ModelOverride, OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, EventKind, Part, ReasoningBlock};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer};

fn sample_chat_context() -> Context {
    Context {
        system: vec![Part::text("You are helpful.")],
        items: vec![
            EventKind::User {
                parts: vec![Part::text("Prior question")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("Prior answer")],
                reasoning: vec![ReasoningBlock {
                    text: Some("prior thought".to_owned()),
                    signature: None,
                }],
                calls: vec![CapabilityCall {
                    call_id: "c_prev".to_owned(),
                    name: "ping".to_owned(),
                    args: json!({}),
                }],
            }),
            EventKind::CapabilityResult {
                call_id: "c_prev".to_owned(),
                parts: vec![Part::text("pong")],
                is_error: false,
            },
        ],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_streams_reasoning_tool_calls_and_normalizes_five_bucket_usage() -> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"check \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"weather\",\"content\":\"Calling tool\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Tokyo\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":40,\"prompt_tokens_details\":{\"cached_tokens\":30},\"completion_tokens_details\":{\"reasoning_tokens\":15}}}\n\n",
        "data: [DONE]\n\n",
    ])])
    .await?;

    let mut provider = ProviderConfig::new(
        WireProtocol::OpenAiChat,
        server.url(),
        Some("sk-ds-test".to_owned()),
    );
    provider.models.insert(
        "deepseek-v4-pro".to_owned(),
        ModelOverride {
            interleaved_reasoning_field: Some("reasoning_content".to_owned()),
            ..ModelOverride::default()
        },
    );
    let mut cfg = OracleConfig::default();
    cfg.providers.insert("deepseek".to_owned(), provider);
    let router = OracleRouter::new(cfg)?;

    let ctx = sample_chat_context();
    let caps = vec![CapabilitySpec {
        name: "get_weather".to_owned(),
        description: "Look up weather".to_owned(),
        params_schema: json!({"type":"object","properties":{"city":{"type":"string"}}}),
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
    }];
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let deltas = Mutex::new(Vec::new());

    let outcome = router
        .infer(
            InferRequest {
                model: "deepseek/deepseek-v4-pro",
                context: &ctx,
                capabilities: &caps,
                temperature: Some(0.2),
                max_tokens: Some(512),
                reasoning_effort: Some("high"),
                extra: None,
            },
            &blobs,
            &cancel,
            &|d| {
                let tag = match d {
                    InferDelta::Text(t) => format!("T:{t}"),
                    InferDelta::Reasoning(r) => format!("R:{r}"),
                };
                deltas
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(tag);
            },
        )
        .await?;

    // Verify wire request headers, path, and interleaved `reasoning_content` replay.
    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].path, "/chat/completions");
    assert_eq!(
        recorded[0].header("authorization"),
        Some("Bearer sk-ds-test")
    );
    let req_json = recorded[0].json_body()?;
    assert_eq!(
        req_json["messages"][2]["reasoning_content"],
        "prior thought"
    );
    assert_eq!(req_json["stream_options"]["include_usage"], true);

    // Verify streamed deltas, assembled tool call, disjoint 5-bucket usage, and catalog pricing.
    assert_eq!(
        *deltas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["R:check ", "R:weather", "T:Calling tool"]
    );
    assert_eq!(outcome.finish_reason, FinishReason::ToolCalls);
    assert_eq!(outcome.turn.calls.len(), 1);
    assert_eq!(outcome.turn.calls[0].call_id, "call_1");
    assert_eq!(outcome.turn.calls[0].name, "get_weather");
    assert_eq!(outcome.turn.calls[0].args, json!({"city": "Tokyo"}));
    assert_eq!(outcome.usage.input_tokens, 70);
    assert_eq!(outcome.usage.cached_read_tokens, 30);
    assert_eq!(outcome.usage.output_tokens, 25);
    assert_eq!(outcome.usage.reasoning_tokens, 15);
    assert!(outcome.usage.cost_usd.is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_preserves_tool_error_flag_and_dedups_repeated_function_name() -> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c_1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"get_weather\",\"arguments\":\"\\\"Tokyo\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiChat,
            server.url(),
            Some("sk".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;
    let ctx = Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("weather?")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![CapabilityCall {
                    call_id: "c_prev".to_owned(),
                    name: "get_weather".to_owned(),
                    args: json!({}),
                }],
            }),
            EventKind::CapabilityResult {
                call_id: "c_prev".to_owned(),
                parts: vec![Part::text("permission denied")],
                is_error: true,
            },
        ],
    };
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();

    let outcome = router
        .infer(
            InferRequest {
                model: "openai/gpt-5.6",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;

    let req_json = server.recorded()[0].json_body()?;
    let tool_msg = req_json["messages"][2]["content"]
        .as_str()
        .ok_or("missing tool message content")?;
    assert!(
        tool_msg.starts_with("[tool_error]"),
        "expected is_error tool result prefix, got: {tool_msg}"
    );
    assert_eq!(outcome.turn.calls[0].name, "get_weather");
    assert_eq!(outcome.turn.calls[0].args, json!({ "city": "Tokyo" }));
    Ok(())
}
