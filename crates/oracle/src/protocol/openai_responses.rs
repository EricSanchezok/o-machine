// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `OpenAI` Responses API (`/responses`) streaming protocol driver with native reasoning summary
//! streaming, encrypted reasoning-signature replay, and incremental `function_call` assembly.

use std::collections::BTreeMap;

use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest};
use kernel::{KernelError, OracleErrorKind};
use proto::Value;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, ReasoningBlock};
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::json;

use super::{
    DispatchTarget, PreparedHttpRequest, SseAccumulator, TokenCounts, build_endpoint_url,
    concat_system_text, deep_merge_extra, insert_header, normalize_finish_reason, parse_tool_args,
};
use crate::error::{StreamErrorPayload, classify_stream_error};
use crate::media::{RequestMediaPlan, ResolvedPart, encode_base64};
use crate::sse::SseEvent;

pub(crate) fn build_request(
    target: &DispatchTarget<'_>,
    req: InferRequest<'_>,
    media: &RequestMediaPlan,
) -> kernel::Result<PreparedHttpRequest> {
    let url = build_endpoint_url(&target.provider.base_url, "/responses")?;
    let mut headers = HeaderMap::new();
    if let Some(key) = target.provider.api_key.as_deref() {
        insert_header(&mut headers, "authorization", &format!("Bearer {key}"))?;
    }

    let mut input_items = Vec::new();
    for (item_idx, item) in req.context.items.iter().enumerate() {
        match item {
            EventKind::User { parts } => {
                let resolved = media.resolve_parts(item_idx, parts);
                input_items.push(json!({
                    "role": "user",
                    "content": encode_input_parts(&resolved),
                }));
            }
            EventKind::Assistant(turn) => push_assistant_items(&mut input_items, turn),
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let resolved = media.resolve_parts(item_idx, parts);
                input_items.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": encode_tool_output(&resolved, *is_error),
                }));
            }
        }
    }

    let mut body = json!({
        "model": target.model_id,
        "input": input_items,
        "stream": true,
    });

    if let Some(obj) = body.as_object_mut() {
        let instructions = concat_system_text(&req.context.system);
        if !instructions.is_empty() {
            obj.insert("instructions".to_owned(), Value::String(instructions));
        }
        if !req.capabilities.is_empty() {
            let tools: Vec<Value> = req
                .capabilities
                .iter()
                .map(|cap| {
                    json!({
                        "type": "function",
                        "name": cap.name,
                        "description": cap.description,
                        "parameters": cap.params_schema,
                    })
                })
                .collect();
            obj.insert("tools".to_owned(), Value::Array(tools));
        }
        if let Some(temp) = req.temperature {
            obj.insert("temperature".to_owned(), json!(temp));
        }
        if let Some(max_tokens) = req.max_tokens {
            obj.insert("max_output_tokens".to_owned(), json!(max_tokens));
        }
        if let Some(wire_effort) = match req.reasoning_effort {
            None | Some(proto::ReasoningEffort::Off) => None,
            Some(proto::ReasoningEffort::Low) => Some("low"),
            Some(proto::ReasoningEffort::Medium) => Some("medium"),
            Some(proto::ReasoningEffort::High | proto::ReasoningEffort::Max) => Some("high"),
        } {
            obj.insert(
                "reasoning".to_owned(),
                json!({ "effort": wire_effort, "summary": "auto" }),
            );
            obj.insert("include".to_owned(), json!(["reasoning.encrypted_content"]));
        }
    }
    deep_merge_extra(&mut body, req.extra);

    Ok(PreparedHttpRequest { url, headers, body })
}

fn encode_tool_output(parts: &[ResolvedPart], is_error: bool) -> Value {
    let has_binary = parts
        .iter()
        .any(|part| matches!(part, ResolvedPart::Binary { .. }));
    if !has_binary {
        let joined = parts
            .iter()
            .filter_map(|part| match part {
                ResolvedPart::Text(text) => Some(text.as_str()),
                ResolvedPart::Binary { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = if is_error {
            if joined.is_empty() {
                "[tool_error]".to_owned()
            } else {
                format!("[tool_error]\n{joined}")
            }
        } else {
            joined
        };
        return Value::String(text);
    }

    let mut blocks = Vec::with_capacity(parts.len() + usize::from(is_error));
    if is_error {
        blocks.push(json!({ "type": "input_text", "text": "[tool_error]" }));
    }
    blocks.extend(encode_input_parts(parts));
    Value::Array(blocks)
}

fn encode_input_parts(parts: &[ResolvedPart]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part {
            ResolvedPart::Text(text) => json!({ "type": "input_text", "text": text }),
            ResolvedPart::Binary {
                mime, name, bytes, ..
            } => {
                let b64 = encode_base64(bytes);
                if mime.starts_with("image/") {
                    json!({
                        "type": "input_image",
                        "image_url": format!("data:{mime};base64,{b64}")
                    })
                } else {
                    let filename = name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("document.pdf");
                    json!({
                        "type": "input_file",
                        "filename": filename,
                        "file_data": format!("data:{mime};base64,{b64}")
                    })
                }
            }
        })
        .collect()
}

fn push_assistant_items(out: &mut Vec<Value>, turn: &AssistantTurn) {
    for block in &turn.reasoning {
        if let Some(sig) = block.signature.as_deref() {
            let summary = match block.text.as_deref() {
                Some(text) if !text.is_empty() => {
                    vec![json!({ "type": "summary_text", "text": text })]
                }
                _ => Vec::new(),
            };
            out.push(json!({
                "type": "reasoning",
                "summary": summary,
                "encrypted_content": sig,
            }));
        }
    }

    let text: String = turn
        .parts
        .iter()
        .filter_map(Part::as_text)
        .collect::<Vec<_>>()
        .join("");
    if !text.is_empty() {
        out.push(json!({
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": text }],
        }));
    }

    for call in &turn.calls {
        out.push(json!({
            "type": "function_call",
            "call_id": call.call_id,
            "name": call.name,
            "arguments": serde_json::to_string(&call.args).unwrap_or_else(|_| "{}".to_owned()),
        }));
    }
}

#[derive(Default)]
struct PendingCall {
    call_id: String,
    name: String,
    args_buf: String,
}

pub(crate) struct OpenAiResponsesAccumulator {
    model: String,
    vendor: String,
    text_buf: String,
    streamed_reasoning: String,
    reasoning_blocks: Vec<ReasoningBlock>,
    calls: BTreeMap<usize, PendingCall>,
    finish_reason: Option<FinishReason>,
    tokens: TokenCounts,
}

impl OpenAiResponsesAccumulator {
    pub(crate) fn new(model: &str, vendor: &str) -> Self {
        Self {
            model: model.to_owned(),
            vendor: vendor.to_owned(),
            text_buf: String::new(),
            streamed_reasoning: String::new(),
            reasoning_blocks: Vec::new(),
            calls: BTreeMap::new(),
            finish_reason: None,
            tokens: TokenCounts::default(),
        }
    }

    fn handle_output_item_added(&mut self, ev: &ResponsesEvent) {
        let Some(item) = ev.item.as_ref() else {
            return;
        };
        if item.kind.as_deref() == Some("function_call") {
            let entry = self.calls.entry(ev.output_index.unwrap_or(0)).or_default();
            if let Some(cid) = item.call_id.as_deref().or(item.id.as_deref()) {
                cid.clone_into(&mut entry.call_id);
            }
            if let Some(name) = item.name.as_deref() {
                name.clone_into(&mut entry.name);
            }
            if let Some(args) = item.arguments.as_deref()
                && !args.is_empty()
            {
                args.clone_into(&mut entry.args_buf);
            }
        }
    }

    fn handle_output_item_done(&mut self, ev: &ResponsesEvent) {
        let Some(item) = ev.item.as_ref() else {
            return;
        };
        match item.kind.as_deref() {
            Some("function_call") => {
                let entry = self.calls.entry(ev.output_index.unwrap_or(0)).or_default();
                if let Some(cid) = item.call_id.as_deref().or(item.id.as_deref()) {
                    cid.clone_into(&mut entry.call_id);
                }
                if let Some(name) = item.name.as_deref() {
                    name.clone_into(&mut entry.name);
                }
                if let Some(args) = item.arguments.as_deref()
                    && !args.is_empty()
                {
                    args.clone_into(&mut entry.args_buf);
                }
            }
            Some("reasoning") => {
                let summary_text: String = item
                    .summary
                    .iter()
                    .filter_map(|s| s.text.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = if summary_text.is_empty() {
                    None
                } else {
                    Some(summary_text)
                };
                if text.is_some() || item.encrypted_content.is_some() {
                    self.reasoning_blocks.push(ReasoningBlock {
                        text,
                        signature: item.encrypted_content.clone(),
                    });
                }
            }
            _ => {}
        }
    }

    fn apply_response_envelope(&mut self, resp: &ResponsesEnvelope, kind: &str) {
        if let Some(usage) = resp.usage.as_ref() {
            let cached_read = usage
                .input_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
                .unwrap_or(0);
            let reasoning = usage
                .output_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens)
                .unwrap_or(0);
            self.tokens = TokenCounts {
                input: usage.input_tokens.saturating_sub(cached_read),
                cached_read,
                cached_write: 0,
                output: usage.output_tokens.saturating_sub(reasoning),
                reasoning,
            };
        }
        if kind == "response.incomplete" {
            let reason = resp
                .incomplete_details
                .as_ref()
                .and_then(|d| d.reason.as_deref());
            self.finish_reason = Some(match reason {
                Some("content_filter") => FinishReason::ContentFilter,
                _ => FinishReason::MaxTokens,
            });
        }
    }
}

impl SseAccumulator for OpenAiResponsesAccumulator {
    fn on_event(
        &mut self,
        event: SseEvent,
        emit: &mut dyn FnMut(InferDelta<'_>),
    ) -> kernel::Result<()> {
        let trimmed = event.data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        let parsed: ResponsesEvent = serde_json::from_str(trimmed).map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("decode openai_responses SSE event failed: {err}"),
            )
        })?;
        let ev_type = parsed
            .kind
            .as_deref()
            .or(event.event.as_deref())
            .unwrap_or("");

        match ev_type {
            "response.output_text.delta" => {
                if let Some(delta) = parsed.delta.as_deref()
                    && !delta.is_empty()
                {
                    emit(InferDelta::Text(delta));
                    self.text_buf.push_str(delta);
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = parsed.delta.as_deref()
                    && !delta.is_empty()
                {
                    emit(InferDelta::Reasoning(delta));
                    self.streamed_reasoning.push_str(delta);
                }
            }
            "response.output_item.added" => self.handle_output_item_added(&parsed),
            "response.function_call_arguments.delta" => {
                if let Some(delta) = parsed.delta.as_deref() {
                    let entry = self
                        .calls
                        .entry(parsed.output_index.unwrap_or(0))
                        .or_default();
                    entry.args_buf.push_str(delta);
                }
            }
            "response.output_item.done" => self.handle_output_item_done(&parsed),
            "response.completed" | "response.incomplete" => {
                if let Some(resp) = parsed.response.as_ref() {
                    self.apply_response_envelope(resp, ev_type);
                }
            }
            "response.failed" | "error" => {
                let err_obj = parsed
                    .response
                    .as_ref()
                    .and_then(|r| r.error.as_ref())
                    .or(parsed.error.as_ref());
                let (code, kind, msg) = match err_obj {
                    Some(err) => (
                        err.code.as_deref(),
                        err.kind.as_deref(),
                        err.message.as_deref().unwrap_or(trimmed),
                    ),
                    None => (None, None, trimmed),
                };
                return Err(classify_stream_error(
                    &self.vendor,
                    StreamErrorPayload {
                        status: None,
                        code,
                        kind,
                        message: msg,
                    },
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self, cancelled: bool, ttft_ms: Option<u64>, latency_ms: u64) -> InferOutcome {
        let parts = if self.text_buf.is_empty() {
            Vec::new()
        } else {
            vec![Part::text(self.text_buf)]
        };
        let reasoning = if !self.reasoning_blocks.is_empty() {
            self.reasoning_blocks
        } else if !self.streamed_reasoning.is_empty() {
            vec![ReasoningBlock {
                text: Some(self.streamed_reasoning),
                signature: None,
            }]
        } else {
            Vec::new()
        };
        let calls = if cancelled {
            Vec::new()
        } else {
            self.calls
                .into_iter()
                .filter(|(_, call)| !call.name.is_empty())
                .map(|(idx, call)| {
                    let (args, args_parse_error) = parse_tool_args(&call.args_buf);
                    CapabilityCall {
                        call_id: if call.call_id.is_empty() {
                            format!("resp_call_{idx}")
                        } else {
                            call.call_id
                        },
                        name: call.name,
                        args,
                        args_parse_error,
                    }
                })
                .collect()
        };

        let finish_reason =
            normalize_finish_reason(cancelled, self.finish_reason, !calls.is_empty());

        InferOutcome {
            turn: AssistantTurn {
                parts,
                reasoning,
                calls,
            },
            usage: self
                .tokens
                .into_usage(self.model, self.vendor, ttft_ms, latency_ms),
            finish_reason,
        }
    }
}

#[derive(Deserialize)]
struct ResponsesEvent {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    output_index: Option<usize>,
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    item: Option<ResponsesItem>,
    #[serde(default)]
    response: Option<ResponsesEnvelope>,
    #[serde(default)]
    error: Option<ResponsesError>,
}

#[derive(Deserialize)]
struct ResponsesItem {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    encrypted_content: Option<String>,
    #[serde(default)]
    summary: Vec<ResponsesSummaryPart>,
}

#[derive(Deserialize)]
struct ResponsesSummaryPart {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct ResponsesEnvelope {
    #[serde(default)]
    usage: Option<ResponsesUsage>,
    #[serde(default)]
    incomplete_details: Option<IncompleteDetails>,
    #[serde(default)]
    error: Option<ResponsesError>,
}

#[derive(Deserialize)]
struct IncompleteDetails {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct ResponsesError {
    #[serde(default)]
    code: Option<String>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct ResponsesUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    input_tokens_details: Option<ResponsesInputDetails>,
    #[serde(default)]
    output_tokens_details: Option<ResponsesOutputDetails>,
}

#[derive(Deserialize)]
struct ResponsesInputDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct ResponsesOutputDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}
