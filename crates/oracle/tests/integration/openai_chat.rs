// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end mock-SSE tests for the `OpenAI` Chat Completions protocol driver (including `DeepSeek`
//! `interleaved` `reasoning_content` replay, tool-call assembly, and 5-bucket usage normalization).

use std::sync::Mutex;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kernel::CancelToken;
use kernel::oracle::{Context, FinishReason, InferDelta, InferRequest, Oracle};
use kernel::store::BlobStore;
use oracle::{ModelOverride, OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, ReasoningBlock};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer, sample_pdf_bytes, sample_png_bytes};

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
                calls: vec![CapabilityCall::new("c_prev", "ping", json!({}))],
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
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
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
                reasoning_effort: Some(proto::ReasoningEffort::High),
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
                calls: vec![CapabilityCall::new("c_prev", "get_weather", json!({}))],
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

#[tokio::test]
async fn camera_photo_reaches_the_provider_as_real_jpeg_pixels() -> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ])])
    .await?;
    let mut config = OracleConfig::default();
    config.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiChat,
            server.url(),
            Some("test".to_owned()),
        ),
    );
    let router = OracleRouter::new(config)?;
    let blobs = InMemoryBlobStore::new();
    let photo = include_bytes!("../../../raster/tests/fixtures/photo.heic");
    let id = blobs
        .put(BlobData::new("image/heic", None, photo.to_vec()))
        .await?;
    let context = Context {
        system: vec![],
        items: vec![EventKind::User {
            parts: vec![
                Part::text("What colors are here?"),
                Part::blob(id, "image/heic", None),
            ],
        }],
    };
    router
        .infer(
            InferRequest {
                model: "openai/gpt-5.6",
                context: &context,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &CancelToken::new(),
            &|_| {},
        )
        .await?;

    let body = server.recorded()[0].json_body()?;
    let parts = body["messages"][0]["content"]
        .as_array()
        .ok_or("missing user parts")?;
    let url = parts
        .iter()
        .find_map(|part| part["image_url"]["url"].as_str())
        .ok_or("provider received no image")?;
    let encoded = url
        .strip_prefix("data:image/jpeg;base64,")
        .ok_or("unexpected wire type")?;
    let pixels =
        image::load_from_memory_with_format(&STANDARD.decode(encoded)?, image::ImageFormat::Jpeg)?
            .into_rgb8();
    assert_eq!(pixels.dimensions(), (640, 320));
    assert!(pixels[(40, 40)][0] > 220 && pixels[(600, 40)][2] > 220);
    Ok(())
}

fn sample_tool_media_chat_context(img_id: proto::BlobId, pdf_id: proto::BlobId) -> Context {
    let call = |id: &str, name: &str| CapabilityCall::new(id, name, json!({}));
    Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("start")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![call("c1", "snap"), call("c2", "fetch_pdf")],
            }),
            EventKind::CapabilityResult {
                call_id: "c1".to_owned(),
                parts: vec![Part::blob(
                    img_id.clone(),
                    "image/png",
                    Some("chart.png".to_owned()),
                )],
                is_error: false,
            },
            EventKind::CapabilityResult {
                call_id: "c2".to_owned(),
                parts: vec![Part::blob(
                    pdf_id,
                    "application/pdf",
                    Some("spec.pdf".to_owned()),
                )],
                is_error: false,
            },
            EventKind::User {
                parts: vec![Part::text("also check footer")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![call("c3", "snap_tail")],
            }),
            EventKind::CapabilityResult {
                call_id: "c3".to_owned(),
                parts: vec![Part::blob(img_id, "image/png", Some("tail.png".to_owned()))],
                is_error: false,
            },
        ],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_bridges_parallel_tool_media_and_coalesces_following_user_turns() -> TestResult
{
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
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
    let blobs = InMemoryBlobStore::new();
    let img_id = blobs
        .put(BlobData::new(
            "image/png",
            Some("chart.png".to_owned()),
            sample_png_bytes(8, 8),
        ))
        .await?;
    let pdf_id = blobs
        .put(BlobData::new(
            "application/pdf",
            Some("spec.pdf".to_owned()),
            sample_pdf_bytes(1),
        ))
        .await?;
    let ctx = sample_tool_media_chat_context(img_id, pdf_id);
    let cancel = CancelToken::new();
    let _ = router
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

    let body = server.recorded()[0].json_body()?;
    let msgs = body["messages"].as_array().ok_or("missing messages")?;
    let roles: Vec<&str> = msgs.iter().filter_map(|m| m["role"].as_str()).collect();
    assert_eq!(
        roles,
        vec![
            "user",
            "assistant",
            "tool",
            "tool",
            "user",
            "assistant",
            "tool",
            "user"
        ]
    );

    let coalesced = msgs[4]["content"]
        .as_array()
        .ok_or("expected array content in coalesced user msg")?;
    assert_eq!(coalesced.len(), 5);
    assert!(
        coalesced[0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("call_id=c1"))
    );
    assert_eq!(coalesced[1]["type"], "image_url");
    assert!(
        coalesced[2]["text"]
            .as_str()
            .is_some_and(|t| t.contains("call_id=c2"))
    );
    assert_eq!(coalesced[3]["type"], "file");
    assert_eq!(coalesced[4]["text"], "also check footer");
    assert_eq!(msgs[7]["content"][1]["type"], "image_url");

    // Verify tool messages emit ONE deduplicated attachment pointer with `blob_id=` (no duplicate
    // `[attachment blob_id=...]` + `[binary attachment ...]` double banner).
    let tool_msg_1 = msgs[2]["content"].as_str().ok_or("expected tool 1 text")?;
    assert!(
        tool_msg_1.contains("blob_id=") && !tool_msg_1.contains("[attachment blob_id="),
        "tool message must not emit duplicate attachment banners: {tool_msg_1}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn openai_chat_records_args_parse_error_and_replays_empty_object() -> TestResult {
    let server = MockServer::start(vec![
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c_bad\",\"type\":\"function\",\"function\":{\"name\":\"exec\",\"arguments\":\"{\\\"cmd\\\": \\\"ls\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"c_arr\",\"type\":\"function\",\"function\":{\"name\":\"exec\",\"arguments\":\"[\\\"ls\\\"]\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"fixed\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
    ])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();

    let ctx1 = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("run ls")],
        }],
    };
    let out1 = router
        .infer(
            InferRequest {
                model: "openai/gpt-5.6",
                context: &ctx1,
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

    assert_eq!(out1.turn.calls.len(), 2);
    let bad = &out1.turn.calls[0];
    assert_eq!(bad.args, json!({}));
    assert!(
        bad.args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("EOF") && e.contains("raw:"))
    );

    let arr = &out1.turn.calls[1];
    assert_eq!(arr.args, json!({}));
    assert!(
        arr.args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("expected a JSON object for arguments, got array"))
    );

    // Replaying the failed assistant turn + tool error MUST serialize valid `{}` arguments.
    let ctx2 = Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("run ls")],
            },
            EventKind::Assistant(out1.turn),
            EventKind::CapabilityResult {
                call_id: "c_bad".to_owned(),
                parts: vec![Part::text("[invalid_json_arguments] bad json")],
                is_error: true,
            },
            EventKind::CapabilityResult {
                call_id: "c_arr".to_owned(),
                parts: vec![Part::text("[invalid_json_arguments] array")],
                is_error: true,
            },
        ],
    };
    let _ = router
        .infer(
            InferRequest {
                model: "openai/gpt-5.6",
                context: &ctx2,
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

    let replay_body = server.recorded()[1].json_body()?;
    let replay_calls = replay_body["messages"][1]["tool_calls"]
        .as_array()
        .ok_or("missing replayed tool_calls")?;
    assert_eq!(replay_calls[0]["function"]["arguments"], "{}");
    assert_eq!(replay_calls[1]["function"]["arguments"], "{}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_reasoning_effort_off_omits_field_and_max_maps_to_high() -> TestResult {
    let sse = MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    let server = MockServer::start(vec![sse.clone(), sse]).await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("ping")],
        }],
    };

    for effort in [proto::ReasoningEffort::Off, proto::ReasoningEffort::Max] {
        let _ = router
            .infer(
                InferRequest {
                    model: "openai/gpt-5.6",
                    context: &ctx,
                    capabilities: &[],
                    temperature: None,
                    max_tokens: None,
                    reasoning_effort: Some(effort),
                    extra: None,
                },
                &blobs,
                &cancel,
                &|_| {},
            )
            .await?;
    }

    let recorded = server.recorded();
    assert!(recorded[0].json_body()?.get("reasoning_effort").is_none());
    assert_eq!(recorded[1].json_body()?["reasoning_effort"], "high");
    Ok(())
}
