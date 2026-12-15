// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end mock-SSE tests for Anthropic Messages (`/messages`): `Zone 0` KV-cache breakpoints,
//! thinking+signature round-trip, multimodal image/PDF materialization, and cache token separation.

use kernel::CancelToken;
use kernel::oracle::{Context, FinishReason, InferRequest, Oracle};
use kernel::store::BlobStore;
use oracle::{MediaPolicy, OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, ReasoningBlock};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer, sample_pdf_bytes, sample_png_bytes};

fn sample_anthropic_context(pdf_id: proto::BlobId) -> Context {
    Context {
        system: vec![Part::text("Static Zone 0 System")],
        items: vec![
            EventKind::User {
                parts: vec![
                    Part::text("Read this"),
                    Part::blob(pdf_id, "application/pdf", Some("q4.pdf".to_owned())),
                ],
            },
            EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("prev")],
                reasoning: vec![ReasoningBlock {
                    text: Some("old thought".to_owned()),
                    signature: Some("old_sig".to_owned()),
                }],
                calls: Vec::new(),
            }),
            EventKind::CapabilityResult {
                call_id: "t1".to_owned(),
                parts: vec![Part::text("res1")],
                is_error: false,
            },
            EventKind::CapabilityResult {
                call_id: "t2".to_owned(),
                parts: vec![Part::text("res2")],
                is_error: true,
            },
        ],
    }
}

fn assert_inline_attachment_header(block: &serde_json::Value, expected_mime: &str) {
    assert_eq!(block["type"], "text");
    assert!(
        block["text"]
            .as_str()
            .is_some_and(|t| t.contains("[attachment blob_id=") && t.contains(expected_mime))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn anthropic_injects_cache_breakpoints_materializes_pdf_and_preserves_thinking_signature()
-> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"cache_read_input_tokens\":400,\"cache_creation_input_tokens\":100,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"reading pdf\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_anth_1\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Summary done\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":35}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "anthropic".to_owned(),
        ProviderConfig::new(
            WireProtocol::Anthropic,
            server.url(),
            Some("sk-ant-test".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;

    let blobs = InMemoryBlobStore::new();
    let pdf_id = blobs
        .put(BlobData::new(
            "application/pdf",
            Some("q4.pdf".to_owned()),
            sample_pdf_bytes(1),
        ))
        .await?;

    let ctx = sample_anthropic_context(pdf_id);
    let caps = vec![CapabilitySpec {
        name: "send".to_owned(),
        description: "Send reply".to_owned(),
        params_schema: json!({"type":"object"}),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    }];
    let cancel = CancelToken::new();

    let outcome = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
                context: &ctx,
                capabilities: &caps,
                temperature: Some(0.5),
                max_tokens: Some(4096),
                reasoning_effort: Some(proto::ReasoningEffort::Low),
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;

    // Verify headers, Zone 0 cache_control breakpoints, Base64 PDF document block, coalesced tool_results.
    let recorded = server.recorded();
    assert_eq!(recorded[0].path, "/messages");
    assert_eq!(recorded[0].header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(recorded[0].header("anthropic-version"), Some("2023-06-01"));
    let req_json = recorded[0].json_body()?;
    assert_eq!(req_json["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(req_json["tools"][0]["cache_control"]["type"], "ephemeral");
    // Rolling messages cache breakpoints: stable penultimate assistant text (skipping thinking)
    // plus final user tool_result block, totaling <= 4 breakpoints overall.
    assert!(req_json["messages"][1]["content"][0]["cache_control"].is_null());
    assert_eq!(
        req_json["messages"][1]["content"][1]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(req_json["messages"][2]["content"][0]["cache_control"].is_null());
    assert_eq!(
        req_json["messages"][2]["content"][1]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(req_json["messages"][0]["content"][0]["cache_control"].is_null());
    assert!(req_json["messages"][0]["content"][1]["cache_control"].is_null());
    assert_inline_attachment_header(&req_json["messages"][0]["content"][1], "application/pdf");
    assert_eq!(req_json["messages"][0]["content"][2]["type"], "document");
    assert_eq!(
        req_json["messages"][0]["content"][2]["source"]["media_type"],
        "application/pdf"
    );
    assert_eq!(
        req_json["messages"][1]["content"][0]["signature"],
        "old_sig"
    );
    // Adjacent CapabilityResults coalesced into one `user` message with 2 `tool_result` blocks.
    assert_eq!(req_json["messages"][2]["role"], "user");
    assert_eq!(
        req_json["messages"][2]["content"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(req_json["messages"][2]["content"][1]["is_error"], true);

    assert_eq!(outcome.finish_reason, FinishReason::Stop);
    assert_eq!(
        outcome.turn.reasoning[0].signature.as_deref(),
        Some("sig_anth_1")
    );
    assert_eq!(outcome.usage.input_tokens, 50);
    assert_eq!(outcome.usage.cached_read_tokens, 400);
    assert_eq!(outcome.usage.cached_write_tokens, 100);
    assert_eq!(outcome.usage.output_tokens, 35);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_respects_model_max_output_tokens_and_emits_initial_thinking() -> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"seed thought\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\" + more\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    let mut provider = ProviderConfig::new(
        WireProtocol::Anthropic,
        server.url(),
        Some("sk-ant".to_owned()),
    );
    provider.models.insert(
        "claude-compact".to_owned(),
        oracle::ModelOverride {
            max_output_tokens: Some(4096),
            ..oracle::ModelOverride::default()
        },
    );
    cfg.providers.insert("anthropic".to_owned(), provider);
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("hi")],
        }],
    };
    let reasoning_deltas = std::sync::Mutex::new(Vec::new());
    let outcome = router
        .infer(
            InferRequest {
                model: "anthropic/claude-compact",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &cancel,
            &|delta| {
                if let kernel::oracle::InferDelta::Reasoning(r) = delta {
                    reasoning_deltas
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(r.to_owned());
                }
            },
        )
        .await?;

    let req_json = server.recorded()[0].json_body()?;
    assert_eq!(req_json["max_tokens"], 4096);
    assert_eq!(
        *reasoning_deltas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["seed thought", " + more"]
    );
    assert_eq!(
        outcome.turn.reasoning[0].text.as_deref(),
        Some("seed thought + more")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_live_media_policy_enforces_reverse_order_budget_across_user_and_tool_results()
-> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "anthropic".to_owned(),
        ProviderConfig::new(
            WireProtocol::Anthropic,
            server.url(),
            Some("sk-ant".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;
    router.set_media_policy(MediaPolicy {
        max_inline_blobs_per_request: 1,
        ..MediaPolicy::default()
    })?;

    let blobs = InMemoryBlobStore::new();
    let old_pdf = blobs
        .put(BlobData::new(
            "application/pdf",
            Some("old.pdf".to_owned()),
            sample_pdf_bytes(1),
        ))
        .await?;
    let new_img = blobs
        .put(BlobData::new(
            "image/png",
            Some("latest.png".to_owned()),
            sample_png_bytes(8, 8),
        ))
        .await?;

    let ctx = Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::blob(
                    old_pdf,
                    "application/pdf",
                    Some("old.pdf".to_owned()),
                )],
            },
            EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("calling")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            }),
            EventKind::CapabilityResult {
                call_id: "t1".to_owned(),
                parts: vec![Part::blob(
                    new_img,
                    "image/png",
                    Some("latest.png".to_owned()),
                )],
                is_error: false,
            },
        ],
    };
    let cancel = CancelToken::new();
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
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
    // Older User PDF degraded to text placeholder; newer tool_result image won the 1-blob budget!
    assert_eq!(body["messages"][0]["content"][0]["type"], "text");
    assert!(
        body["messages"][0]["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("old.pdf") && t.contains("count limit (1)"))
    );
    assert_inline_attachment_header(
        &body["messages"][2]["content"][0]["content"][0],
        "image/png",
    );
    assert_eq!(
        body["messages"][2]["content"][0]["content"][1]["type"],
        "image"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn anthropic_records_args_parse_error_and_replays_valid_empty_object_input() -> TestResult {
    let server = MockServer::start(vec![
        MockResponse::sse(&[
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_bad\",\"name\":\"send\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"target\\\": \"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_str\",\"name\":\"send\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"hello\\\"\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":8}}\n\n",
        ]),
        MockResponse::sse(&[
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        ]),
    ])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "anthropic".to_owned(),
        ProviderConfig::new(WireProtocol::Anthropic, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();

    let ctx1 = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("hi")],
        }],
    };
    let out1 = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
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
    assert_eq!(out1.turn.calls[0].args, json!({}));
    assert!(
        out1.turn.calls[0]
            .args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("EOF") && e.contains("raw:"))
    );
    assert_eq!(out1.turn.calls[1].args, json!({}));
    assert!(
        out1.turn.calls[1]
            .args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("expected a JSON object for arguments, got string"))
    );

    // Replaying `tool_use` on the follow-up turn MUST send JSON object `{}` for `input`.
    let ctx2 = Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("hi")],
            },
            EventKind::Assistant(out1.turn),
            EventKind::CapabilityResult {
                call_id: "toolu_bad".to_owned(),
                parts: vec![Part::text("[invalid_json_arguments] bad")],
                is_error: true,
            },
            EventKind::CapabilityResult {
                call_id: "toolu_str".to_owned(),
                parts: vec![Part::text("[invalid_json_arguments] str")],
                is_error: true,
            },
        ],
    };
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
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

    let replay = server.recorded()[1].json_body()?;
    assert_eq!(replay["messages"][1]["content"][0]["input"], json!({}));
    assert_eq!(replay["messages"][1]["content"][1]["input"], json!({}));
    Ok(())
}

fn count_cache_control_blocks(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Array(items) => items.iter().map(count_cache_control_blocks).sum(),
        serde_json::Value::Object(map) => {
            let own = usize::from(map.contains_key("cache_control"));
            own + map.values().map(count_cache_control_blocks).sum::<usize>()
        }
        _ => 0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn anthropic_rolling_cache_skips_thinking_and_empty_text_within_four_breakpoints()
-> TestResult {
    let ok_sse = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
    ];
    let server = MockServer::start(vec![
        MockResponse::sse(&ok_sse),
        MockResponse::sse(&ok_sse),
        MockResponse::sse(&ok_sse),
    ])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "anthropic".to_owned(),
        ProviderConfig::new(WireProtocol::Anthropic, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let caps = vec![CapabilitySpec {
        name: "send".to_owned(),
        description: "Send reply".to_owned(),
        params_schema: json!({"type":"object"}),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    }];

    // Case 1: Penultimate assistant contains ONLY thinking (not cacheable); rolling breakpoint
    // falls back to earlier user message while trailing user skips empty trailing text part.
    let ctx_thinking_only = Context {
        system: vec![Part::text("Static system")],
        items: vec![
            EventKind::User {
                parts: vec![Part::text("earlier turn")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: vec![ReasoningBlock {
                    text: Some("only thought".to_owned()),
                    signature: Some("sig_only".to_owned()),
                }],
                calls: Vec::new(),
            }),
            EventKind::User {
                parts: vec![Part::text("current turn"), Part::text("")],
            },
        ],
    };
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
                context: &ctx_thinking_only,
                capabilities: &caps,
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

    let body1 = server.recorded()[0].json_body()?;
    assert_eq!(count_cache_control_blocks(&body1), 4);
    assert!(body1["messages"][1]["content"][0]["cache_control"].is_null());
    assert_eq!(
        body1["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        body1["messages"][2]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(body1["messages"][2]["content"][1]["cache_control"].is_null());

    // Case 2: Single-message context places exactly 1 message breakpoint (3 total with system+tools).
    let ctx_single = Context {
        system: vec![Part::text("Static system")],
        items: vec![EventKind::User {
            parts: vec![Part::text("hello")],
        }],
    };
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
                context: &ctx_single,
                capabilities: &caps,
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

    let body2 = server.recorded()[1].json_body()?;
    assert_eq!(count_cache_control_blocks(&body2), 3);
    assert_eq!(
        body2["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );

    // Case 3: Whitespace-only system/text and empty tool_result blocks never receive cache_control.
    let ctx_blank = Context {
        system: vec![Part::text("   \n\t  ")],
        items: vec![
            EventKind::User {
                parts: vec![Part::text("real turn"), Part::text("   \n")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![proto::capability::CapabilityCall::new(
                    "c_empty",
                    "send",
                    json!({}),
                )],
            }),
            EventKind::CapabilityResult {
                call_id: "c_empty".to_owned(),
                parts: Vec::new(),
                is_error: false,
            },
        ],
    };
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
                context: &ctx_blank,
                capabilities: &caps,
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

    let body3 = server.recorded()[2].json_body()?;
    assert!(body3["system"].is_null());
    // Trailing empty tool_result gets no breakpoint; breakpoints land on assistant tool_use,
    // user message's non-whitespace text block (not trailing whitespace text), and tools (3 total).
    assert!(body3["messages"][2]["content"][0]["cache_control"].is_null());
    assert_eq!(
        body3["messages"][1]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        body3["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(body3["messages"][0]["content"][1]["cache_control"].is_null());
    assert_eq!(count_cache_control_blocks(&body3), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_reasoning_effort_off_preserves_temperature_and_max_clamps_budget() -> TestResult
{
    let sse = MockResponse::sse(&[
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]);
    let server = MockServer::start(vec![sse.clone(), sse]).await?;

    let mut cfg = OracleConfig::default();
    let mut provider = ProviderConfig::new(
        WireProtocol::Anthropic,
        server.url(),
        Some("sk-ant-test".to_owned()),
    );
    provider.models.insert(
        "claude-sonnet-4-6".to_owned(),
        oracle::ModelOverride {
            max_output_tokens: Some(12_000),
            ..oracle::ModelOverride::default()
        },
    );
    cfg.providers.insert("anthropic".to_owned(), provider);
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("hello")],
        }],
    };

    // 1. `ReasoningEffort::Off` omits `thinking` and preserves `temperature`.
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
                context: &ctx,
                capabilities: &[],
                temperature: Some(0.3),
                max_tokens: Some(4096),
                reasoning_effort: Some(proto::ReasoningEffort::Off),
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;

    // 2. `ReasoningEffort::Max` enables thinking clamped to `model_max_output - 1024`, omits `temperature`.
    let _ = router
        .infer(
            InferRequest {
                model: "anthropic/claude-sonnet-4-6",
                context: &ctx,
                capabilities: &[],
                temperature: Some(0.3),
                max_tokens: Some(4096),
                reasoning_effort: Some(proto::ReasoningEffort::Max),
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;

    let recorded = server.recorded();
    let off_body = recorded[0].json_body()?;
    assert!(off_body.get("thinking").is_none());
    assert!(off_body.get("temperature").is_some());

    let max_body = recorded[1].json_body()?;
    assert_eq!(max_body["thinking"]["type"], "enabled");
    assert_eq!(max_body["thinking"]["budget_tokens"], 10_976);
    assert!(max_body.get("temperature").is_none());
    assert!(max_body["max_tokens"].as_u64().unwrap_or(0) > 10_976);
    Ok(())
}
