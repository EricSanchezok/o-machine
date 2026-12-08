// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared streaming HTTP/SSE execution loop and dispatch across O-Machine's four wire protocols.

mod anthropic;
mod gemini;
mod openai_chat;
mod openai_responses;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, KernelError, OracleErrorKind, RecoveryClass};
use proto::event::{EventKind, Part};
use proto::{Map, Value};
use reqwest::Url;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::json;

use crate::config::{MediaPolicy, ModelPricing, ProviderConfig, WireProtocol};
use crate::error::{classify_http_error, classify_reqwest_error};
use crate::media::{CompiledMediaCache, compile_request_media};
use crate::sse::{SseDecoder, SseEvent};

pub(crate) struct DispatchTarget<'a> {
    pub provider_id: &'a str,
    pub provider: &'a ProviderConfig,
    pub model_id: &'a str,
    pub model_spec: &'a ModelSpec,
    pub pricing: Option<ModelPricing>,
    pub interleaved_reasoning_field: Option<&'a str>,
    pub media_policy: MediaPolicy,
    pub media_cache: &'a CompiledMediaCache,
    pub request_timeout: Duration,
}

pub(crate) struct PreparedHttpRequest {
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Value,
}

pub(crate) trait SseAccumulator {
    fn on_event(
        &mut self,
        event: SseEvent,
        emit: &mut dyn FnMut(InferDelta<'_>),
    ) -> kernel::Result<()>;

    fn finish(self, cancelled: bool, ttft_ms: Option<u64>, latency_ms: u64) -> InferOutcome;
}

pub(crate) async fn execute_protocol_stream(
    client: &reqwest::Client,
    target: &DispatchTarget<'_>,
    req: InferRequest<'_>,
    blobs: &dyn BlobStore,
    cancel: &CancelToken,
    on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    emitted_any_delta: &AtomicBool,
) -> kernel::Result<InferOutcome> {
    let media = compile_request_media(
        &req.context.items,
        blobs,
        target.model_spec,
        target.provider.protocol,
        &target.media_policy,
        target.media_cache,
    )
    .await?;

    match target.provider.protocol {
        WireProtocol::OpenAiChat => {
            let prepared = openai_chat::build_request(target, req, &media)?;
            let acc = openai_chat::OpenAiChatAccumulator::new(target.model_id, target.provider_id);
            run_sse_request(
                client,
                target,
                prepared,
                acc,
                cancel,
                on_delta,
                emitted_any_delta,
            )
            .await
        }
        WireProtocol::OpenAiResponses => {
            let prepared = openai_responses::build_request(target, req, &media)?;
            let acc = openai_responses::OpenAiResponsesAccumulator::new(
                target.model_id,
                target.provider_id,
            );
            run_sse_request(
                client,
                target,
                prepared,
                acc,
                cancel,
                on_delta,
                emitted_any_delta,
            )
            .await
        }
        WireProtocol::Anthropic => {
            let prepared = anthropic::build_request(target, req, &media)?;
            let acc = anthropic::AnthropicAccumulator::new(target.model_id, target.provider_id);
            run_sse_request(
                client,
                target,
                prepared,
                acc,
                cancel,
                on_delta,
                emitted_any_delta,
            )
            .await
        }
        WireProtocol::Gemini => {
            let prepared = gemini::build_request(target, req, &media)?;
            let acc = gemini::GeminiAccumulator::new(target.model_id, target.provider_id);
            run_sse_request(
                client,
                target,
                prepared,
                acc,
                cancel,
                on_delta,
                emitted_any_delta,
            )
            .await
        }
    }
}

async fn open_sse_response(
    client: &reqwest::Client,
    target: &DispatchTarget<'_>,
    prepared: PreparedHttpRequest,
    cancel: &CancelToken,
) -> kernel::Result<reqwest::Response> {
    if cancel.is_cancelled() {
        return Err(KernelError::Cancelled);
    }
    let mut headers = prepared.headers;
    apply_provider_headers(&mut headers, target.provider)?;
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));

    let body_bytes = serde_json::to_vec(&prepared.body).map_err(|err| {
        KernelError::InvalidArgument(format!("serialize provider request body failed: {err}"))
    })?;
    // Per-chunk idle timeout: bounded response header wait + per-chunk read wait so healthy
    // long-running reasoning streams (>120s total) never time out while tokens keep arriving.
    let req_builder = client.post(prepared.url).headers(headers).body(body_bytes);

    let mut resp = match cancel
        .run_until_cancelled(tokio::time::timeout(
            target.request_timeout,
            req_builder.send(),
        ))
        .await
    {
        Some(Ok(Ok(resp))) => resp,
        Some(Ok(Err(err))) => return Err(classify_reqwest_error(target.provider_id, &err, false)),
        Some(Err(_)) => {
            return Err(KernelError::oracle(
                OracleErrorKind::Timeout,
                format!(
                    "provider '{}' timed out waiting for HTTP response headers after {:?}",
                    target.provider_id, target.request_timeout
                ),
            ));
        }
        None => return Err(KernelError::Cancelled),
    };
    if resp.status().is_success() {
        return Ok(resp);
    }

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let err_body = read_bounded_error_body(&mut resp, cancel).await?;
    Err(classify_http_error(
        target.provider_id,
        status,
        &resp_headers,
        &err_body,
    ))
}

const MAX_HTTP_ERROR_BODY_BYTES: usize = 64 * 1024;

async fn read_bounded_error_body(
    resp: &mut reqwest::Response,
    cancel: &CancelToken,
) -> kernel::Result<String> {
    let mut buf = Vec::new();
    loop {
        let Some(chunk_res) = cancel.run_until_cancelled(resp.chunk()).await else {
            return Err(KernelError::Cancelled);
        };
        match chunk_res {
            Ok(Some(chunk)) => {
                let remaining = MAX_HTTP_ERROR_BODY_BYTES.saturating_sub(buf.len());
                if remaining == 0 {
                    break;
                }
                let take = chunk.len().min(remaining);
                buf.extend_from_slice(&chunk[..take]);
                if buf.len() >= MAX_HTTP_ERROR_BODY_BYTES {
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn run_sse_request<A: SseAccumulator>(
    client: &reqwest::Client,
    target: &DispatchTarget<'_>,
    prepared: PreparedHttpRequest,
    mut acc: A,
    cancel: &CancelToken,
    on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    emitted_any_delta: &AtomicBool,
) -> kernel::Result<InferOutcome> {
    let started = Instant::now();
    let mut resp = open_sse_response(client, target, prepared, cancel).await?;
    let mut decoder = SseDecoder::new();
    let mut ttft_ms: Option<u64> = None;
    let mut stream_err: Option<KernelError> = None;
    let mut cancelled_mid_stream = false;

    loop {
        let Some(timed) = cancel
            .run_until_cancelled(tokio::time::timeout(target.request_timeout, resp.chunk()))
            .await
        else {
            cancelled_mid_stream = true;
            break;
        };
        let Ok(chunk_res) = timed else {
            let kind = if emitted_any_delta.load(Ordering::Acquire) {
                OracleErrorKind::StreamInterrupted
            } else {
                OracleErrorKind::Timeout
            };
            return Err(KernelError::oracle(
                kind,
                format!(
                    "provider '{}' stream idle timeout after {:?}",
                    target.provider_id, target.request_timeout
                ),
            ));
        };
        let chunk = match chunk_res {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(err) => {
                return Err(classify_reqwest_error(
                    target.provider_id,
                    &err,
                    emitted_any_delta.load(Ordering::Acquire),
                ));
            }
        };

        decoder
            .push(&chunk, |event| {
                dispatch_event(
                    &mut acc,
                    event,
                    started,
                    &mut ttft_ms,
                    &mut stream_err,
                    emitted_any_delta,
                    on_delta,
                );
            })
            .map_err(|err| map_sse_decode_error(target.provider_id, err, emitted_any_delta))?;
        if let Some(err) = stream_err {
            return Err(err);
        }
    }

    if !cancelled_mid_stream {
        decoder
            .finish(|event| {
                dispatch_event(
                    &mut acc,
                    event,
                    started,
                    &mut ttft_ms,
                    &mut stream_err,
                    emitted_any_delta,
                    on_delta,
                );
            })
            .map_err(|err| map_sse_decode_error(target.provider_id, err, emitted_any_delta))?;
        if let Some(err) = stream_err {
            return Err(err);
        }
    }

    let mut outcome = acc.finish(cancelled_mid_stream, ttft_ms, elapsed_ms(started));
    if outcome.usage.cost_usd.is_none()
        && let Some(pricing) = target.pricing
    {
        outcome.usage.cost_usd = pricing.estimate_cost_usd(&outcome.usage);
    }
    Ok(outcome)
}

fn dispatch_event<A: SseAccumulator>(
    acc: &mut A,
    event: SseEvent,
    started: Instant,
    ttft_ms: &mut Option<u64>,
    stream_err: &mut Option<KernelError>,
    emitted_any_delta: &AtomicBool,
    on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
) {
    if stream_err.is_some() {
        return;
    }
    let mut emit = |delta: InferDelta<'_>| {
        if ttft_ms.is_none() {
            *ttft_ms = Some(elapsed_ms(started));
        }
        emitted_any_delta.store(true, Ordering::Release);
        on_delta(delta);
    };
    if let Err(err) = acc.on_event(event, &mut emit) {
        let adjusted = match err {
            KernelError::Oracle { kind, message }
                if emitted_any_delta.load(Ordering::Acquire)
                    && kind.recovery_class() == RecoveryClass::Transient =>
            {
                KernelError::Oracle {
                    kind: OracleErrorKind::StreamInterrupted,
                    message,
                }
            }
            other => other,
        };
        *stream_err = Some(adjusted);
    }
}

pub(crate) fn build_endpoint_url(base_url: &str, suffix: &str) -> kernel::Result<Url> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(KernelError::InvalidArgument(
            "provider 'base_url' must not be empty".to_owned(),
        ));
    }
    let joined = format!("{trimmed}{suffix}");
    Url::parse(&joined).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid provider endpoint URL '{joined}': {err}"))
    })
}

pub(crate) fn insert_header(
    headers: &mut HeaderMap,
    name: &'static str,
    value: &str,
) -> kernel::Result<()> {
    let header_val = HeaderValue::from_str(value).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid HTTP header value for '{name}': {err}"))
    })?;
    headers.insert(HeaderName::from_static(name), header_val);
    Ok(())
}

fn apply_provider_headers(
    headers: &mut HeaderMap,
    provider: &ProviderConfig,
) -> kernel::Result<()> {
    for (key, value) in &provider.headers {
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|err| {
            KernelError::InvalidArgument(format!("invalid provider header name '{key}': {err}"))
        })?;
        let val = HeaderValue::from_str(value).map_err(|err| {
            KernelError::InvalidArgument(format!(
                "invalid provider header value for '{key}': {err}"
            ))
        })?;
        headers.insert(name, val);
    }
    Ok(())
}

/// Recursively merges nested JSON objects from `extra` into `body` (skipping reserved `"stream"`),
/// preserving sibling keys inside vendor config objects such as `generationConfig` or `reasoning`.
pub(crate) fn deep_merge_extra(body: &mut Value, extra: Option<&Map<String, Value>>) {
    let Some(extra_map) = extra else {
        return;
    };
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    for (key, val) in extra_map {
        if key == "stream" {
            continue;
        }
        if let (Some(existing_obj), Some(extra_obj)) = (
            obj.get_mut(key).and_then(Value::as_object_mut),
            val.as_object(),
        ) {
            deep_merge_map(existing_obj, extra_obj);
        } else {
            obj.insert(key.clone(), val.clone());
        }
    }
}

fn deep_merge_map(dst: &mut Map<String, Value>, src: &Map<String, Value>) {
    for (key, val) in src {
        if let (Some(existing_obj), Some(src_obj)) = (
            dst.get_mut(key).and_then(Value::as_object_mut),
            val.as_object(),
        ) {
            deep_merge_map(existing_obj, src_obj);
        } else {
            dst.insert(key.clone(), val.clone());
        }
    }
}

/// Normalizes vendor finish reasons symmetrically across all wire protocols so tool calls returned
/// alongside `"stop"` always resolve to [`FinishReason::ToolCalls`] unless truncated/filtered.
pub(crate) const fn normalize_finish_reason(
    cancelled: bool,
    raw: Option<FinishReason>,
    has_tool_calls: bool,
) -> FinishReason {
    if cancelled {
        FinishReason::Cancelled
    } else if let Some(reason @ (FinishReason::MaxTokens | FinishReason::ContentFilter)) = raw {
        reason
    } else if has_tool_calls {
        FinishReason::ToolCalls
    } else if let Some(reason) = raw {
        reason
    } else {
        FinishReason::Stop
    }
}

/// Appends `parts` onto the trailing role bucket when consecutive turns share `role`, preventing
/// adjacent same-role messages on Anthropic and Gemini wire schemas.
pub(crate) fn push_coalesced_role_parts(
    turns: &mut Vec<(String, Vec<Value>)>,
    role: &str,
    mut parts: Vec<Value>,
) {
    if let Some((last_role, last_parts)) = turns.last_mut()
        && last_role == role
    {
        last_parts.append(&mut parts);
        return;
    }
    turns.push((role.to_owned(), parts));
}

fn map_sse_decode_error(
    provider_id: &str,
    err: crate::sse::SseDecodeError,
    emitted_any_delta: &AtomicBool,
) -> KernelError {
    let kind = if emitted_any_delta.load(Ordering::Acquire) {
        OracleErrorKind::StreamInterrupted
    } else {
        OracleErrorKind::Unavailable
    };
    KernelError::oracle(kind, format!("provider '{provider_id}': {err}"))
}

pub(crate) fn concat_system_text(parts: &[Part]) -> String {
    let mut sections = Vec::new();
    for part in parts {
        if let Part::Text { text } = part
            && !text.is_empty()
        {
            sections.push(text.as_str());
        }
    }
    sections.join("\n\n")
}

const MAX_RAW_ARGS_PREVIEW_CHARS: usize = 256;

/// Parses raw JSON tool-argument text emitted by an upstream streaming provider into a
/// replay-safe JSON object paired with an optional syntax/type diagnostic.
///
/// Always returns a JSON object (`{}` on error) so Anthropic (`tool_use.input`) and Gemini
/// (`functionCall.args`) history replay never rejects subsequent turns with HTTP 400.
pub(crate) fn parse_tool_args(raw: &str) -> (Value, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (json!({}), None);
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(obj @ Value::Object(_)) => (obj, None),
        Ok(other) => (
            json!({}),
            Some(format!(
                "expected a JSON object for arguments, got {}",
                json_value_type_name(&other)
            )),
        ),
        Err(err) => {
            let preview = truncate_utf8_preview(trimmed, MAX_RAW_ARGS_PREVIEW_CHARS);
            (json!({}), Some(format!("{err} (raw: {preview})")))
        }
    }
}

/// Validates a provider-decoded JSON tool-argument value (e.g. Gemini `functionCall.args`)
/// into a replay-safe JSON object paired with an optional diagnostic.
pub(crate) fn normalize_tool_args(raw: Option<Value>) -> (Value, Option<String>) {
    match raw {
        None => (json!({}), None),
        Some(obj @ Value::Object(_)) => (obj, None),
        Some(other) => (
            json!({}),
            Some(format!(
                "expected a JSON object for arguments, got {}",
                json_value_type_name(&other)
            )),
        ),
    }
}

const fn json_value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn truncate_utf8_preview(input: &str, max_chars: usize) -> String {
    let mut iter = input.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

pub(crate) fn build_call_name_index(items: &[EventKind]) -> HashMap<&str, &str> {
    let mut index = HashMap::new();
    for item in items {
        if let EventKind::Assistant(turn) = item {
            for call in &turn.calls {
                index.insert(call.call_id.as_str(), call.name.as_str());
            }
        }
    }
    index
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct TokenCounts {
    pub input: u64,
    pub cached_read: u64,
    pub cached_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl TokenCounts {
    pub(crate) fn into_usage(
        self,
        model: String,
        vendor: String,
        ttft_ms: Option<u64>,
        latency_ms: u64,
    ) -> Usage {
        Usage {
            model,
            vendor,
            input_tokens: self.input,
            cached_read_tokens: self.cached_read,
            cached_write_tokens: self.cached_write,
            output_tokens: self.output,
            reasoning_tokens: self.reasoning,
            cost_usd: None,
            ttft_ms,
            latency_ms,
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
