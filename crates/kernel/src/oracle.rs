// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Projection context, model specifications, and zero-copy streaming `Oracle` boundary.

use async_trait::async_trait;
use proto::capability::CapabilitySpec;
use proto::event::{AssistantTurn, EventKind, Part};
use proto::{Map, Value};
use serde::{Deserialize, Serialize};

use crate::cancel::CancelToken;
use crate::error::Result;
use crate::store::BlobStore;
use crate::telemetry::Usage;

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

/// Borrowed zero-copy incremental slice emitted during `Oracle::infer` streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferDelta<'a> {
    /// Visible assistant text chunk borrowed directly from the SSE decoder buffer.
    Text(&'a str),
    /// Reasoning/thinking chunk borrowed directly from the SSE decoder buffer.
    Reasoning(&'a str),
}

/// Higher-ranked streaming callback type allowing `Oracle::infer` to emit short-lived stack slices
/// while allowing the callback closure itself to borrow caller stack state for `'a`.
pub type DeltaHandler<'a> = dyn for<'d> Fn(InferDelta<'d>) + Send + Sync + 'a;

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
        on_delta: &DeltaHandler<'_>,
    ) -> Result<InferOutcome>;
}
