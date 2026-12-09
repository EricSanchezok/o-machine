// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `DjevDriver` targeting `DJev-serve` / `NanoJev` single-forward parallel option evaluation
//! (`POST /api/evaluate`), dynamically constructing questions from Body-declared `options`,
//! `decision_axes[]`, and `escalation_codes[]` with zero hardcoded domain priors.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sdk::CancelToken;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cerebellum::driver::{
    CerebellumDriver, apply_auth_header, compute_normalized_entropy, elapsed_ms, run_bounded,
};
use crate::contract::{
    ActionMode, CerebellumConfidence, CerebellumDecision, CerebellumEscalation, CerebellumProtocol,
    CerebellumSpec, CerebellumStepRequest, CerebellumStepResponse, CerebellumTestReport,
    EmbodiedError, EscalationUrgency, Result,
};

const QUESTION_ACTION: &str = "action";
const QUESTION_ESCALATION: &str = "escalation";
const AXIS_PREFIX: &str = "axis:";

/// Remote driver for `djev_evaluate` endpoints (`POST /api/evaluate`).
pub(crate) struct DjevDriver {
    http: reqwest::Client,
}

impl DjevDriver {
    #[must_use]
    pub(crate) const fn new(http: reqwest::Client) -> Self {
        Self { http }
    }

    fn evaluate_url(endpoint: &str) -> String {
        let trimmed = endpoint.trim_end_matches('/');
        if trimmed.ends_with("/api/evaluate") || trimmed.ends_with("/evaluate") {
            trimmed.to_owned()
        } else {
            format!("{trimmed}/api/evaluate")
        }
    }
}

#[derive(Debug, Deserialize)]
struct DjevEvaluateResponse {
    #[serde(default)]
    answers: BTreeMap<String, DjevAnswer>,
    #[serde(default)]
    results: BTreeMap<String, DjevAnswer>,
}

#[derive(Debug, Deserialize)]
struct DjevAnswer {
    #[serde(default)]
    choice: Option<String>,
    #[serde(default)]
    selected: Option<String>,
    #[serde(default)]
    probabilities: BTreeMap<String, f32>,
    #[serde(default)]
    candidate_mass: Option<f32>,
    #[serde(default)]
    confidence: Option<f32>,
}

#[async_trait]
impl CerebellumDriver for DjevDriver {
    #[allow(clippy::too_many_lines)]
    async fn step(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        req: &CerebellumStepRequest,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse> {
        if req.action_request.options.is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "djev_evaluate requires at least one discrete option in perception".to_owned(),
            ));
        }

        let started = Instant::now();
        let url = Self::evaluate_url(&spec.endpoint);

        // Prefix: stable across constant `directive_revision` for remote KV prefix caching.
        let mut prefix = format!("Directive Intent: {}\n", req.directive.intent);
        if !req.directive.rules.is_empty() {
            prefix.push_str("Rules:\n");
            for rule in &req.directive.rules {
                let _ = writeln!(prefix, "- {rule}");
            }
        }
        if !req.directive.params.is_empty()
            && let Ok(params_json) = serde_json::to_string(&req.directive.params)
        {
            let _ = writeln!(prefix, "Directive Params: {params_json}");
        }

        // Suffix: live atomic perception + cues + active execution + discrete option table.
        let mut suffix = format!(
            "Perception seq={} ts={}:\n{}\n",
            req.perception.sequence, req.perception.timestamp_ms, req.perception.summary_text
        );
        if !req.perception.state.is_null()
            && let Ok(state_json) = serde_json::to_string(&req.perception.state)
        {
            let _ = writeln!(suffix, "State: {state_json}");
        }
        if !req.perception.cues.is_empty() {
            suffix.push_str("Ambient Cues (read-only):\n");
            for cue in &req.perception.cues {
                let _ = writeln!(
                    suffix,
                    "- [{} age={}ms] {}",
                    cue.source, cue.age_ms, cue.text
                );
            }
        }
        if let Some(ref active) = req.perception.active_execution {
            let _ = writeln!(
                suffix,
                "Active Execution: action_id={} elapsed_ms={} interruptible={} stalled={}",
                active.action_id, active.elapsed_ms, active.interruptible, active.stalled
            );
        }
        suffix.push_str("Valid Options:\n");
        let mut action_choices = Map::new();
        for opt in &req.action_request.options {
            let _ = writeln!(suffix, "- {}: {}", opt.id, opt.label);
            action_choices.insert(opt.id.clone(), Value::String(opt.label.clone()));
        }

        // Build data-driven parallel questions (action + Body decision_axes + escalation_codes).
        let mut questions = Vec::new();
        questions.push(json!({
            "name": QUESTION_ACTION,
            "type": "choice",
            "instructions": "Select the single best valid option ID to execute next.",
            "choices": action_choices,
        }));

        for axis in &req.action_request.decision_axes {
            if axis.choices.is_empty() {
                continue;
            }
            questions.push(json!({
                "name": format!("{AXIS_PREFIX}{}", axis.name),
                "type": "choice",
                "instructions": axis.instructions,
                "choices": axis.choices,
            }));
        }

        if !req.action_request.escalation_codes.is_empty() {
            let mut esc_choices = Map::new();
            esc_choices.insert(
                "none".to_owned(),
                Value::String("Continue autonomous execution without waking Brain".to_owned()),
            );
            for code in &req.action_request.escalation_codes {
                esc_choices.insert(code.clone(), Value::String(format!("Escalate: {code}")));
            }
            questions.push(json!({
                "name": QUESTION_ESCALATION,
                "type": "choice",
                "instructions": "Decide whether to escalate to the Brain now, or choose 'none'.",
                "choices": esc_choices,
            }));
        }

        let mut payload = json!({
            "request_id": req.request_id,
            "session_id": req.session_id,
            "prefix_cache_key": req.prefix_cache_key,
            "prefix": prefix,
            "suffix": suffix,
            "questions": questions,
        });
        if let Some(ref model) = spec.model {
            payload["model"] = Value::String(model.clone());
        }
        if spec.supports_vision && !req.perception.frames.is_empty() {
            payload["images"] = serde_json::to_value(&req.perception.frames).unwrap_or(Value::Null);
        }

        let builder = apply_auth_header(self.http.post(&url).json(&payload), spec, api_key);
        let resp = run_bounded(builder.send(), timeout, cancel, "djev_evaluate request").await?;
        let status = resp.status();
        let body_text = run_bounded(resp.text(), timeout, cancel, "djev_evaluate body").await?;
        if !status.is_success() {
            return Err(EmbodiedError::Transport(format!(
                "djev_evaluate HTTP {status}: {}",
                truncate_diag(&body_text)
            )));
        }

        let parsed: DjevEvaluateResponse = serde_json::from_str(&body_text).map_err(|err| {
            EmbodiedError::Transport(format!("invalid djev_evaluate JSON response: {err}"))
        })?;
        let answers = if parsed.answers.is_empty() {
            parsed.results
        } else {
            parsed.answers
        };

        let action_answer = answers.get(QUESTION_ACTION).ok_or_else(|| {
            EmbodiedError::Transport("djev_evaluate response missing 'action' answer".to_owned())
        })?;

        let (selected_option_id, top1_prob, entropy, candidate_mass, distribution) =
            parse_choice_answer(action_answer, &req.action_request.options)?;

        let mut axis_choices = BTreeMap::new();
        for axis in &req.action_request.decision_axes {
            let key = format!("{AXIS_PREFIX}{}", axis.name);
            if let Some(ans) = answers.get(&key)
                && let Some(chosen) = pick_choice(ans)
                && axis.choices.contains_key(&chosen)
            {
                axis_choices.insert(axis.name.clone(), chosen);
            }
        }

        let escalation = if let Some(esc_ans) = answers.get(QUESTION_ESCALATION) {
            let chosen = pick_choice(esc_ans);
            match chosen.as_deref() {
                Some("none") | None => CerebellumEscalation::default(),
                Some(code) => {
                    let conf = esc_ans
                        .probabilities
                        .get(code)
                        .copied()
                        .or(esc_ans.confidence);
                    let urgent = code.eq_ignore_ascii_case("emergency");
                    CerebellumEscalation {
                        code: Some(code.to_owned()),
                        urgency: if urgent {
                            EscalationUrgency::Urgent
                        } else {
                            EscalationUrgency::High
                        },
                        halt_cerebellum: urgent,
                        confidence: conf,
                        reason: Some(format!("djev_evaluate selected escalation '{code}'")),
                    }
                }
            }
        } else {
            CerebellumEscalation::default()
        };

        Ok(CerebellumStepResponse {
            request_id: req.request_id.clone(),
            cerebellum_id: spec.id.clone(),
            directive_revision: req.directive_revision,
            step_sequence: req.step_sequence,
            latency_ms: elapsed_ms(started),
            decision: CerebellumDecision {
                mode: ActionMode::DiscreteChoice,
                selected_option_id: Some(selected_option_id),
                axis_choices,
                params: Map::new(),
                action_chunk: None,
                stop_probability: None,
            },
            confidence: CerebellumConfidence {
                top1_probability: top1_prob,
                normalized_entropy: entropy,
                candidate_mass,
                distribution,
            },
            escalation,
        })
    }

    async fn probe(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        timeout: Duration,
    ) -> Result<CerebellumTestReport> {
        let started = Instant::now();
        let cancel = CancelToken::new();
        let synthetic = CerebellumStepRequest {
            request_id: "probe_djev".to_owned(),
            session_id: None,
            body_id: "probe".to_owned(),
            directive_revision: 1,
            step_sequence: 1,
            prefix_cache_key: "sha256:probe".to_owned(),
            budget_ms: u64::try_from(timeout.as_millis()).unwrap_or(2_000),
            directive: crate::contract::CerebellumDirectiveInput {
                intent: "Health probe: choose option a.".to_owned(),
                rules: Vec::new(),
                params: Map::new(),
            },
            perception: crate::contract::CerebellumPerceptionInput {
                sequence: 1,
                timestamp_ms: 0,
                summary_text: "Connectivity check".to_owned(),
                state: Value::Null,
                tensors: Vec::new(),
                frames: Vec::new(),
                cues: Vec::new(),
                active_execution: None,
            },
            action_request: crate::contract::CerebellumActionRequest {
                mode: ActionMode::DiscreteChoice,
                options: vec![
                    crate::contract::DiscreteOption {
                        id: "a".to_owned(),
                        label: "Select option a".to_owned(),
                        tags: Vec::new(),
                        target_ref: None,
                        interruptible: true,
                        preempt_hysteresis: false,
                        estimated_duration_ms: None,
                    },
                    crate::contract::DiscreteOption {
                        id: "b".to_owned(),
                        label: "Select option b".to_owned(),
                        tags: Vec::new(),
                        target_ref: None,
                        interruptible: true,
                        preempt_hysteresis: false,
                        estimated_duration_ms: None,
                    },
                ],
                decision_axes: Vec::new(),
                escalation_codes: Vec::new(),
                chunk_spec: None,
            },
        };

        match self.step(spec, api_key, &synthetic, timeout, &cancel).await {
            Ok(resp) => Ok(CerebellumTestReport {
                cerebellum_id: spec.id.clone(),
                protocol: CerebellumProtocol::DjevEvaluate,
                ok: true,
                latency_ms: elapsed_ms(started),
                message: format!(
                    "djev_evaluate probe succeeded (selected={:?}, top1={:?})",
                    resp.decision.selected_option_id, resp.confidence.top1_probability
                ),
            }),
            Err(err) => Ok(CerebellumTestReport {
                cerebellum_id: spec.id.clone(),
                protocol: CerebellumProtocol::DjevEvaluate,
                ok: false,
                latency_ms: elapsed_ms(started),
                message: err.to_string(),
            }),
        }
    }
}

fn pick_choice(ans: &DjevAnswer) -> Option<String> {
    if let Some(ref c) = ans.choice
        && !c.trim().is_empty()
    {
        return Some(c.clone());
    }
    if let Some(ref s) = ans.selected
        && !s.trim().is_empty()
    {
        return Some(s.clone());
    }
    ans.probabilities
        .iter()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(k, _)| k.clone())
}

#[allow(clippy::type_complexity)]
fn parse_choice_answer(
    answer: &DjevAnswer,
    options: &[crate::contract::DiscreteOption],
) -> Result<(
    String,
    Option<f32>,
    Option<f32>,
    Option<f32>,
    BTreeMap<String, f32>,
)> {
    let valid_ids: std::collections::BTreeSet<&str> =
        options.iter().map(|o| o.id.as_str()).collect();

    let mut filtered_probs = BTreeMap::new();
    let mut prob_sum = 0.0_f32;
    for (k, &v) in &answer.probabilities {
        if valid_ids.contains(k.as_str()) && v.is_finite() && v >= 0.0 {
            filtered_probs.insert(k.clone(), v);
            prob_sum += v;
        }
    }

    let chosen = pick_choice(answer)
        .filter(|c| valid_ids.contains(c.as_str()))
        .or_else(|| {
            filtered_probs
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(k, _)| k.clone())
        })
        .ok_or_else(|| {
            EmbodiedError::Transport(
                "djev_evaluate did not return any valid option_id matching current options"
                    .to_owned(),
            )
        })?;

    let top1 = filtered_probs
        .get(&chosen)
        .copied()
        .or(answer.confidence)
        .map(|p| p.clamp(0.0, 1.0));

    let probs_vec: Vec<f32> = filtered_probs.values().copied().collect();
    let entropy = if probs_vec.is_empty() {
        None
    } else {
        Some(compute_normalized_entropy(&probs_vec))
    };

    let candidate_mass = answer
        .candidate_mass
        .or_else(|| (!filtered_probs.is_empty()).then_some(prob_sum.clamp(0.0, 1.0)));

    Ok((chosen, top1, entropy, candidate_mass, filtered_probs))
}

fn truncate_diag(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= 240 {
        trimmed.to_owned()
    } else {
        let mut end = 240;
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    }
}
