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
use crate::mock_server::{MockResponse, MockServer, sample_png_bytes};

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
            sample_png_bytes(8, 8),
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
                calls: vec![CapabilityCall::new("call_prev_1", "query_bots", json!({}))],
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
                model: "google/gemini-4-argon",
                context: &ctx,
                capabilities: &[],
                temperature: Some(0.1),
                max_tokens: Some(1024),
                reasoning_effort: Some(proto::ReasoningEffort::High),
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
        "/models/gemini-4-argon:streamGenerateContent?alt=sse"
    );
    assert!(!recorded[0].path.contains("gm-header-key"));
    assert_eq!(recorded[0].header("x-goog-api-key"), Some("gm-header-key"));

    let req_json = recorded[0].json_body()?;
    assert!(
        req_json["contents"][0]["parts"][1]["text"]
            .as_str()
            .is_some_and(|t| t.contains("[attachment blob_id=") && t.contains("image/png"))
    );
    assert_eq!(
        req_json["contents"][0]["parts"][2]["inlineData"]["mimeType"],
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_preserves_multi_call_signatures_unique_ids_and_deep_merges_extra() -> TestResult {
    let server = MockServer::start(vec![
        MockResponse::sse(&[
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"tool_a\",\"args\":{}},\"thoughtSignature\":\"sig_a\"},{\"functionCall\":{\"name\":\"tool_b\",\"args\":{}},\"thoughtSignature\":\"sig_b\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        ]),
        MockResponse::sse(&[
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"tool_c\",\"args\":{}}}]},\"finishReason\":\"STOP\"}]}\n\n",
        ]),
    ])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "google".to_owned(),
        ProviderConfig::new(WireProtocol::Gemini, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();

    let ctx1 = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("step 1")],
        }],
    };
    let extra = json!({ "generationConfig": { "topP": 0.8 } });
    let turn1 = router
        .infer(
            InferRequest {
                model: "google/gemini-4-argon",
                context: &ctx1,
                capabilities: &[],
                temperature: Some(0.2),
                max_tokens: Some(512),
                reasoning_effort: Some(proto::ReasoningEffort::Low),
                extra: extra.as_object(),
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;

    assert_eq!(turn1.turn.calls.len(), 2);
    assert_ne!(turn1.turn.calls[0].call_id, turn1.turn.calls[1].call_id);

    // Replay turn1 into turn2: both functionCall thoughtSignatures must replay directly on their calls,
    // and synthetic call IDs in turn2 must never collide with turn1.
    let ctx2 = Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("step 1")],
            },
            EventKind::Assistant(turn1.turn.clone()),
            EventKind::CapabilityResult {
                call_id: turn1.turn.calls[0].call_id.clone(),
                parts: vec![Part::text("res_a")],
                is_error: false,
            },
            EventKind::CapabilityResult {
                call_id: turn1.turn.calls[1].call_id.clone(),
                parts: vec![Part::text("res_b")],
                is_error: false,
            },
        ],
    };
    let turn2 = router
        .infer(
            InferRequest {
                model: "google/gemini-4-argon",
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

    assert_ne!(turn2.turn.calls[0].call_id, turn1.turn.calls[0].call_id);
    assert_ne!(turn2.turn.calls[0].call_id, turn1.turn.calls[1].call_id);

    let recorded = server.recorded();
    let req1 = recorded[0].json_body()?;
    // Deep merge preserved maxOutputTokens + thinkingConfig while adding topP.
    assert_eq!(req1["generationConfig"]["maxOutputTokens"], 512);
    assert_eq!(
        req1["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );
    assert_eq!(req1["generationConfig"]["topP"], 0.8);

    let req2 = recorded[1].json_body()?;
    assert_eq!(req2["contents"][1]["parts"][0]["thoughtSignature"], "sig_a");
    assert_eq!(req2["contents"][1]["parts"][1]["thoughtSignature"], "sig_b");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_nests_multimodal_function_response_parts_with_unique_refs_and_1to1_parity()
-> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"analyzed\"}]},\"finishReason\":\"STOP\"}]}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "google".to_owned(),
        ProviderConfig::new(WireProtocol::Gemini, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let img_a = blobs
        .put(BlobData::new(
            "image/png",
            Some("shot.png".to_owned()),
            sample_png_bytes(8, 8),
        ))
        .await?;
    let img_b = blobs
        .put(BlobData::new(
            "image/png",
            Some("shot.png".to_owned()),
            sample_png_bytes(10, 10),
        ))
        .await?;

    let ctx = Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("compare two shots")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![
                    CapabilityCall::new("g1", "capture", json!({})),
                    CapabilityCall::new("g2", "ping", json!({})),
                ],
            }),
            EventKind::CapabilityResult {
                call_id: "g1".to_owned(),
                parts: vec![
                    Part::text("two images"),
                    Part::blob(img_a, "image/png", Some("shot.png".to_owned())),
                    Part::blob(img_b, "image/png", Some("shot.png".to_owned())),
                ],
                is_error: false,
            },
            EventKind::CapabilityResult {
                call_id: "g2".to_owned(),
                parts: vec![Part::text("pong")],
                is_error: false,
            },
        ],
    };
    let cancel = CancelToken::new();
    let _ = router
        .infer(
            InferRequest {
                model: "google/gemini-4-argon",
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

    let req = server.recorded()[0].json_body()?;
    // Tool turn MUST have strictly 2 parts (1:1 parity with 2 functionCalls, zero sibling inlineData!).
    let tool_parts = req["contents"][2]["parts"]
        .as_array()
        .ok_or("missing tool turn parts")?;
    assert_eq!(tool_parts.len(), 2);

    let fn1 = &tool_parts[0]["functionResponse"];
    assert_eq!(fn1["name"], "capture");
    let fn1_result = fn1["response"]["result"]
        .as_str()
        .ok_or("missing capture result string")?;
    assert!(fn1_result.starts_with("two images\n[attachment blob_id="));
    assert_eq!(fn1_result.matches("[attachment blob_id=").count(), 2);
    assert_eq!(fn1["response"]["attachments"][0]["$ref"], "shot.png");
    assert_eq!(fn1["response"]["attachments"][1]["$ref"], "2_shot.png");
    assert_eq!(fn1["parts"][0]["inlineData"]["displayName"], "shot.png");
    assert_eq!(fn1["parts"][1]["inlineData"]["displayName"], "2_shot.png");
    assert_eq!(fn1["parts"][0]["inlineData"]["mimeType"], "image/png");

    // Text-only functionResponse omits `parts` and `attachments`.
    let fn2 = &tool_parts[1]["functionResponse"];
    assert_eq!(fn2["name"], "ping");
    assert_eq!(fn2["response"]["result"], "pong");
    assert!(fn2.get("parts").is_none());
    assert!(fn2["response"].get("attachments").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_normalizes_non_object_and_omitted_function_call_args() -> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"ping\"}},{\"functionCall\":{\"name\":\"exec\",\"args\":[\"ls\"]}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":4}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "google".to_owned(),
        ProviderConfig::new(WireProtocol::Gemini, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("call tools")],
        }],
    };
    let out = router
        .infer(
            InferRequest {
                model: "google/gemini-4-argon",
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

    assert_eq!(out.turn.calls.len(), 2);
    // Omitted `args` defaults cleanly to `{}` with NO parse error.
    assert_eq!(out.turn.calls[0].args, json!({}));
    assert!(out.turn.calls[0].args_parse_error.is_none());

    // Non-object `args` normalizes to `{}` WITH `args_parse_error`.
    assert_eq!(out.turn.calls[1].args, json!({}));
    assert!(
        out.turn.calls[1]
            .args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("expected a JSON object for arguments, got array"))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_reasoning_effort_off_sets_zero_budget_and_max_sets_32768() -> TestResult {
    let sse = MockResponse::sse(&[
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}]}\n\n",
    ]);
    let server = MockServer::start(vec![sse.clone(), sse]).await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "google".to_owned(),
        ProviderConfig::new(WireProtocol::Gemini, server.url(), Some("k".to_owned())),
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
                    model: "google/gemini-4-argon",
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
    let off_cfg = &recorded[0].json_body()?["generationConfig"]["thinkingConfig"];
    assert_eq!(off_cfg["thinkingBudget"], 0);
    assert!(off_cfg.get("includeThoughts").is_none());

    let max_cfg = &recorded[1].json_body()?["generationConfig"]["thinkingConfig"];
    assert_eq!(max_cfg["includeThoughts"], true);
    assert_eq!(max_cfg["thinkingBudget"], 32_768);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn gemini_serializes_tools_with_parameters_json_schema_and_wire_only_adaptation() -> TestResult
{
    let server = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"ready\"}]},\"finishReason\":\"STOP\"}]}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "google".to_owned(),
        ProviderConfig::new(WireProtocol::Gemini, server.url(), Some("k".to_owned())),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("create notion page")],
        }],
    };

    let builtin_patch = proto::capability::CapabilitySpec::new(
        "patch_bot",
        "Update bot metadata",
        json!({
            "type": "object",
            "properties": {
                "bot_id": { "type": "string" },
                "labels": {
                    "type": "object",
                    "additionalProperties": { "type": ["string", "null"] }
                }
            },
            "required": ["bot_id"],
            "additionalProperties": false
        }),
    );
    let notion_create = proto::capability::CapabilitySpec::new(
        "ext_mcp_notion__notion-create-pages",
        "Create pages in Notion",
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "const": { "type": "string", "description": "Parameter literally named const" },
                "parent": {
                    "oneOf": [
                        { "const": "memory" },
                        {
                            "type": "object",
                            "properties": {
                                "type": { "const": "data_source_id" },
                                "data_source_id": { "type": "string" }
                            },
                            "required": ["data_source_id"],
                            "additionalProperties": false
                        }
                    ]
                }
            },
            "required": ["parent"],
            "additionalProperties": false
        }),
    );
    let caps = vec![builtin_patch, notion_create];

    let _ = router
        .infer(
            InferRequest {
                model: "google/gemini-4-argon",
                context: &ctx,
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

    let body = server.recorded()[0].json_body()?;
    let decls = body["tools"][0]["functionDeclarations"]
        .as_array()
        .ok_or("missing functionDeclarations")?;
    assert_eq!(decls.len(), 2);

    // Must use standard `parametersJsonSchema` (never legacy OpenAPI `parameters`).
    for decl in decls {
        assert!(decl.get("parameters").is_none());
        assert!(decl.get("parametersJsonSchema").is_some());
    }

    // Built-in schema retains `additionalProperties: false` and nullable `type: ["string", "null"]`.
    let patch_schema = &decls[0]["parametersJsonSchema"];
    assert_eq!(patch_schema["additionalProperties"], false);
    assert_eq!(
        patch_schema["properties"]["labels"]["additionalProperties"]["type"],
        json!(["string", "null"])
    );

    // MCP union schema strips `$schema`, keeps literal property named `"const"`, rewrites
    // `oneOf` -> `anyOf`, rewrites `const` -> `enum: [v]`, and preserves every branch!
    let notion_schema = &decls[1]["parametersJsonSchema"];
    assert!(notion_schema.get("$schema").is_none());
    assert_eq!(notion_schema["properties"]["const"]["type"], "string");
    assert!(notion_schema["properties"]["parent"].get("oneOf").is_none());
    let branches = notion_schema["properties"]["parent"]["anyOf"]
        .as_array()
        .ok_or("expected parent.anyOf")?;
    assert_eq!(branches.len(), 2);
    assert_eq!(branches[0], json!({ "type": "string", "enum": ["memory"] }));
    assert_eq!(
        branches[1]["properties"]["type"],
        json!({ "type": "string", "enum": ["data_source_id"] })
    );
    assert_eq!(branches[1]["additionalProperties"], false);
    Ok(())
}
