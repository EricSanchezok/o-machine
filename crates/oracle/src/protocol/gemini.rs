// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Google Gemini streaming protocol driver (`:streamGenerateContent?alt=sse`) using header-based
//! `x-goog-api-key` auth, native `inlineData` multimodal parts, and `thoughtSignature` round-trip.

use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest};
use kernel::store::BlobStore;
use kernel::{KernelError, OracleErrorKind};
use proto::Value;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, ReasoningBlock};
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::json;

use super::{
    DispatchTarget, PreparedHttpRequest, SseAccumulator, TokenCounts, build_call_name_index,
    build_endpoint_url, concat_system_text, insert_header, merge_extra,
};
use crate::config::WireProtocol;
use crate::error::is_context_overflow;
use crate::media::{ResolvedPart, encode_base64, materialize_parts};
use crate::sse::SseEvent;

pub(crate) async fn build_request(
    target: &DispatchTarget<'_>,
    req: InferRequest<'_>,
    blobs: &dyn BlobStore,
) -> kernel::Result<PreparedHttpRequest> {
    let suffix = format!("/models/{}:streamGenerateContent?alt=sse", target.model_id);
    let url = build_endpoint_url(&target.provider.base_url, &suffix)?;
    let mut headers = HeaderMap::new();
    if let Some(key) = target.provider.api_key.as_deref() {
        insert_header(&mut headers, "x-goog-api-key", key)?;
    }

    let call_names = build_call_name_index(&req.context.items);
    let mut contents: Vec<(String, Vec<Value>)> = Vec::new();
    for item in &req.context.items {
        match item {
            EventKind::User { parts } => {
                let resolved = materialize_parts(
                    parts,
                    blobs,
                    target.model_spec,
                    WireProtocol::Gemini,
                    target.max_inline_blob_bytes,
                )
                .await?;
                push_coalesced(&mut contents, "user", encode_parts(&resolved));
            }
            EventKind::Assistant(turn) => {
                let parts = encode_model_turn(turn);
                if !parts.is_empty() {
                    push_coalesced(&mut contents, "model", parts);
                }
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let resolved = materialize_parts(
                    parts,
                    blobs,
                    target.model_spec,
                    WireProtocol::Gemini,
                    target.max_inline_blob_bytes,
                )
                .await?;
                let fn_name = call_names.get(call_id.as_str()).copied().unwrap_or("tool");
                let resp_part = encode_function_response(call_id, fn_name, &resolved, *is_error);
                push_coalesced(&mut contents, "user", resp_part);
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
                        "parameters": cap.params_schema,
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
        if let Some(effort) = req.reasoning_effort {
            gen_cfg.insert(
                "thinkingConfig".to_owned(),
                json!({
                    "includeThoughts": true,
                    "thinkingBudget": effort_to_gemini_budget(effort),
                }),
            );
        }
        if !gen_cfg.is_empty() {
            obj.insert("generationConfig".to_owned(), Value::Object(gen_cfg));
        }
    }
    merge_extra(&mut body, req.extra);

    Ok(PreparedHttpRequest { url, headers, body })
}

fn push_coalesced(contents: &mut Vec<(String, Vec<Value>)>, role: &str, mut parts: Vec<Value>) {
    if let Some((last_role, last_parts)) = contents.last_mut()
        && last_role == role
    {
        last_parts.append(&mut parts);
        return;
    }
    contents.push((role.to_owned(), parts));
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
    for block in &turn.reasoning {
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
    for call in &turn.calls {
        parts.push(json!({
            "functionCall": {
                "id": call.call_id,
                "name": call.name,
                "args": call.args,
            }
        }));
    }
    parts
}

fn encode_function_response(
    call_id: &str,
    fn_name: &str,
    resolved: &[ResolvedPart],
    is_error: bool,
) -> Vec<Value> {
    let mut text_lines = Vec::new();
    let mut binary_extras = Vec::new();
    for part in resolved {
        match part {
            ResolvedPart::Text(text) => text_lines.push(text.as_str()),
            ResolvedPart::Binary { mime, bytes, .. } => binary_extras.push(json!({
                "inlineData": { "mimeType": mime, "data": encode_base64(bytes) }
            })),
        }
    }
    let output_text = text_lines.join("\n");
    let response_payload = if is_error {
        json!({ "error": output_text })
    } else {
        json!({ "result": output_text })
    };

    let mut out = vec![json!({
        "functionResponse": {
            "id": call_id,
            "name": fn_name,
            "response": response_payload,
        }
    })];
    out.extend(binary_extras);
    out
}

fn effort_to_gemini_budget(effort: &str) -> u32 {
    match effort.trim().to_ascii_lowercase().as_str() {
        "none" => 0,
        "low" | "minimal" => 2_048,
        "high" | "xhigh" | "max" => 16_384,
        _ => 8_192,
    }
}

pub(crate) struct GeminiAccumulator {
    model: String,
    vendor: String,
    text_buf: String,
    reasoning_text: String,
    thought_signature: Option<String>,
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
            let msg = err_obj.message.unwrap_or_else(|| trimmed.to_owned());
            let kind = if is_context_overflow(&msg) {
                OracleErrorKind::ContextOverflow
            } else {
                OracleErrorKind::Unavailable
            };
            return Err(KernelError::oracle(kind, msg));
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
                    if let Some(sig) = part.thought_signature
                        && !sig.is_empty()
                    {
                        self.thought_signature = Some(sig);
                    }
                    if part.thought == Some(true) {
                        if let Some(text) = part.text
                            && !text.is_empty()
                        {
                            emit(InferDelta::Reasoning(&text));
                            self.reasoning_text.push_str(&text);
                        }
                        continue;
                    }
                    if let Some(fc) = part.function_call {
                        let idx = self.calls.len();
                        self.calls.push(CapabilityCall {
                            call_id: fc.id.unwrap_or_else(|| format!("gemini_call_{idx}")),
                            name: fc.name,
                            args: fc.args.unwrap_or_else(|| json!({})),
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
        let reasoning = if !self.reasoning_text.is_empty() || self.thought_signature.is_some() {
            vec![ReasoningBlock {
                text: (!self.reasoning_text.is_empty()).then_some(self.reasoning_text),
                signature: self.thought_signature,
            }]
        } else {
            Vec::new()
        };
        let calls = if cancelled { Vec::new() } else { self.calls };

        let finish_reason = if cancelled {
            FinishReason::Cancelled
        } else if matches!(
            self.finish_reason,
            Some(FinishReason::MaxTokens | FinishReason::ContentFilter)
        ) {
            self.finish_reason.unwrap_or(FinishReason::Stop)
        } else if !calls.is_empty() {
            FinishReason::ToolCalls
        } else {
            self.finish_reason.unwrap_or(FinishReason::Stop)
        };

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
