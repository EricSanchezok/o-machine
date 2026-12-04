// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Projection context, model specs, streaming `Oracle` boundary, and metered `InferCaller`.

use std::sync::Arc;

use async_trait::async_trait;
use proto::capability::CapabilitySpec;
use proto::event::{AssistantTurn, EventKind, Part};
use proto::{Map, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::{KernelError, OracleErrorKind, Result};
use crate::observe::ObserveBus;
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};
use proto::observe::ObserveEvent;

/// Transient single-step model input projected from `EventStore`, `BotStore`, `StateStore`, and `ContextHook`.
///
/// Aligns 1:1 with provider APIs (top-level `system` instructions plus `EventKind` turn items).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Top-level system prompt parts (persona, memory summary, runtime awareness).
    pub system: Vec<Part>,
    /// Chronological sequence of `User`, `Assistant`, and `CapabilityResult` items.
    pub items: Vec<EventKind>,
}

/// Capabilities and window budgets of a concrete model endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Concrete model identifier (e.g. `"claude-sonnet-4-5"`, `"gemini-2.5-pro"`).
    pub id: String,
    /// Vendor identifier (e.g. `"anthropic"`, `"google"`, `"openai"`).
    pub vendor: String,
    /// Supported multimodal MIME patterns (e.g. `"image/png"`, `"audio/*"`).
    pub supported_mimes: Vec<String>,
    /// Maximum combined input + output context window in tokens.
    pub max_context_tokens: usize,
    /// Maximum output tokens the model can emit in a single turn.
    pub max_output_tokens: usize,
}

impl ModelSpec {
    /// Conservative fallback specification used when an [`Oracle`] does not publish metadata
    /// for a configured model route/ID.
    #[must_use]
    pub fn fallback(model_id: impl Into<String>) -> Self {
        Self {
            id: model_id.into(),
            vendor: "unknown".to_owned(),
            supported_mimes: vec!["text/*".to_owned()],
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
        }
    }

    /// Checks whether `mime` (stripping optional `; charset=...` parameters) matches any pattern
    /// in [`ModelSpec::supported_mimes`] (`"*/*"`, `"type/*"`, or exact `"type/subtype"`).
    pub fn supports_mime(&self, mime: &str) -> bool {
        let essence = mime.split(';').next().unwrap_or("").trim();
        let Some((media_type, subtype)) = essence.split_once('/') else {
            return false;
        };
        let media_type = media_type.trim();
        let subtype = subtype.trim();
        if media_type.is_empty() || subtype.is_empty() {
            return false;
        }

        self.supported_mimes.iter().any(|pattern| {
            let pat = pattern.split(';').next().unwrap_or("").trim();
            if pat == "*/*" {
                return true;
            }
            let Some((pat_type, pat_sub)) = pat.split_once('/') else {
                return false;
            };
            pat_type.trim().eq_ignore_ascii_case(media_type)
                && (pat_sub.trim() == "*" || pat_sub.trim().eq_ignore_ascii_case(subtype))
        })
    }
}

/// Fully borrowed single-step inference request avoiding `O(N²)` `Context` clones across multi-step loops.
#[derive(Debug, Clone, Copy)]
pub struct InferRequest<'a> {
    /// Logical route alias (e.g. `"foreground"`, `"deep"`) or explicit model ID.
    pub model: &'a str,
    /// Borrowed projection context.
    pub context: &'a Context,
    /// Borrowed capability declarations exposed as callable tools for this step.
    pub capabilities: &'a [CapabilitySpec],
    /// Optional sampling temperature override.
    pub temperature: Option<f32>,
    /// Optional maximum output token override.
    pub max_tokens: Option<u32>,
    /// Optional reasoning effort hint (e.g. `"low"`, `"medium"`, `"high"`).
    pub reasoning_effort: Option<&'a str>,
    /// Optional vendor-specific extension parameters (e.g. structured JSON output schema).
    pub extra: Option<&'a Map<String, Value>>,
}

/// Single-shot non-tool LLM generation request (for compaction, summarization, extraction, routing).
#[derive(Debug, Clone)]
pub struct GenerateRequest<'a> {
    /// Attribution tag recorded in `TelemetryEntry::Usage.caller` (e.g. `"kernel:compactor"`).
    pub caller: &'a str,
    /// Logical route alias or explicit model ID.
    pub model: &'a str,
    /// Top-level system prompt parts.
    pub system: Vec<Part>,
    /// Input conversation/prompt items.
    pub items: Vec<EventKind>,
    /// Optional sampling temperature override.
    pub temperature: Option<f32>,
    /// Optional maximum output token override.
    pub max_tokens: Option<u32>,
    /// Optional reasoning effort hint.
    pub reasoning_effort: Option<&'a str>,
    /// Optional vendor-specific extension parameters (e.g. JSON schema `response_format`).
    pub extra: Option<&'a Map<String, Value>>,
}

impl<'a> GenerateRequest<'a> {
    /// Convenience constructor for a plain `system` + single `user` text prompt.
    #[must_use]
    pub fn prompt(
        caller: &'a str,
        model: &'a str,
        system_prompt: impl Into<String>,
        user_prompt: impl Into<String>,
    ) -> Self {
        let sys_str = system_prompt.into();
        let system = if sys_str.is_empty() {
            Vec::new()
        } else {
            vec![Part::text(sys_str)]
        };
        Self {
            caller,
            model,
            system,
            items: vec![EventKind::User {
                parts: vec![Part::text(user_prompt)],
            }],
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
            extra: None,
        }
    }

    /// Sets the sampling temperature override.
    #[inline]
    #[must_use]
    pub const fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Sets the maximum output token limit override.
    #[inline]
    #[must_use]
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Sets the reasoning effort hint.
    #[inline]
    #[must_use]
    pub const fn with_reasoning_effort(mut self, effort: &'a str) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Sets vendor-specific extension parameters (e.g. structured output JSON schema).
    #[inline]
    #[must_use]
    pub const fn with_extra(mut self, extra: &'a Map<String, Value>) -> Self {
        self.extra = Some(extra);
        self
    }
}

/// Borrowed zero-copy incremental slice emitted during `Oracle::infer` streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferDelta<'a> {
    /// Visible assistant text chunk borrowed directly from the SSE decoder buffer.
    Text(&'a str),
    /// Reasoning/thinking chunk borrowed directly from the SSE decoder buffer.
    Reasoning(&'a str),
}

/// Normalized termination reason of a single [`Oracle::infer`] generation step.
// Source: Anthropic Messages `stop_reason` & OpenTelemetry GenAI `finish_reasons` —
// https://docs.anthropic.com/en/api/handling-stop-reasons
// Derived: explicit `MaxTokens` vs `ToolCalls` distinction prevents executing truncated tool-call JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Natural completion (`"end_turn"` / `"stop"` / `STOP`).
    #[default]
    Stop,
    /// Model paused generation to invoke one or more capabilities (`"tool_use"` / `"tool_calls"`).
    ToolCalls,
    /// Generation hit `max_tokens` / `max_output_tokens` ceiling (`"max_tokens"` / `"length"`).
    MaxTokens,
    /// Generation halted by safety or policy filters (`"refusal"` / `"content_filter"` / `SAFETY`).
    ContentFilter,
    /// Generation preempted cooperatively via [`CancelToken`].
    Cancelled,
}

/// Converged outcome of a single `Oracle::infer` call (including preempted partial turns).
#[derive(Debug, Clone, PartialEq)]
pub struct InferOutcome {
    /// Assembled assistant output (containing the emitted prefix when `finish_reason == Cancelled`).
    pub turn: AssistantTurn,
    /// Token, cost, TTFT, and latency accounting for the actual model that served the call.
    pub usage: Usage,
    /// Normalized reason generation stopped.
    pub finish_reason: FinishReason,
}

impl InferOutcome {
    /// Returns `true` when generation was cooperatively preempted via [`CancelToken`].
    #[inline]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.finish_reason, FinishReason::Cancelled)
    }

    /// Returns `true` when generation hit the `max_tokens` ceiling before natural completion.
    #[inline]
    pub const fn is_truncated(&self) -> bool {
        matches!(self.finish_reason, FinishReason::MaxTokens)
    }
}

/// Unified multi-model routing, zero-copy streaming, and deterministic failover boundary.
#[async_trait]
pub trait Oracle: Send + Sync {
    /// Resolves a route alias or model ID to its primary [`ModelSpec`].
    fn model(&self, name: &str) -> Option<ModelSpec>;

    /// Lists all configured [`ModelSpec`] entries.
    fn models(&self) -> Vec<ModelSpec>;

    /// Executes a streaming inference step, assembling tool calls internally while invoking
    /// `on_delta` with borrowed text/reasoning slices and preserving `Usage` on `cancel`.
    async fn infer(
        &self,
        req: InferRequest<'_>,
        blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> Result<InferOutcome>;
}

/// Internal metered invocation layer guaranteeing every LLM call across `kernel` records
/// `TelemetryEntry::Usage`, traces provider failures, and guards against truncated tool calls.
#[derive(Clone)]
pub(crate) struct InferCaller {
    clock: Arc<dyn Clock>,
    oracle: Arc<dyn Oracle>,
    blobs: Arc<dyn BlobStore>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    observe: Arc<ObserveBus>,
}

impl InferCaller {
    pub(crate) fn new(
        clock: Arc<dyn Clock>,
        oracle: Arc<dyn Oracle>,
        blobs: Arc<dyn BlobStore>,
        telemetry: Arc<dyn Telemetry>,
        metrics: Arc<RuntimeMetrics>,
        observe: Arc<ObserveBus>,
    ) -> Self {
        Self {
            clock,
            oracle,
            blobs,
            telemetry,
            metrics,
            observe,
        }
    }

    /// Executes one streaming inference step with guaranteed telemetry, error tracing, and truncation safety.
    pub(crate) async fn infer_step(
        &self,
        caller: &str,
        req: InferRequest<'_>,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> Result<InferOutcome> {
        if req.context.items.is_empty() {
            return Err(KernelError::InvalidArgument(
                "inference context 'items' must not be empty".to_owned(),
            ));
        }

        let requested_model = req.model;
        match self
            .oracle
            .infer(req, self.blobs.as_ref(), cancel, on_delta)
            .await
        {
            Ok(outcome) => {
                let now_ms = self.clock.now_ms();
                self.metrics.record_infer_usage(&outcome.usage);
                self.telemetry.record(TelemetryEntry::Usage {
                    caller: caller.to_owned(),
                    usage: outcome.usage.clone(),
                    created_at: now_ms,
                });
                self.observe.publish_with(|| ObserveEvent::UsageRecorded {
                    actor: caller.to_owned(),
                    model: outcome.usage.model.clone(),
                    vendor: outcome.usage.vendor.clone(),
                    input_tokens: outcome.usage.input_tokens,
                    cached_read_tokens: outcome.usage.cached_read_tokens,
                    cached_write_tokens: outcome.usage.cached_write_tokens,
                    output_tokens: outcome.usage.output_tokens,
                    reasoning_tokens: outcome.usage.reasoning_tokens,
                    cost_usd: outcome.usage.cost_usd,
                    latency_ms: outcome.usage.latency_ms,
                });

                if outcome.is_truncated() && !outcome.turn.calls.is_empty() {
                    self.metrics.inc_infer_errors();
                    let err = KernelError::oracle(
                        OracleErrorKind::InvalidRequest,
                        format!(
                            "model '{}' hit max_tokens while emitting {} capability call(s); refusing truncated arguments",
                            outcome.usage.model,
                            outcome.turn.calls.len()
                        ),
                    );
                    self.telemetry.record(TelemetryEntry::Trace {
                        kind: "oracle.truncated_tool_call".to_owned(),
                        payload: json!({
                            "caller": caller,
                            "model": outcome.usage.model,
                            "call_count": outcome.turn.calls.len(),
                        }),
                        created_at: now_ms,
                    });
                    return Err(err);
                }

                Ok(outcome)
            }
            Err(KernelError::Cancelled) => Err(KernelError::Cancelled),
            Err(err) => {
                self.metrics.inc_infer_errors();
                self.telemetry.record(TelemetryEntry::Trace {
                    kind: "oracle.infer_error".to_owned(),
                    payload: json!({
                        "caller": caller,
                        "model": requested_model,
                        "code": err.code(),
                        "retryable": err.is_retryable(),
                        "message": err.to_string(),
                    }),
                    created_at: self.clock.now_ms(),
                });
                Err(err)
            }
        }
    }

    /// Executes a single-shot non-tool generation request (`capabilities = &[]`).
    pub(crate) async fn generate(
        &self,
        req: GenerateRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<InferOutcome> {
        let ctx = Context {
            system: req.system,
            items: req.items,
        };
        let infer_req = InferRequest {
            model: req.model,
            context: &ctx,
            capabilities: &[],
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            reasoning_effort: req.reasoning_effort,
            extra: req.extra,
        };
        let noop_delta = |_: InferDelta<'_>| {};
        self.infer_step(req.caller, infer_req, cancel, &noop_delta)
            .await
    }

    /// Executes `generate` and returns concatenated `Part::Text` output (`Err(Cancelled)` if interrupted).
    pub(crate) async fn generate_text(
        &self,
        req: GenerateRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<String> {
        let outcome = self.generate(req, cancel).await?;
        if outcome.is_cancelled() || cancel.is_cancelled() {
            return Err(KernelError::Cancelled);
        }
        if outcome.finish_reason == FinishReason::ContentFilter {
            return Err(KernelError::oracle(
                OracleErrorKind::InvalidRequest,
                "generation blocked by upstream content filter",
            ));
        }
        let mut out = String::new();
        for part in outcome.turn.parts {
            if let Part::Text { text } = part {
                out.push_str(&text);
            }
        }
        Ok(out)
    }
}
