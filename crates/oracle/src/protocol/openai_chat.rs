// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `OpenAI` Chat Completions (`/chat/completions`) streaming protocol driver covering `OpenAI`,
//! `DeepSeek`, Qwen/DashScope, Moonshot/Kimi, Zhipu/GLM, `OpenRouter`, Groq, xAI, Ollama, and vLLM.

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
    let url = build_endpoint_url(&target.provider.base_url, "/chat/completions")?;
    let mut headers = HeaderMap::new();
    if let Some(key) = target.provider.api_key.as_deref() {
        insert_header(&mut headers, "authorization", &format!("Bearer {key}"))?;
    }

    let mut messages = Vec::new();
    let system_text = concat_system_text(&req.context.system);
    if !system_text.is_empty() {
        messages.push(json!({ "role": "system", "content": system_text }));
    }

    // OpenAI Chat Completions restricts `role: "tool"` to text and requires every tool reply for
    // an assistant batch to appear contiguously. Queue binary attachments across contiguous
    // `CapabilityResult` items, then flush them once (coalescing into an immediately following
    // `User` turn to prevent adjacent `user` -> `user` messages on strict gateways).
    let mut pending_tool_attachments: Vec<ResolvedPart> = Vec::new();
    for (item_idx, item) in req.context.items.iter().enumerate() {
        match item {
            EventKind::User { parts } => {
                let mut combined = std::mem::take(&mut pending_tool_attachments);
                combined.extend(media.resolve_parts(item_idx, parts));
                messages.push(json!({ "role": "user", "content": encode_user_content(&combined) }));
            }
            EventKind::Assistant(turn) => {
                flush_tool_attachments(&mut messages, &mut pending_tool_attachments);
                messages.push(encode_assistant_turn(
                    turn,
                    target.interleaved_reasoning_field,
                ));
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let resolved = media.resolve_parts(item_idx, parts);
                let content = encode_chat_tool_result(
                    call_id,
                    resolved,
                    *is_error,
                    &mut pending_tool_attachments,
                );
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": content,
                }));
            }
        }
    }
    flush_tool_attachments(&mut messages, &mut pending_tool_attachments);

    let mut body = json!({
        "model": target.model_id,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });

    if let Some(obj) = body.as_object_mut() {
        if !req.capabilities.is_empty() {
            let tools: Vec<Value> = req
                .capabilities
                .iter()
                .map(|cap| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": cap.name,
                            "description": cap.description,
                            "parameters": cap.params_schema,
                        }
                    })
                })
                .collect();
            obj.insert("tools".to_owned(), Value::Array(tools));
        }
        if let Some(temp) = req.temperature {
            obj.insert("temperature".to_owned(), json!(temp));
        }
        if let Some(max_tokens) = req.max_tokens {
            obj.insert("max_tokens".to_owned(), json!(max_tokens));
        }
        if let Some(wire_effort) = match req.reasoning_effort {
            None | Some(proto::ReasoningEffort::Off) => None,
            Some(proto::ReasoningEffort::Low) => Some("low"),
            Some(proto::ReasoningEffort::Medium) => Some("medium"),
            Some(proto::ReasoningEffort::High | proto::ReasoningEffort::Max) => Some("high"),
        } {
            obj.insert("reasoning_effort".to_owned(), json!(wire_effort));
        }
    }
    deep_merge_extra(&mut body, req.extra);

    Ok(PreparedHttpRequest { url, headers, body })
}

fn flush_tool_attachments(messages: &mut Vec<Value>, pending: &mut Vec<ResolvedPart>) {
    if !pending.is_empty() {
        let parts = std::mem::take(pending);
        messages.push(json!({ "role": "user", "content": encode_user_content(&parts) }));
    }
}

fn encode_chat_tool_result(
    call_id: &str,
    resolved: Vec<ResolvedPart>,
    is_error: bool,
    pending_attachments: &mut Vec<ResolvedPart>,
) -> String {
    let mut text_lines = Vec::new();
    for part in resolved {
        match part {
            ResolvedPart::Text(text) => text_lines.push(text),
            ResolvedPart::Binary {
                id,
                mime,
                name,
                bytes,
            } => {
                let inline_header =
                    crate::media::format_inline_blob_header(&id, &mime, name.as_deref());
                if text_lines.last().is_some_and(|prev| prev == &inline_header) {
                    text_lines.pop();
                }
                let label = name.as_deref().unwrap_or("attachment");
                text_lines.push(format!(
                    "[binary attachment '{label}' ({mime}, blob_id={id}) attached in following user message]"
                ));
                pending_attachments.push(ResolvedPart::Text(format!(
                    "[tool attachment from call_id={call_id} blob_id={id} ({label}, {mime})]"
                )));
                pending_attachments.push(ResolvedPart::Binary {
                    id,
                    mime,
                    name,
                    bytes,
                });
            }
        }
    }
    let body = text_lines.join("\n");
    if is_error {
        if body.is_empty() {
            "[tool_error]".to_owned()
        } else {
            format!("[tool_error]\n{body}")
        }
    } else {
        body
    }
}

fn encode_user_content(parts: &[ResolvedPart]) -> Value {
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
        return Value::String(joined);
    }

    let blocks: Vec<Value> = parts
        .iter()
        .map(|part| match part {
            ResolvedPart::Text(text) => json!({ "type": "text", "text": text }),
            ResolvedPart::Binary {
                mime, name, bytes, ..
            } => encode_binary_block(mime, name.as_deref(), bytes),
        })
        .collect();
    Value::Array(blocks)
}

fn encode_binary_block(mime: &str, name: Option<&str>, bytes: &[u8]) -> Value {
    let b64 = encode_base64(bytes);
    if mime.starts_with("image/") {
        json!({
            "type": "image_url",
            "image_url": { "url": format!("data:{mime};base64,{b64}") }
        })
    } else if mime == "application/pdf" {
        let filename = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("document.pdf");
        json!({
            "type": "file",
            "file": {
                "filename": filename,
                "file_data": format!("data:application/pdf;base64,{b64}")
            }
        })
    } else {
        let fmt = if mime == "audio/wav" { "wav" } else { "mp3" };
        json!({
            "type": "input_audio",
            "input_audio": { "data": b64, "format": fmt }
        })
    }
}

fn encode_assistant_turn(turn: &AssistantTurn, interleaved_reasoning_field: Option<&str>) -> Value {
    let mut text_segments = Vec::new();
    for part in &turn.parts {
        if let Part::Text { text } = part {
            text_segments.push(text.as_str());
        }
    }
    let content = if text_segments.is_empty() {
        Value::Null
    } else {
        Value::String(text_segments.join(""))
    };

    let mut msg = serde_json::Map::new();
    msg.insert("role".to_owned(), json!("assistant"));
    msg.insert("content".to_owned(), content);

    if let Some(field) = interleaved_reasoning_field {
        let reasoning_text: String = turn
            .reasoning
            .iter()
            .filter_map(|block| block.text.as_deref())
            .collect();
        if !reasoning_text.is_empty() {
            msg.insert(field.to_owned(), Value::String(reasoning_text));
        }
    }

    if !turn.calls.is_empty() {
        let tool_calls: Vec<Value> = turn
            .calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.call_id,
                    "type": "function",
                    "function": {
                        "name": call.name,
                        "arguments": serde_json::to_string(&call.args).unwrap_or_else(|_| "{}".to_owned()),
                    }
                })
            })
            .collect();
        msg.insert("tool_calls".to_owned(), Value::Array(tool_calls));
    }
    Value::Object(msg)
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    args_buf: String,
}

pub(crate) struct OpenAiChatAccumulator {
    model: String,
    vendor: String,
    text_buf: String,
    reasoning_buf: String,
    tool_calls: BTreeMap<usize, PendingToolCall>,
    finish_reason: Option<FinishReason>,
    tokens: TokenCounts,
}

impl OpenAiChatAccumulator {
    pub(crate) fn new(model: &str, vendor: &str) -> Self {
        Self {
            model: model.to_owned(),
            vendor: vendor.to_owned(),
            text_buf: String::new(),
            reasoning_buf: String::new(),
            tool_calls: BTreeMap::new(),
            finish_reason: None,
            tokens: TokenCounts::default(),
        }
    }
}

impl SseAccumulator for OpenAiChatAccumulator {
    fn on_event(
        &mut self,
        event: SseEvent,
        emit: &mut dyn FnMut(InferDelta<'_>),
    ) -> kernel::Result<()> {
        let trimmed = event.data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        let chunk: ChatChunk = serde_json::from_str(trimmed).map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("decode openai_chat SSE chunk failed: {err}"),
            )
        })?;

        if let Some(err_obj) = chunk.error {
            let status = err_obj
                .code
                .as_ref()
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok());
            let code = err_obj.code.as_ref().and_then(Value::as_str);
            let msg = err_obj.message.as_deref().unwrap_or(trimmed);
            return Err(classify_stream_error(
                &self.vendor,
                StreamErrorPayload {
                    status,
                    code,
                    kind: err_obj.kind.as_deref(),
                    message: msg,
                },
            ));
        }

        if let Some(usage) = chunk.usage {
            let cached_read = usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
                .or(usage.prompt_cache_hit_tokens)
                .unwrap_or(0);
            let reasoning = usage
                .completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens)
                .unwrap_or(0);
            self.tokens = TokenCounts {
                input: usage.prompt_tokens.saturating_sub(cached_read),
                cached_read,
                cached_write: 0,
                output: usage.completion_tokens.saturating_sub(reasoning),
                reasoning,
            };
        }

        for choice in chunk.choices {
            if let Some(delta) = choice.delta {
                if let Some(reasoning) = delta.reasoning_content.or(delta.reasoning)
                    && !reasoning.is_empty()
                {
                    emit(InferDelta::Reasoning(&reasoning));
                    self.reasoning_buf.push_str(&reasoning);
                }
                if let Some(content) = delta.content
                    && !content.is_empty()
                {
                    emit(InferDelta::Text(&content));
                    self.text_buf.push_str(&content);
                }
                for tc in delta.tool_calls {
                    let entry = self.tool_calls.entry(tc.index).or_default();
                    if let Some(id) = tc.id
                        && !id.is_empty()
                    {
                        entry.id = id;
                    }
                    if let Some(func) = tc.function {
                        if let Some(name) = func.name
                            && !name.is_empty()
                        {
                            // Guard against OpenAI-compatible vendors that repeat the full function
                            // name on every subsequent delta chunk.
                            if entry.name.is_empty() {
                                entry.name = name;
                            } else if entry.name != name {
                                entry.name.push_str(&name);
                            }
                        }
                        if let Some(args) = func.arguments {
                            entry.args_buf.push_str(&args);
                        }
                    }
                }
            }
            if let Some(reason) = choice.finish_reason.as_deref() {
                self.finish_reason = Some(map_chat_finish_reason(reason));
            }
        }
        Ok(())
    }

    fn finish(self, cancelled: bool, ttft_ms: Option<u64>, latency_ms: u64) -> InferOutcome {
        let parts = if self.text_buf.is_empty() {
            Vec::new()
        } else {
            vec![Part::text(self.text_buf)]
        };
        let reasoning = if self.reasoning_buf.is_empty() {
            Vec::new()
        } else {
            vec![ReasoningBlock {
                text: Some(self.reasoning_buf),
                signature: None,
            }]
        };
        let calls = if cancelled {
            Vec::new()
        } else {
            self.tool_calls
                .into_iter()
                .filter(|(_, tc)| !tc.name.is_empty())
                .map(|(idx, tc)| {
                    let (args, args_parse_error) = parse_tool_args(&tc.args_buf);
                    CapabilityCall {
                        call_id: if tc.id.is_empty() {
                            format!("chat_call_{idx}")
                        } else {
                            tc.id
                        },
                        name: tc.name,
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

fn map_chat_finish_reason(raw: &str) -> FinishReason {
    match raw {
        "tool_calls" | "function_call" => FinishReason::ToolCalls,
        "length" => FinishReason::MaxTokens,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

#[derive(Deserialize)]
struct ChatChunk {
    #[serde(default)]
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
    #[serde(default)]
    error: Option<ChatError>,
}

#[derive(Deserialize)]
struct ChatError {
    #[serde(default)]
    code: Option<Value>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct ChatChoice {
    #[serde(default)]
    delta: Option<ChatDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChatDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChatToolCallDelta>,
}

#[derive(Deserialize)]
struct ChatToolCallDelta {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChatFunctionDelta>,
}

#[derive(Deserialize)]
struct ChatFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct ChatUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u64>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionTokensDetails>,
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct CompletionTokensDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}
