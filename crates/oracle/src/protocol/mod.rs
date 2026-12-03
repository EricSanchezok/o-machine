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

use kernel::oracle::{InferDelta, InferOutcome, InferRequest, ModelSpec};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, KernelError};
use proto::event::{EventKind, Part};
use proto::{Map, Value};
use reqwest::Url;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::json;

use crate::config::{ModelPricing, ProviderConfig, WireProtocol};
use crate::error::{classify_http_error, classify_reqwest_error};
use crate::sse::{SseDecoder, SseEvent};

pub(crate) struct DispatchTarget<'a> {
    pub provider_id: &'a str,
    pub provider: &'a ProviderConfig,
    pub model_id: &'a str,
    pub model_spec: &'a ModelSpec,
    pub pricing: Option<ModelPricing>,
    pub interleaved_reasoning_field: Option<&'a str>,
    pub max_inline_blob_bytes: usize,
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
    match target.provider.protocol {
        WireProtocol::OpenAiChat => {
            let prepared = openai_chat::build_request(target, req, blobs).await?;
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
            let prepared = openai_responses::build_request(target, req, blobs).await?;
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
            let prepared = anthropic::build_request(target, req, blobs).await?;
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
            let prepared = gemini::build_request(target, req, blobs).await?;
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
    let req_builder = client
        .post(prepared.url)
        .headers(headers)
        .timeout(target.request_timeout)
        .body(body_bytes);

    let resp = match cancel.run_until_cancelled(req_builder.send()).await {
        Some(Ok(resp)) => resp,
        Some(Err(err)) => return Err(classify_reqwest_error(target.provider_id, &err, false)),
        None => return Err(KernelError::Cancelled),
    };
    if resp.status().is_success() {
        return Ok(resp);
    }

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let err_body = match cancel.run_until_cancelled(resp.text()).await {
        Some(Ok(text)) => text,
        Some(Err(_)) => String::new(),
        None => return Err(KernelError::Cancelled),
    };
    Err(classify_http_error(
        target.provider_id,
        status,
        &resp_headers,
        &err_body,
    ))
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
        let Some(chunk_res) = cancel.run_until_cancelled(resp.chunk()).await else {
            cancelled_mid_stream = true;
            break;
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

        decoder.push(&chunk, |event| {
            dispatch_event(
                &mut acc,
                event,
                started,
                &mut ttft_ms,
                &mut stream_err,
                emitted_any_delta,
                on_delta,
            );
        });
        if let Some(err) = stream_err {
            return Err(err);
        }
    }

    if !cancelled_mid_stream {
        decoder.finish(|event| {
            dispatch_event(
                &mut acc,
                event,
                started,
                &mut ttft_ms,
                &mut stream_err,
                emitted_any_delta,
                on_delta,
            );
        });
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
        *stream_err = Some(err);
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

pub(crate) fn merge_extra(body: &mut Value, extra: Option<&Map<String, Value>>) {
    let Some(extra_map) = extra else {
        return;
    };
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    for (key, val) in extra_map {
        if key != "stream" {
            obj.insert(key.clone(), val.clone());
        }
    }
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

pub(crate) fn parse_tool_args(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| json!({ "_raw": raw }))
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
