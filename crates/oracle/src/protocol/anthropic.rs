// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Anthropic Messages API (`/messages`) streaming protocol driver featuring explicit `Zone 0`
//! and rolling `messages` prompt-cache breakpoints (`<= 4` total), extended-thinking signature
//! replay, and native image/PDF blocks.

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
    push_coalesced_role_parts,
};
use crate::error::{StreamErrorPayload, classify_stream_error};
use crate::media::{RequestMediaPlan, ResolvedPart, encode_base64};
use crate::sse::SseEvent;

const ANTHROPIC_VERSION: &str = "2023-06-01";
const MAX_ANTHROPIC_CACHE_BREAKPOINTS: usize = 4;

fn is_cacheable_message_block(block: &Value) -> bool {
    match block.get("type").and_then(Value::as_str) {
        Some("text") => block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.trim().is_empty()),
        Some("tool_result") => block
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(is_cacheable_message_block)),
        Some("image" | "document" | "tool_use") => true,
        // Anthropic rejects `cache_control` on `thinking` / `redacted_thinking` blocks.
        _ => false,
    }
}

fn attach_message_cache_breakpoint(message: &mut Value) -> bool {
    let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };
    for block in blocks.iter_mut().rev() {
        if is_cacheable_message_block(block)
            && let Some(map) = block.as_object_mut()
        {
            map.insert("cache_control".to_owned(), json!({ "type": "ephemeral" }));
            return true;
        }
    }
    false
}

/// Applies up to 2 rolling `ephemeral` cache breakpoints onto `messages` within `budget`:
/// 1. The trailing cacheable message (intra-turn multi-step tool loop caching), and
/// 2. The preceding cacheable message (stable cross-turn `Zone 2` prefix before ephemeral `Zone 3`).
fn apply_rolling_message_cache_breakpoints(messages: &mut [Value], budget: usize) {
    let mut remaining = budget.min(2);
    for msg in messages.iter_mut().rev() {
        if remaining == 0 {
            break;
        }
        if attach_message_cache_breakpoint(msg) {
            remaining -= 1;
        }
    }
}

fn build_anthropic_messages(items: &[EventKind], media: &RequestMediaPlan) -> Vec<Value> {
    let mut messages: Vec<(String, Vec<Value>)> = Vec::new();
    for (item_idx, item) in items.iter().enumerate() {
        match item {
            EventKind::User { parts } => {
                let resolved = media.resolve_parts(item_idx, parts);
                push_coalesced_role_parts(&mut messages, "user", encode_user_blocks(&resolved));
            }
            EventKind::Assistant(turn) => {
                let blocks = encode_assistant_blocks(turn);
                if !blocks.is_empty() {
                    push_coalesced_role_parts(&mut messages, "assistant", blocks);
                }
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let resolved = media.resolve_parts(item_idx, parts);
                let tool_block = json!({
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": encode_user_blocks(&resolved),
                    "is_error": is_error,
                });
                push_coalesced_role_parts(&mut messages, "user", vec![tool_block]);
            }
        }
    }
    messages
        .into_iter()
        .map(|(role, content)| json!({ "role": role, "content": content }))
        .collect()
}

pub(crate) fn build_request(
    target: &DispatchTarget<'_>,
    req: InferRequest<'_>,
    media: &RequestMediaPlan,
) -> kernel::Result<PreparedHttpRequest> {
    let url = build_endpoint_url(&target.provider.base_url, "/messages")?;
    let mut headers = HeaderMap::new();
    if let Some(key) = target.provider.api_key.as_deref() {
        insert_header(&mut headers, "x-api-key", key)?;
    }
    insert_header(&mut headers, "anthropic-version", ANTHROPIC_VERSION)?;

    let mut wire_messages = build_anthropic_messages(&req.context.items, media);

    let model_max_output =
        u32::try_from(target.model_spec.max_output_tokens.max(1024)).unwrap_or(u32::MAX);
    let default_max = model_max_output.min(16_384);
    let mut max_tokens = req.max_tokens.unwrap_or(default_max).min(model_max_output);
    let mut thinking_budget = match req.reasoning_effort {
        None | Some(proto::ReasoningEffort::Off) => None,
        Some(proto::ReasoningEffort::Low) => Some(2_048_u32),
        Some(proto::ReasoningEffort::Medium) => Some(8_192_u32),
        Some(proto::ReasoningEffort::High) => Some(16_384_u32),
        Some(proto::ReasoningEffort::Max) => Some(32_768_u32),
    };
    if let Some(budget) = thinking_budget {
        // Keep `budget < max_tokens <= model_max_output` so Anthropic never rejects the request.
        let clamped_budget = budget.min(model_max_output.saturating_sub(1024).max(1024));
        thinking_budget = Some(clamped_budget);
        if max_tokens <= clamped_budget {
            max_tokens = clamped_budget.saturating_add(4096).min(model_max_output);
        }
    }

    let mut body = json!({
        "model": target.model_id,
        "max_tokens": max_tokens,
        "stream": true,
    });

    if let Some(obj) = body.as_object_mut() {
        let mut used_breakpoints = 0_usize;
        let system_text = concat_system_text(&req.context.system);
        if !system_text.trim().is_empty() {
            // Mark static Zone 0 system prompt as an ephemeral KV-cache breakpoint.
            used_breakpoints += 1;
            obj.insert(
                "system".to_owned(),
                json!([{
                    "type": "text",
                    "text": system_text,
                    "cache_control": { "type": "ephemeral" }
                }]),
            );
        }
        if !req.capabilities.is_empty() {
            used_breakpoints += 1;
            let last_idx = req.capabilities.len() - 1;
            let tools: Vec<Value> = req
                .capabilities
                .iter()
                .enumerate()
                .map(|(idx, cap)| {
                    let mut tool = json!({
                        "name": cap.name,
                        "description": cap.description,
                        "input_schema": cap.params_schema,
                    });
                    if idx == last_idx
                        && let Some(map) = tool.as_object_mut()
                    {
                        map.insert("cache_control".to_owned(), json!({ "type": "ephemeral" }));
                    }
                    tool
                })
                .collect();
            obj.insert("tools".to_owned(), Value::Array(tools));
        }
        let message_budget = MAX_ANTHROPIC_CACHE_BREAKPOINTS.saturating_sub(used_breakpoints);
        apply_rolling_message_cache_breakpoints(&mut wire_messages, message_budget);
        obj.insert("messages".to_owned(), Value::Array(wire_messages));
        if let Some(budget) = thinking_budget {
            obj.insert(
                "thinking".to_owned(),
                json!({ "type": "enabled", "budget_tokens": budget }),
            );
        } else if let Some(temp) = req.temperature {
            obj.insert("temperature".to_owned(), json!(temp));
        }
    }
    deep_merge_extra(&mut body, req.extra);

    Ok(PreparedHttpRequest { url, headers, body })
}

fn encode_user_blocks(parts: &[ResolvedPart]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part {
            ResolvedPart::Text(text) => json!({ "type": "text", "text": text }),
            ResolvedPart::Binary { mime, bytes, .. } => {
                let b64 = encode_base64(bytes);
                let block_type = if mime == "application/pdf" {
                    "document"
                } else {
                    "image"
                };
                json!({
                    "type": block_type,
                    "source": {
                        "type": "base64",
                        "media_type": mime,
                        "data": b64,
                    }
                })
            }
        })
        .collect()
}

fn encode_assistant_blocks(turn: &AssistantTurn) -> Vec<Value> {
    let mut blocks = Vec::new();
    for block in &turn.reasoning {
        match (block.text.as_deref(), block.signature.as_deref()) {
            (Some(thinking), Some(sig)) => blocks.push(json!({
                "type": "thinking",
                "thinking": thinking,
                "signature": sig,
            })),
            (None, Some(data)) => blocks.push(json!({
                "type": "redacted_thinking",
                "data": data,
            })),
            _ => {}
        }
    }
    for part in &turn.parts {
        if let Part::Text { text } = part
            && !text.is_empty()
        {
            blocks.push(json!({ "type": "text", "text": text }));
        }
    }
    for call in &turn.calls {
        blocks.push(json!({
            "type": "tool_use",
            "id": call.call_id,
            "name": call.name,
            "input": call.args,
        }));
    }
    blocks
}

enum ActiveBlock {
    Text,
    Thinking {
        text: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        args_buf: String,
    },
}

pub(crate) struct AnthropicAccumulator {
    model: String,
    vendor: String,
    text_buf: String,
    blocks: BTreeMap<usize, ActiveBlock>,
    finish_reason: Option<FinishReason>,
    tokens: TokenCounts,
}

impl AnthropicAccumulator {
    pub(crate) fn new(model: &str, vendor: &str) -> Self {
        Self {
            model: model.to_owned(),
            vendor: vendor.to_owned(),
            text_buf: String::new(),
            blocks: BTreeMap::new(),
            finish_reason: None,
            tokens: TokenCounts::default(),
        }
    }

    fn apply_block_delta(
        &mut self,
        idx: usize,
        delta: &AnthropicDelta,
        emit: &mut dyn FnMut(InferDelta<'_>),
    ) {
        match delta.kind.as_deref() {
            Some("text_delta") => {
                if let Some(text) = delta.text.as_deref()
                    && !text.is_empty()
                {
                    emit(InferDelta::Text(text));
                    self.text_buf.push_str(text);
                }
            }
            Some("thinking_delta") => {
                if let Some(thinking) = delta.thinking.as_deref()
                    && !thinking.is_empty()
                {
                    emit(InferDelta::Reasoning(thinking));
                    if let Some(ActiveBlock::Thinking { text, .. }) = self.blocks.get_mut(&idx) {
                        text.push_str(thinking);
                    }
                }
            }
            Some("signature_delta") => {
                if let Some(sig) = delta.signature.as_deref()
                    && let Some(ActiveBlock::Thinking { signature, .. }) = self.blocks.get_mut(&idx)
                {
                    signature.push_str(sig);
                }
            }
            Some("input_json_delta") => {
                if let Some(partial) = delta.partial_json.as_deref()
                    && let Some(ActiveBlock::ToolUse { args_buf, .. }) = self.blocks.get_mut(&idx)
                {
                    args_buf.push_str(partial);
                }
            }
            _ => {}
        }
    }
}

impl SseAccumulator for AnthropicAccumulator {
    fn on_event(
        &mut self,
        event: SseEvent,
        emit: &mut dyn FnMut(InferDelta<'_>),
    ) -> kernel::Result<()> {
        let trimmed = event.data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        let parsed: AnthropicEvent = serde_json::from_str(trimmed).map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("decode anthropic SSE event failed: {err}"),
            )
        })?;
        let ev_type = parsed
            .kind
            .as_deref()
            .or(event.event.as_deref())
            .unwrap_or("");

        match ev_type {
            "message_start" => {
                if let Some(usage) = parsed.message.and_then(|m| m.usage) {
                    self.tokens.input = usage.input;
                    self.tokens.cached_read = usage.cache_read;
                    self.tokens.cached_write = usage.cache_creation;
                    self.tokens.output = usage.output;
                }
            }
            "content_block_start" => {
                let idx = parsed.index.unwrap_or(0);
                if let Some(block) = parsed.content_block {
                    let active = match block.kind.as_deref() {
                        Some("thinking") => {
                            let initial_thinking = block.thinking.unwrap_or_default();
                            if !initial_thinking.is_empty() {
                                emit(InferDelta::Reasoning(&initial_thinking));
                            }
                            ActiveBlock::Thinking {
                                text: initial_thinking,
                                signature: block.signature.unwrap_or_default(),
                            }
                        }
                        Some("redacted_thinking") => ActiveBlock::RedactedThinking {
                            data: block.data.unwrap_or_default(),
                        },
                        Some("tool_use") => ActiveBlock::ToolUse {
                            id: block.id.unwrap_or_default(),
                            name: block.name.unwrap_or_default(),
                            args_buf: String::new(),
                        },
                        _ => ActiveBlock::Text,
                    };
                    self.blocks.insert(idx, active);
                }
            }
            "content_block_delta" => {
                if let Some(delta) = parsed.delta.as_ref() {
                    self.apply_block_delta(parsed.index.unwrap_or(0), delta, emit);
                }
            }
            "message_delta" => {
                if let Some(usage) = parsed.usage {
                    self.tokens.output = usage.output;
                }
                if let Some(stop) = parsed.delta.and_then(|d| d.stop_reason) {
                    self.finish_reason = Some(map_anthropic_stop(&stop));
                }
            }
            "error" => {
                let (kind, msg) = match parsed.error.as_ref() {
                    Some(err) => (
                        err.kind.as_deref(),
                        err.message.as_deref().unwrap_or(trimmed),
                    ),
                    None => (None, trimmed),
                };
                return Err(classify_stream_error(
                    &self.vendor,
                    StreamErrorPayload {
                        status: None,
                        code: None,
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

        let mut reasoning = Vec::new();
        let mut calls = Vec::new();
        for (idx, block) in self.blocks {
            match block {
                ActiveBlock::Thinking { text, signature } => {
                    if !text.is_empty() || !signature.is_empty() {
                        reasoning.push(ReasoningBlock {
                            text: (!text.is_empty()).then_some(text),
                            signature: (!signature.is_empty()).then_some(signature),
                        });
                    }
                }
                ActiveBlock::RedactedThinking { data } if !data.is_empty() => {
                    reasoning.push(ReasoningBlock {
                        text: None,
                        signature: Some(data),
                    });
                }
                ActiveBlock::ToolUse { id, name, args_buf } if !cancelled && !name.is_empty() => {
                    let (args, args_parse_error) = parse_tool_args(&args_buf);
                    calls.push(CapabilityCall {
                        call_id: if id.is_empty() {
                            format!("anth_call_{idx}")
                        } else {
                            id
                        },
                        name,
                        args,
                        args_parse_error,
                    });
                }
                _ => {}
            }
        }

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

fn map_anthropic_stop(raw: &str) -> FinishReason {
    match raw {
        "tool_use" => FinishReason::ToolCalls,
        "max_tokens" => FinishReason::MaxTokens,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

#[derive(Deserialize)]
struct AnthropicEvent {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    message: Option<AnthropicMessage>,
    #[serde(default)]
    content_block: Option<AnthropicContentBlock>,
    #[serde(default)]
    delta: Option<AnthropicDelta>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
    #[serde(default)]
    error: Option<AnthropicError>,
}

#[derive(Deserialize)]
struct AnthropicMessage {
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Deserialize)]
struct AnthropicContentBlock {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    data: Option<String>,
}

#[derive(Deserialize)]
struct AnthropicDelta {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    #[serde(rename = "input_tokens", default)]
    input: u64,
    #[serde(rename = "cache_read_input_tokens", default)]
    cache_read: u64,
    #[serde(rename = "cache_creation_input_tokens", default)]
    cache_creation: u64,
    #[serde(rename = "output_tokens", default)]
    output: u64,
}

#[derive(Deserialize)]
struct AnthropicError {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
}
