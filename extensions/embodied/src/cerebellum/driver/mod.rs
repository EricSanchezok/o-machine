// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Internal `CerebellumDriver` trait and shared HTTP/math helpers for remote System-1 policies.

pub(crate) mod action_chunk;
pub(crate) mod decision;
pub(crate) mod http_custom;
pub(crate) mod openai_chat;

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::RequestBuilder;
use sdk::CancelToken;

use crate::contract::{
    CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, CerebellumStepResponse,
    CerebellumTestReport, EmbodiedError, Result,
};

/// Internal protocol driver interface for invoking a remote System-1 Cerebellum API.
#[async_trait]
pub(crate) trait CerebellumDriver: Send + Sync {
    /// Executes one remote Cerebellum inference step honoring `timeout` and `cancel`.
    async fn step(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        req: &CerebellumStepRequest,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse>;

    /// Probes remote connectivity and basic schema readiness (`embodied.cerebellum.test`).
    async fn probe(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumTestReport>;

    /// Resets optional server-side temporal state for `session_id` when `spec.stateful_session == true`.
    async fn reset_session(
        &self,
        _spec: &CerebellumSpec,
        _api_key: Option<&str>,
        _session_id: &str,
        _timeout: Duration,
    ) -> Result<()> {
        Ok(())
    }
}

/// Instantiates the concrete [`CerebellumDriver`] matching `protocol`.
#[must_use]
pub(crate) fn build_driver(
    protocol: CerebellumProtocol,
    http: reqwest::Client,
) -> Arc<dyn CerebellumDriver> {
    match protocol {
        CerebellumProtocol::OpenRouterDecisions => Arc::new(decision::DecisionDriver::new(
            http,
            decision::openrouter::OpenRouterDecisionsWire,
        )),
        CerebellumProtocol::TypeSafeSystemOne => Arc::new(decision::DecisionDriver::new(
            http,
            decision::typesafe::TypeSafeSystemOneWire,
        )),
        CerebellumProtocol::GeminiDecisions => Arc::new(decision::DecisionDriver::new(
            http,
            decision::gemini::GeminiDecisionsWire,
        )),
        CerebellumProtocol::OpenAiDecisions => Arc::new(decision::DecisionDriver::new(
            http,
            decision::openai::OpenAiDecisionsWire,
        )),
        CerebellumProtocol::DecisionEvaluate => Arc::new(decision::DecisionDriver::new(
            http,
            decision::evaluate::DecisionEvaluateWire,
        )),
        CerebellumProtocol::OpenAiChat => Arc::new(openai_chat::OpenAiChatDriver::new(http)),
        CerebellumProtocol::ActionChunk => Arc::new(action_chunk::ActionChunkDriver::new(http)),
        CerebellumProtocol::HttpCustom => Arc::new(http_custom::HttpCustomDriver::new(http)),
    }
}

/// Attaches the configured authentication header (`spec.auth_header_name` -> protocol default
/// header such as `x-goog-api-key` -> `Authorization: Bearer <key>`).
pub(crate) fn apply_auth_header(
    builder: RequestBuilder,
    spec: &CerebellumSpec,
    api_key: Option<&str>,
) -> RequestBuilder {
    let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) else {
        return builder;
    };
    let custom_header = spec
        .auth_header_name
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or_else(|| spec.protocol.default_auth_header());
    if let Some(header_name) = custom_header {
        builder.header(header_name, key)
    } else {
        builder.bearer_auth(key)
    }
}

/// Computes normalized Shannon entropy `H(p) / ln(N) ∈ [0.0, 1.0]` over non-negative probabilities.
#[must_use]
pub(crate) fn compute_normalized_entropy(probs: &[f32]) -> f32 {
    if probs.len() <= 1 {
        return 0.0;
    }
    let sum: f64 = probs
        .iter()
        .copied()
        .filter(|p| p.is_finite() && *p > 0.0)
        .map(f64::from)
        .sum();
    if sum <= f64::EPSILON {
        return 1.0;
    }
    let mut entropy = 0.0_f64;
    for &p in probs {
        if p.is_finite() && p > 0.0 {
            let norm = f64::from(p) / sum;
            entropy -= norm * norm.ln();
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let max_entropy = (probs.len() as f64).ln();
    if max_entropy <= f64::EPSILON {
        return 0.0;
    }
    #[allow(clippy::cast_possible_truncation)]
    let normalized = (entropy / max_entropy).clamp(0.0, 1.0) as f32;
    normalized
}

/// Awaits `fut` with both `timeout` and cooperative `cancel`.
pub(crate) async fn run_bounded<F, T>(
    fut: F,
    timeout: Duration,
    cancel: &CancelToken,
    context: &str,
) -> Result<T>
where
    F: std::future::Future<Output = std::result::Result<T, reqwest::Error>>,
{
    let timed = tokio::time::timeout(timeout, fut);
    let Some(res) = cancel.run_until_cancelled(timed).await else {
        return Err(EmbodiedError::Cancelled);
    };
    match res {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => {
            if err.is_timeout() {
                Err(EmbodiedError::Timeout(format!("{context}: {err}")))
            } else {
                Err(EmbodiedError::Transport(format!("{context}: {err}")))
            }
        }
        Err(_) => Err(EmbodiedError::Timeout(format!(
            "{context} exceeded {}ms",
            timeout.as_millis()
        ))),
    }
}

/// Returns elapsed milliseconds saturating cleanly to `u64`.
#[inline]
#[must_use]
pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Truncates a remote HTTP error response body safely on a UTF-8 char boundary for diagnostics.
#[must_use]
pub(crate) fn truncate_diag(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= 240 {
        return trimmed.to_owned();
    }
    let mut end = 240;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &trimmed[..end])
}
