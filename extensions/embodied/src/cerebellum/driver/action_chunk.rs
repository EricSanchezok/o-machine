// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ActionChunkDriver` targeting remote continuous Vision-Language-Action (VLA) chunking servers
//! (`LeRobot` / `SmolVLA` / π0.5 / GR00T / `GameDojo` / `NitroGen`) with optional Real-Time Chunking (RTC)
//! frozen prefix, `stop_probability`, and stateful `session_id` + `/reset` lifecycle.
//!
//! Source: Physical Intelligence *Real-Time Execution of Action Chunking Flow Policies (RTC)*
//! (`arXiv:2506.07339`, <https://arxiv.org/abs/2506.07339>) and Hugging Face `LeRobot` *`SmolVLA`*
//! (`arXiv:2506.01844`, <https://arxiv.org/abs/2506.01844>) — derived remote chunking request/response
//! and stateful session reset envelope.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sdk::CancelToken;
use serde::Deserialize;
use serde_json::{Map, json};

use crate::cerebellum::driver::{
    CerebellumDriver, apply_auth_header, elapsed_ms, run_bounded, truncate_diag,
};
use crate::contract::{
    ActionChunkPayload, ActionMode, CerebellumConfidence, CerebellumDecision, CerebellumEscalation,
    CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, CerebellumStepResponse,
    CerebellumTestReport, EmbodiedError, Result,
};

/// Remote driver for continuous `action_chunk` VLA endpoints.
pub(crate) struct ActionChunkDriver {
    http: reqwest::Client,
}

impl ActionChunkDriver {
    #[must_use]
    pub(crate) const fn new(http: reqwest::Client) -> Self {
        Self { http }
    }

    fn step_url(endpoint: &str) -> String {
        let trimmed = endpoint.trim_end_matches('/');
        if trimmed.ends_with("/step") || trimmed.ends_with("/act") || trimmed.ends_with("/predict")
        {
            trimmed.to_owned()
        } else {
            format!("{trimmed}/step")
        }
    }

    fn reset_url(endpoint: &str) -> String {
        let trimmed = endpoint.trim_end_matches('/');
        let base = trimmed
            .strip_suffix("/step")
            .or_else(|| trimmed.strip_suffix("/act"))
            .or_else(|| trimmed.strip_suffix("/predict"))
            .unwrap_or(trimmed);
        format!("{base}/reset")
    }

    fn health_url(endpoint: &str) -> String {
        let trimmed = endpoint.trim_end_matches('/');
        let base = trimmed
            .strip_suffix("/step")
            .or_else(|| trimmed.strip_suffix("/act"))
            .or_else(|| trimmed.strip_suffix("/predict"))
            .unwrap_or(trimmed);
        format!("{base}/health")
    }
}

#[derive(Debug, Deserialize)]
struct ActionChunkServerResponse {
    #[serde(default)]
    chunk_id: Option<String>,
    #[serde(default)]
    dt_ms: Option<u32>,
    #[serde(default)]
    action_space_id: Option<String>,
    #[serde(default)]
    steps: Vec<Vec<f32>>,
    #[serde(default)]
    stop_probability: Option<f32>,
    #[serde(default)]
    confidence: Option<CerebellumConfidence>,
    #[serde(default)]
    escalation: Option<CerebellumEscalation>,
}

#[async_trait]
impl CerebellumDriver for ActionChunkDriver {
    async fn step(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        req: &CerebellumStepRequest,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse> {
        let chunk_spec = req.action_request.chunk_spec.as_ref().ok_or_else(|| {
            EmbodiedError::InvalidArgument(
                "action_chunk driver requires action_request.chunk_spec".to_owned(),
            )
        })?;

        let started = Instant::now();
        let url = Self::step_url(&spec.endpoint);

        let frames = if spec.supports_vision {
            &req.perception.frames
        } else {
            &Vec::new()
        };

        let payload = json!({
            "request_id": req.request_id,
            "session_id": req.session_id,
            "body_id": req.body_id,
            "directive_revision": req.directive_revision,
            "step_sequence": req.step_sequence,
            "model": spec.model,
            "directive": req.directive,
            "perception": {
                "sequence": req.perception.sequence,
                "timestamp_ms": req.perception.timestamp_ms,
                "summary_text": req.perception.summary_text,
                "state": req.perception.state,
                "tensors": req.perception.tensors,
                "frames": frames,
                "cues": req.perception.cues,
            },
            "chunk_spec": chunk_spec,
        });

        let builder = apply_auth_header(self.http.post(&url).json(&payload), spec, api_key);
        let resp = run_bounded(builder.send(), timeout, cancel, "action_chunk request").await?;
        let status = resp.status();
        let body_text = run_bounded(resp.text(), timeout, cancel, "action_chunk body").await?;
        if !status.is_success() {
            return Err(EmbodiedError::Transport(format!(
                "action_chunk HTTP {status}: {}",
                truncate_diag(&body_text)
            )));
        }

        let parsed: ActionChunkServerResponse =
            serde_json::from_str(&body_text).map_err(|err| {
                EmbodiedError::Transport(format!("invalid action_chunk JSON response: {err}"))
            })?;

        if parsed.steps.is_empty() {
            return Err(EmbodiedError::Transport(
                "action_chunk response returned empty steps trajectory".to_owned(),
            ));
        }

        let returned_space = parsed
            .action_space_id
            .unwrap_or_else(|| chunk_spec.action_space_id.clone());
        if returned_space != chunk_spec.action_space_id {
            return Err(EmbodiedError::Incompatible(format!(
                "action_chunk returned action_space_id '{returned_space}' (expected '{}')",
                chunk_spec.action_space_id
            )));
        }

        let chunk = ActionChunkPayload {
            chunk_id: parsed
                .chunk_id
                .unwrap_or_else(|| format!("chunk_{}", req.step_sequence)),
            dt_ms: parsed.dt_ms.unwrap_or(chunk_spec.dt_ms),
            action_space_id: returned_space,
            steps: parsed.steps,
        };

        Ok(CerebellumStepResponse {
            usage: None,
            request_id: req.request_id.clone(),
            cerebellum_id: spec.id.clone(),
            directive_revision: req.directive_revision,
            step_sequence: req.step_sequence,
            latency_ms: elapsed_ms(started),
            decision: CerebellumDecision {
                mode: ActionMode::ActionChunk,
                selected_option_id: None,
                axis_choices: BTreeMap::new(),
                axis_probabilities: BTreeMap::new(),
                params: Map::new(),
                action_chunk: Some(chunk),
                stop_probability: parsed.stop_probability.map(|p| p.clamp(0.0, 1.0)),
            },
            confidence: parsed.confidence.unwrap_or_default(),
            escalation: parsed.escalation.unwrap_or_default(),
        })
    }

    async fn reset_session(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        session_id: &str,
        timeout: Duration,
    ) -> Result<()> {
        if !spec.stateful_session {
            return Ok(());
        }
        let url = Self::reset_url(&spec.endpoint);
        let cancel = CancelToken::new();
        let builder = apply_auth_header(
            self.http
                .post(&url)
                .json(&json!({ "session_id": session_id })),
            spec,
            api_key,
        );
        let resp = run_bounded(builder.send(), timeout, &cancel, "action_chunk reset").await?;
        if !resp.status().is_success() {
            return Err(EmbodiedError::Transport(format!(
                "action_chunk reset HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }

    async fn probe(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumTestReport> {
        let started = Instant::now();
        let url = Self::health_url(&spec.endpoint);
        let builder = apply_auth_header(self.http.get(&url), spec, api_key);
        match run_bounded(builder.send(), timeout, cancel, "action_chunk health").await {
            Ok(resp) if resp.status().is_success() => Ok(CerebellumTestReport {
                cerebellum_id: (!spec.id.is_empty()).then(|| spec.id.clone()),
                protocol: CerebellumProtocol::ActionChunk,
                resolved_endpoint: url,
                resolved_model: spec.model.clone(),
                ok: true,
                latency_ms: elapsed_ms(started),
                message: format!("action_chunk health probe OK (HTTP {})", resp.status()),
            }),
            Ok(resp) => Ok(CerebellumTestReport {
                cerebellum_id: (!spec.id.is_empty()).then(|| spec.id.clone()),
                protocol: CerebellumProtocol::ActionChunk,
                resolved_endpoint: url,
                resolved_model: spec.model.clone(),
                ok: false,
                latency_ms: elapsed_ms(started),
                message: format!(
                    "action_chunk health endpoint returned HTTP {}",
                    resp.status()
                ),
            }),
            Err(err) => Ok(CerebellumTestReport {
                cerebellum_id: (!spec.id.is_empty()).then(|| spec.id.clone()),
                protocol: CerebellumProtocol::ActionChunk,
                resolved_endpoint: url,
                resolved_model: spec.model.clone(),
                ok: false,
                latency_ms: elapsed_ms(started),
                message: err.to_string(),
            }),
        }
    }
}
