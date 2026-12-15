// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end mock-SSE tests for the `OpenAI` Responses API (`/responses`) protocol driver.

use std::sync::Mutex;

use kernel::CancelToken;
use kernel::oracle::{Context, FinishReason, InferDelta, InferRequest, Oracle};
use kernel::store::BlobStore;
use oracle::{OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, BlobData, EventKind, Part, ReasoningBlock};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer, sample_pdf_bytes, sample_png_bytes};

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
                reasoning_effort: Some(proto::ReasoningEffort::Medium),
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

fn sample_multimodal_responses_context(img_id: proto::BlobId, pdf_id: proto::BlobId) -> Context {
    let call = |id: &str, name: &str| CapabilityCall::new(id, name, json!({}));
    Context {
        system: Vec::new(),
        items: vec![
            EventKind::User {
                parts: vec![Part::text("inspect artifacts")],
            },
            EventKind::Assistant(AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![
                    call("c_media", "read_blob"),
                    call("c_text", "ping"),
                    call("c_err_img", "capture"),
                ],
            }),
            EventKind::CapabilityResult {
                call_id: "c_media".to_owned(),
                parts: vec![
                    Part::text("loaded"),
                    Part::blob(img_id.clone(), "image/png", Some("ui.png".to_owned())),
                    Part::blob(pdf_id, "application/pdf", Some("report.pdf".to_owned())),
                ],
                is_error: false,
            },
            EventKind::CapabilityResult {
                call_id: "c_text".to_owned(),
                parts: vec![Part::text("pong")],
                is_error: false,
            },
            EventKind::CapabilityResult {
                call_id: "c_err_img".to_owned(),
                parts: vec![Part::blob(img_id, "image/png", Some("err.png".to_owned()))],
                is_error: true,
            },
        ],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_responses_encodes_multimodal_function_call_output_arrays_and_text_strings()
-> TestResult {
    let server = MockServer::start(vec![MockResponse::sse(&[
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"seen\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":50,\"output_tokens\":10}}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiResponses,
            server.url(),
            Some("sk-test".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let img_id = blobs
        .put(BlobData::new(
            "image/png",
            Some("ui.png".to_owned()),
            sample_png_bytes(8, 8),
        ))
        .await?;
    let pdf_id = blobs
        .put(BlobData::new(
            "application/pdf",
            Some("report.pdf".to_owned()),
            sample_pdf_bytes(1),
        ))
        .await?;
    let ctx = sample_multimodal_responses_context(img_id, pdf_id);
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
    let input = body["input"].as_array().ok_or("missing input array")?;
    let fco_media = &input[4];
    assert_eq!(fco_media["type"], "function_call_output");
    assert_eq!(fco_media["call_id"], "c_media");
    assert_eq!(fco_media["output"][0]["type"], "input_text");
    assert_eq!(fco_media["output"][0]["text"], "loaded");
    assert_eq!(fco_media["output"][1]["type"], "input_text");
    assert!(
        fco_media["output"][1]["text"]
            .as_str()
            .is_some_and(|t| t.contains("[attachment blob_id=") && t.contains("image/png"))
    );
    assert_eq!(fco_media["output"][2]["type"], "input_image");
    assert!(
        fco_media["output"][2]["image_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    );
    assert_eq!(fco_media["output"][3]["type"], "input_text");
    assert!(
        fco_media["output"][3]["text"]
            .as_str()
            .is_some_and(|t| t.contains("[attachment blob_id=") && t.contains("report.pdf"))
    );
    assert_eq!(fco_media["output"][4]["type"], "input_file");
    assert_eq!(fco_media["output"][4]["filename"], "report.pdf");
    assert!(
        fco_media["output"][4]["file_data"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:application/pdf;base64,"))
    );

    assert_eq!(input[5]["call_id"], "c_text");
    assert_eq!(input[5]["output"], "pong");
    assert_eq!(input[6]["call_id"], "c_err_img");
    assert_eq!(input[6]["output"][0]["text"], "[tool_error]");
    assert_eq!(input[6]["output"][1]["type"], "input_text");
    assert!(
        input[6]["output"][1]["text"]
            .as_str()
            .is_some_and(|t| t.contains("[attachment blob_id="))
    );
    assert_eq!(input[6]["output"][2]["type"], "input_image");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_responses_records_args_parse_error_for_malformed_and_non_object_args() -> TestResult
{
    let server = MockServer::start(vec![MockResponse::sse(&[
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"c_bad\",\"name\":\"search\"}}\n\n",
        "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"delta\":\"{\\\"q\\\": \"}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_2\",\"call_id\":\"c_num\",\"name\":\"search\"}}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_2\",\"call_id\":\"c_num\",\"name\":\"search\",\"arguments\":\"42\"}}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiResponses,
            server.url(),
            Some("k".to_owned()),
        ),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = Context {
        system: Vec::new(),
        items: vec![EventKind::User {
            parts: vec![Part::text("search")],
        }],
    };
    let out = router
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

    assert_eq!(out.turn.calls.len(), 2);
    assert_eq!(out.turn.calls[0].args, json!({}));
    assert!(
        out.turn.calls[0]
            .args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("EOF") && e.contains("raw:"))
    );
    assert_eq!(out.turn.calls[1].args, json!({}));
    assert!(
        out.turn.calls[1]
            .args_parse_error
            .as_deref()
            .is_some_and(|e| e.contains("expected a JSON object for arguments, got number"))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_responses_reasoning_effort_off_omits_block_and_max_maps_to_high() -> TestResult {
    let sse = MockResponse::sse(&[
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n",
    ]);
    let server = MockServer::start(vec![sse.clone(), sse]).await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "openai".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiResponses,
            server.url(),
            Some("k".to_owned()),
        ),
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
    assert!(recorded[0].json_body()?.get("reasoning").is_none());
    assert_eq!(recorded[1].json_body()?["reasoning"]["effort"], "high");
    Ok(())
}
