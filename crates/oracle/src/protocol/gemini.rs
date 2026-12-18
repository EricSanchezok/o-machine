// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Google Gemini streaming protocol driver (`:streamGenerateContent?alt=sse`) using header-based
//! `x-goog-api-key` auth, native `inlineData` multimodal parts, and `thoughtSignature` round-trip.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest};
use kernel::{KernelError, OracleErrorKind};
use proto::Value;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, ReasoningBlock};
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::{Map, json};

use super::{
    DispatchTarget, PreparedHttpRequest, SseAccumulator, TokenCounts, build_call_name_index,
    build_endpoint_url, concat_system_text, deep_merge_extra, insert_header,
    normalize_finish_reason, normalize_tool_args, push_coalesced_role_parts,
};
use crate::error::{StreamErrorPayload, classify_stream_error};
use crate::media::{RequestMediaPlan, ResolvedPart, encode_base64};
use crate::sse::SseEvent;

static GEMINI_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn build_request(
    target: &DispatchTarget<'_>,
    req: InferRequest<'_>,
    media: &RequestMediaPlan,
) -> kernel::Result<PreparedHttpRequest> {
    let suffix = format!("/models/{}:streamGenerateContent?alt=sse", target.model_id);
    let url = build_endpoint_url(&target.provider.base_url, &suffix)?;
    let mut headers = HeaderMap::new();
    if let Some(key) = target.provider.api_key.as_deref() {
        insert_header(&mut headers, "x-goog-api-key", key)?;
    }

    let call_names = build_call_name_index(&req.context.items);
    let mut contents: Vec<(String, Vec<Value>)> = Vec::new();
    for (item_idx, item) in req.context.items.iter().enumerate() {
        match item {
            EventKind::User { parts } => {
                let resolved = media.resolve_parts(item_idx, parts);
                push_coalesced_role_parts(&mut contents, "user", encode_parts(&resolved));
            }
            EventKind::Assistant(turn) => {
                let parts = encode_model_turn(turn);
                if !parts.is_empty() {
                    push_coalesced_role_parts(&mut contents, "model", parts);
                }
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let resolved = media.resolve_parts(item_idx, parts);
                let fn_name = call_names.get(call_id.as_str()).copied().unwrap_or("tool");
                let resp_part = encode_function_response(call_id, fn_name, &resolved, *is_error);
                push_coalesced_role_parts(&mut contents, "user", vec![resp_part]);
            }
        }
    }

    let wire_contents: Vec<Value> = contents
        .into_iter()
        .map(|(role, parts)| json!({ "role": role, "parts": parts }))
        .collect();

    let mut body = json!({ "contents": wire_contents });
    if let Some(obj) = body.as_object_mut() {
        let system_text = concat_system_text(&req.context.system);
        if !system_text.is_empty() {
            obj.insert(
                "systemInstruction".to_owned(),
                json!({ "parts": [{ "text": system_text }] }),
            );
        }
        if !req.capabilities.is_empty() {
            let decls: Vec<Value> = req
                .capabilities
                .iter()
                .map(|cap| {
                    json!({
                        "name": cap.name,
                        "description": cap.description,
                        "parametersJsonSchema": prepare_gemini_parameters_json_schema(&cap.params_schema),
                    })
                })
                .collect();
            obj.insert(
                "tools".to_owned(),
                json!([{ "functionDeclarations": decls }]),
            );
        }

        let mut gen_cfg = serde_json::Map::new();
        if let Some(temp) = req.temperature {
            gen_cfg.insert("temperature".to_owned(), json!(temp));
        }
        if let Some(max_tokens) = req.max_tokens {
            gen_cfg.insert("maxOutputTokens".to_owned(), json!(max_tokens));
        }
        if let Some(thinking_cfg) = match req.reasoning_effort {
            None => None,
            Some(proto::ReasoningEffort::Off) => Some(json!({ "thinkingBudget": 0 })),
            Some(proto::ReasoningEffort::Low) => {
                Some(json!({ "includeThoughts": true, "thinkingBudget": 2_048 }))
            }
            Some(proto::ReasoningEffort::Medium) => {
                Some(json!({ "includeThoughts": true, "thinkingBudget": 8_192 }))
            }
            Some(proto::ReasoningEffort::High) => {
                Some(json!({ "includeThoughts": true, "thinkingBudget": 16_384 }))
            }
            Some(proto::ReasoningEffort::Max) => {
                Some(json!({ "includeThoughts": true, "thinkingBudget": 32_768 }))
            }
        } {
            gen_cfg.insert("thinkingConfig".to_owned(), thinking_cfg);
        }
        if !gen_cfg.is_empty() {
            obj.insert("generationConfig".to_owned(), Value::Object(gen_cfg));
        }
    }
    deep_merge_extra(&mut body, req.extra);

    Ok(PreparedHttpRequest { url, headers, body })
}

fn encode_parts(parts: &[ResolvedPart]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part {
            ResolvedPart::Text(text) => json!({ "text": text }),
            ResolvedPart::Binary { mime, bytes, .. } => json!({
                "inlineData": {
                    "mimeType": mime,
                    "data": encode_base64(bytes),
                }
            }),
        })
        .collect()
}

fn encode_model_turn(turn: &AssistantTurn) -> Vec<Value> {
    let mut parts = Vec::new();
    let mut call_signatures: Vec<&str> = Vec::new();
    for block in &turn.reasoning {
        // Signature-only blocks emitted alongside `functionCall` parts replay directly on the
        // `functionCall` part (per Gemini thoughtSignature contract); text thoughts replay as `thought: true`.
        if block.text.is_none()
            && !turn.calls.is_empty()
            && let Some(sig) = block.signature.as_deref()
        {
            call_signatures.push(sig);
            continue;
        }
        let mut obj = serde_json::Map::new();
        obj.insert("thought".to_owned(), json!(true));
        if let Some(text) = block.text.as_deref() {
            obj.insert("text".to_owned(), json!(text));
        }
        if let Some(sig) = block.signature.as_deref() {
            obj.insert("thoughtSignature".to_owned(), json!(sig));
        }
        if obj.len() > 1 {
            parts.push(Value::Object(obj));
        }
    }
    for part in &turn.parts {
        if let Part::Text { text } = part
            && !text.is_empty()
        {
            parts.push(json!({ "text": text }));
        }
    }
    for (idx, call) in turn.calls.iter().enumerate() {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "functionCall".to_owned(),
            json!({
                "id": call.call_id,
                "name": call.name,
                "args": call.args,
            }),
        );
        if let Some(sig) = call_signatures.get(idx) {
            obj.insert("thoughtSignature".to_owned(), json!(sig));
        }
        parts.push(Value::Object(obj));
    }
    parts
}

/// Encodes a single Gemini `functionResponse` part using official nested `functionResponse.parts`
/// + `{"$ref": displayName}` links so parallel tool calls maintain strict 1:1 `functionCall` parity.
// Source: Google Gemini API Multimodal Function Responses —
// https://ai.google.dev/gemini-api/docs/function-calling
// Derived: nesting `inlineData` inside `functionResponse.parts` guarantees 1:1 part count parity
// across parallel tool calls instead of emitting rejected sibling `inlineData` parts.
fn encode_function_response(
    call_id: &str,
    fn_name: &str,
    resolved: &[ResolvedPart],
    is_error: bool,
) -> Value {
    let mut text_lines = Vec::new();
    let mut nested_parts = Vec::new();
    let mut attachment_refs = Vec::new();
    let mut used_names = HashSet::new();

    for part in resolved {
        match part {
            ResolvedPart::Text(text) => text_lines.push(text.as_str()),
            ResolvedPart::Binary {
                mime, name, bytes, ..
            } => {
                let display_name =
                    unique_display_name(name.as_deref(), nested_parts.len() + 1, &mut used_names);
                attachment_refs.push(json!({ "$ref": display_name }));
                nested_parts.push(json!({
                    "inlineData": {
                        "mimeType": mime,
                        "displayName": display_name,
                        "data": encode_base64(bytes),
                    }
                }));
            }
        }
    }

    let output_text = text_lines.join("\n");
    let mut response_obj = serde_json::Map::new();
    let payload_key = if is_error { "error" } else { "result" };
    response_obj.insert(payload_key.to_owned(), Value::String(output_text));
    if !attachment_refs.is_empty() {
        response_obj.insert("attachments".to_owned(), Value::Array(attachment_refs));
    }

    let mut fn_resp = serde_json::Map::new();
    fn_resp.insert("id".to_owned(), json!(call_id));
    fn_resp.insert("name".to_owned(), json!(fn_name));
    fn_resp.insert("response".to_owned(), Value::Object(response_obj));
    if !nested_parts.is_empty() {
        fn_resp.insert("parts".to_owned(), Value::Array(nested_parts));
    }

    json!({ "functionResponse": Value::Object(fn_resp) })
}

fn unique_display_name(raw: Option<&str>, idx: usize, used: &mut HashSet<String>) -> String {
    let base = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("attachment_{idx}"), str::to_owned);
    if used.insert(base.clone()) {
        return base;
    }
    let unique = format!("{idx}_{base}");
    used.insert(unique.clone());
    unique
}

pub(crate) struct GeminiAccumulator {
    model: String,
    vendor: String,
    text_buf: String,
    reasoning_text: String,
    thought_signature: Option<String>,
    call_thought_signatures: Vec<String>,
    calls: Vec<CapabilityCall>,
    finish_reason: Option<FinishReason>,
    tokens: TokenCounts,
}

impl GeminiAccumulator {
    pub(crate) fn new(model: &str, vendor: &str) -> Self {
        Self {
            model: model.to_owned(),
            vendor: vendor.to_owned(),
            text_buf: String::new(),
            reasoning_text: String::new(),
            thought_signature: None,
            call_thought_signatures: Vec::new(),
            calls: Vec::new(),
            finish_reason: None,
            tokens: TokenCounts::default(),
        }
    }
}

impl SseAccumulator for GeminiAccumulator {
    fn on_event(
        &mut self,
        event: SseEvent,
        emit: &mut dyn FnMut(InferDelta<'_>),
    ) -> kernel::Result<()> {
        let trimmed = event.data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        let chunk: GeminiChunk = serde_json::from_str(trimmed).map_err(|err| {
            KernelError::oracle(
                OracleErrorKind::Unavailable,
                format!("decode gemini SSE chunk failed: {err}"),
            )
        })?;

        if let Some(err_obj) = chunk.error {
            let msg = err_obj.message.as_deref().unwrap_or(trimmed);
            return Err(classify_stream_error(
                &self.vendor,
                StreamErrorPayload {
                    status: err_obj.code,
                    code: None,
                    kind: err_obj.status.as_deref(),
                    message: msg,
                },
            ));
        }

        if let Some(usage) = chunk.usage_metadata {
            let cached = usage.cached_content;
            self.tokens = TokenCounts {
                input: usage.prompt.saturating_sub(cached),
                cached_read: cached,
                cached_write: 0,
                output: usage.candidates,
                reasoning: usage.thoughts,
            };
        }

        if let Some(candidate) = chunk.candidates.into_iter().next() {
            if let Some(content) = candidate.content {
                for part in content.parts {
                    let sig = part.thought_signature.filter(|s| !s.is_empty());
                    if part.thought == Some(true) {
                        if let Some(s) = sig {
                            self.thought_signature = Some(s);
                        }
                        if let Some(text) = part.text
                            && !text.is_empty()
                        {
                            emit(InferDelta::Reasoning(&text));
                            self.reasoning_text.push_str(&text);
                        }
                        continue;
                    }
                    if let Some(s) = sig {
                        self.call_thought_signatures.push(s);
                    }
                    if let Some(fc) = part.function_call {
                        let seq = GEMINI_CALL_SEQ.fetch_add(1, Ordering::Relaxed);
                        let (args, args_parse_error) = normalize_tool_args(fc.args);
                        self.calls.push(CapabilityCall {
                            call_id: fc.id.unwrap_or_else(|| format!("gemini_call_{seq}")),
                            name: fc.name,
                            args,
                            args_parse_error,
                        });
                    }
                    if let Some(text) = part.text
                        && !text.is_empty()
                    {
                        emit(InferDelta::Text(&text));
                        self.text_buf.push_str(&text);
                    }
                }
            }
            if let Some(reason) = candidate.finish_reason.as_deref() {
                self.finish_reason = Some(map_gemini_finish_reason(reason));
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
        let mut reasoning = Vec::new();
        if !self.reasoning_text.is_empty() || self.thought_signature.is_some() {
            reasoning.push(ReasoningBlock {
                text: (!self.reasoning_text.is_empty()).then_some(self.reasoning_text),
                signature: self.thought_signature,
            });
        }
        for sig in self.call_thought_signatures {
            reasoning.push(ReasoningBlock {
                text: None,
                signature: Some(sig),
            });
        }
        let calls = if cancelled { Vec::new() } else { self.calls };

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

fn map_gemini_finish_reason(raw: &str) -> FinishReason {
    match raw {
        "MAX_TOKENS" => FinishReason::MaxTokens,
        "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII" => {
            FinishReason::ContentFilter
        }
        _ => FinishReason::Stop,
    }
}

#[derive(Deserialize)]
struct GeminiChunk {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(rename = "usageMetadata", default)]
    usage_metadata: Option<GeminiUsage>,
    #[serde(default)]
    error: Option<GeminiError>,
}

#[derive(Deserialize)]
struct GeminiError {
    #[serde(default)]
    code: Option<u16>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiContent>,
    #[serde(rename = "finishReason", default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct GeminiContent {
    #[serde(default)]
    parts: Vec<GeminiPart>,
}

#[derive(Deserialize)]
struct GeminiPart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(rename = "thoughtSignature", default)]
    thought_signature: Option<String>,
    #[serde(rename = "functionCall", default)]
    function_call: Option<GeminiFunctionCall>,
}

#[derive(Deserialize)]
struct GeminiFunctionCall {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    args: Option<Value>,
}

#[derive(Deserialize)]
struct GeminiUsage {
    #[serde(rename = "promptTokenCount", default)]
    prompt: u64,
    #[serde(rename = "cachedContentTokenCount", default)]
    cached_content: u64,
    #[serde(rename = "candidatesTokenCount", default)]
    candidates: u64,
    #[serde(rename = "thoughtsTokenCount", default)]
    thoughts: u64,
}

const MAX_GEMINI_SCHEMA_DEPTH: usize = 32;

const GEMINI_STRIPPED_META_KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "$comment",
    "$vocabulary",
    "$anchor",
    "$dynamicAnchor",
];

/// Wire-only non-destructive adapter for Google Gemini `FunctionDeclaration.parametersJsonSchema`.
///
/// Leaves kernel `CapabilitySpec.params_schema` and all other providers untouched while stripping
/// document meta-headers, rewriting `"const"` → `"enum": [v]`, and rewriting `"oneOf"` → `"anyOf"`
/// when no sibling `"anyOf"` is present.
fn prepare_gemini_parameters_json_schema(schema: &Value) -> Value {
    adapt_gemini_schema_node(schema, 0)
}

fn adapt_gemini_schema_node(node: &Value, depth: usize) -> Value {
    if depth >= MAX_GEMINI_SCHEMA_DEPTH {
        return node.clone();
    }
    let Value::Object(map) = node else {
        return node.clone();
    };

    let has_sibling_any_of = map.contains_key("anyOf");
    let mut out = Map::with_capacity(map.len());
    for (key, val) in map {
        if GEMINI_STRIPPED_META_KEYWORDS.contains(&key.as_str()) || key == "const" {
            continue;
        }
        match key.as_str() {
            "properties" | "patternProperties" | "dependentSchemas" | "$defs" | "definitions" => {
                if let Value::Object(entries) = val {
                    let mut adapted = Map::with_capacity(entries.len());
                    for (entry_key, entry_val) in entries {
                        adapted.insert(
                            entry_key.clone(),
                            adapt_gemini_schema_node(entry_val, depth + 1),
                        );
                    }
                    out.insert(key.clone(), Value::Object(adapted));
                } else {
                    out.insert(key.clone(), val.clone());
                }
            }
            "oneOf" if !has_sibling_any_of => {
                if let Value::Array(branches) = val {
                    let adapted: Vec<Value> = branches
                        .iter()
                        .map(|b| adapt_gemini_schema_node(b, depth + 1))
                        .collect();
                    out.insert("anyOf".to_owned(), Value::Array(adapted));
                } else {
                    out.insert(key.clone(), val.clone());
                }
            }
            "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
                if let Value::Array(branches) = val {
                    let adapted: Vec<Value> = branches
                        .iter()
                        .map(|b| adapt_gemini_schema_node(b, depth + 1))
                        .collect();
                    out.insert(key.clone(), Value::Array(adapted));
                } else {
                    out.insert(key.clone(), val.clone());
                }
            }
            "items" => match val {
                Value::Object(_) => {
                    out.insert("items".to_owned(), adapt_gemini_schema_node(val, depth + 1));
                }
                Value::Array(tuple) => {
                    let adapted: Vec<Value> = tuple
                        .iter()
                        .map(|item| adapt_gemini_schema_node(item, depth + 1))
                        .collect();
                    out.insert("items".to_owned(), Value::Array(adapted));
                }
                _ => {
                    out.insert("items".to_owned(), val.clone());
                }
            },
            "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "contains"
            | "propertyNames"
            | "not"
            | "if"
            | "then"
            | "else" => {
                out.insert(key.clone(), adapt_gemini_schema_node(val, depth + 1));
            }
            _ => {
                out.insert(key.clone(), val.clone());
            }
        }
    }

    if let Some(const_val) = map.get("const") {
        if out.contains_key("enum") {
            out.insert("const".to_owned(), const_val.clone());
        } else {
            out.insert("enum".to_owned(), Value::Array(vec![const_val.clone()]));
            out.entry("type".to_owned())
                .or_insert_with(|| Value::String(infer_gemini_const_type(const_val).to_owned()));
        }
    }

    Value::Object(out)
}

fn infer_gemini_const_type(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
