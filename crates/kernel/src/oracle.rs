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

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};

/// Transient single-step model input projected from `EventStore`, `StateStore`, and `RuntimeView`.
///
/// Aligns 1:1 with provider APIs (top-level `system` instructions plus `EventKind` turn items).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Top-level system prompt parts (persona, memory summary, runtime awareness).
    pub system: Vec<Part>,
    /// Chronological sequence of `User`, `Assistant`, and `CapabilityResult` items.
    pub items: Vec<EventKind>,
}

/// Capabilities and window budget of a concrete model endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Concrete model identifier (e.g. `"claude-sonnet-4-5"`, `"gemini-2.5-pro"`).
    pub id: String,
    /// Vendor identifier (e.g. `"anthropic"`, `"google"`, `"openai"`).
    pub vendor: String,
    /// Supported multimodal MIME patterns (e.g. `"image/png"`, `"audio/*"`).
    pub supported_mimes: Vec<String>,
    /// Maximum combined context window in tokens.
    pub max_context_tokens: usize,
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
    /// Optional vendor-specific extension parameters.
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
}

impl<'a> GenerateRequest<'a> {
    /// Convenience constructor for a plain `system` + single `user` text prompt.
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
        }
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

/// Converged outcome of a single `Oracle::infer` call (including preempted partial turns).
#[derive(Debug, Clone, PartialEq)]
pub struct InferOutcome {
    /// Assembled assistant output (containing the emitted prefix when `interrupted == true`).
    pub turn: AssistantTurn,
    /// Token, cost, and latency accounting for the actual model that served the call.
    pub usage: Usage,
    /// `true` if `CancelToken` preempted generation before stream completion.
    pub interrupted: bool,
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
/// `TelemetryEntry::Usage` and updates `RuntimeMetrics`.
#[derive(Clone)]
pub(crate) struct InferCaller {
    clock: Arc<dyn Clock>,
    oracle: Arc<dyn Oracle>,
    blobs: Arc<dyn BlobStore>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
}

impl InferCaller {
    pub(crate) fn new(
        clock: Arc<dyn Clock>,
        oracle: Arc<dyn Oracle>,
        blobs: Arc<dyn BlobStore>,
        telemetry: Arc<dyn Telemetry>,
        metrics: Arc<RuntimeMetrics>,
    ) -> Self {
        Self {
            clock,
            oracle,
            blobs,
            telemetry,
            metrics,
        }
    }

    /// Executes one streaming inference step with guaranteed telemetry and metrics accounting.
    pub(crate) async fn infer_step(
        &self,
        caller: &str,
        req: InferRequest<'_>,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> Result<InferOutcome> {
        match self
            .oracle
            .infer(req, self.blobs.as_ref(), cancel, on_delta)
            .await
        {
            Ok(outcome) => {
                self.metrics.record_infer_usage(&outcome.usage);
                self.telemetry.record(TelemetryEntry::Usage {
                    caller: caller.to_owned(),
                    usage: outcome.usage.clone(),
                    created_at: self.clock.now_ms(),
                });
                Ok(outcome)
            }
            Err(KernelError::Cancelled) => Err(KernelError::Cancelled),
            Err(err) => {
                self.metrics.inc_infer_errors();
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
            extra: None,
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
        if outcome.interrupted || cancel.is_cancelled() {
            return Err(KernelError::Cancelled);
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
