// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Two-tier semantic commutativity engine (`D_arr` and `D_val`) for concurrent Foreground
//! trajectories: zero-cost Tier-1 resource-set filtering + metered Tier-2 `arbiter_model`
//! evaluation over bounded [`TrajectoryFootprint`] summaries with asymmetric thresholds and
//! fail-closed safety.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use proto::ReasoningEffort;
use proto::capability::resource_sets_overlap;
use proto::event::EventKind;
use proto::runtime::ForegroundConcurrencyConfig;
use proto::store::ForegroundCommit;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::foreground::trajectory::{SpeculativeTrajectory, TrajectoryEntry};
use crate::oracle::{GenerateRequest, InferCaller, Oracle};
use crate::runtime::Envelope;
use crate::signal::SignalBus;
use crate::store::{BlobStore, flatten_parts_preview};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry};
use crate::text::{collapse_whitespace, excerpt_head_tail, truncate_utf8};

/// Default wall-clock budget for a single Tier-2 semantic arbiter call before fail-closed fallback.
pub const DEFAULT_ARBITER_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum intervening committed Foreground turns evaluated by Tier 2 before Tier 1 conservatively
/// forces a rebase (`ValidationVerdict::Conflict`).
pub const MAX_VALIDATION_COMMITS: usize = 16;

const MAX_FOOTPRINT_INPUTS: usize = 12;
const MAX_INPUT_PREVIEW_BYTES: usize = 2048;
const MAX_FOOTPRINT_STAGED: usize = 32;
const MAX_STAGED_ARGS_BYTES: usize = 1024;
const MAX_FOOTPRINT_EXECUTED_ACTIONS: usize = 16;
const MAX_EXECUTED_ACTION_ARGS_BYTES: usize = 512;
const MAX_REPLY_PREVIEW_BYTES: usize = 2048;
const MAX_PROMPT_RESOURCES: usize = 64;
const MAX_TRACE_REASON_BYTES: usize = 512;
const EXCERPT_MARKER: &str = " ... ";

const ARRIVAL_ARBITER_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/foreground_arbiter_arrival_system.md").trim_ascii();
const VALIDATION_ARBITER_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/foreground_arbiter_validation_system.md").trim_ascii();

/// Compact digest of one pending `Deferrable` action currently buffered inside `B_u`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StagedActionDigest {
    /// Model-assigned `CapabilityCall::call_id`.
    pub call_id: String,
    /// Encoded capability name (`send`, `talk`, `<group>__<tool>`, etc.).
    pub tool: String,
    /// Whitespace-collapsed, head/tail UTF-8-bounded JSON argument preview (`<= 1024` bytes).
    pub args_preview: String,
}

/// Compact semantic + lossless resource footprint projected from a [`SpeculativeTrajectory`].
///
/// Omits raw reasoning blocks, raw tool output payloads, and transient `<revocation_note>` entries
/// while keeping scoped `reads` and `writes` lossless for exact Tier-1 intersection checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrajectoryFootprint {
    /// Recent user input previews (newest up to 12 entries, each `<= 2048` UTF-8 bytes).
    pub inputs: Vec<String>,
    /// Lossless deduplicated sorted scoped read resource keys (`R^res`).
    pub reads: Vec<String>,
    /// Lossless deduplicated sorted scoped write resource keys (`W^res`).
    pub writes: Vec<String>,
    /// Recent executed non-`B_u` capability action summaries (newest up to 16 entries).
    pub executed_actions: Vec<String>,
    /// Pending `Deferrable` staged actions currently buffered in `B_u` (up to 32 entries).
    pub staged_actions: Vec<StagedActionDigest>,
    /// Latest non-empty assistant reply preview (`<= 2048` UTF-8 bytes, omitting reasoning).
    pub latest_reply: Option<String>,
}

impl TrajectoryFootprint {
    /// Seeds an initial footprint directly from arrival [`Envelope`]s before a newly spawned
    /// trajectory captures its first history snapshot, preventing spawn-window arrival races.
    #[must_use]
    pub fn from_envelopes(envelopes: &[Envelope]) -> Self {
        let mut inputs: Vec<String> = envelopes
            .iter()
            .filter_map(|env| {
                let preview = summarize_text_parts(&env.parts, MAX_INPUT_PREVIEW_BYTES);
                (!preview.is_empty()).then_some(preview)
            })
            .collect();
        let start = inputs.len().saturating_sub(MAX_FOOTPRINT_INPUTS);
        Self {
            inputs: inputs.split_off(start),
            ..Self::default()
        }
    }

    /// Projects a bounded semantic footprint and lossless resource sets directly from `trajectory`
    /// in memory with zero LLM cost.
    #[must_use]
    pub fn from_trajectory(trajectory: &SpeculativeTrajectory) -> Self {
        let mut all_inputs = Vec::new();
        let mut latest_reply: Option<String> = None;

        for entry in trajectory.entries() {
            let TrajectoryEntry::Event { kind, .. } = entry else {
                continue;
            };
            match kind {
                EventKind::User { parts } => {
                    let preview = summarize_text_parts(parts, MAX_INPUT_PREVIEW_BYTES);
                    if !preview.is_empty() {
                        all_inputs.push(preview);
                    }
                }
                EventKind::Assistant(turn) => {
                    let preview = summarize_text_parts(&turn.parts, MAX_REPLY_PREVIEW_BYTES);
                    if !preview.is_empty() {
                        latest_reply = Some(preview);
                    }
                }
                EventKind::CapabilityResult { .. } => {}
            }
        }

        let start = all_inputs.len().saturating_sub(MAX_FOOTPRINT_INPUTS);
        let inputs = all_inputs.split_off(start);
        let reads: Vec<String> = trajectory.read_resources().into_iter().collect();
        let writes: Vec<String> = trajectory.write_resources().into_iter().collect();
        let executed_actions = trajectory.executed_action_summaries(
            MAX_FOOTPRINT_EXECUTED_ACTIONS,
            MAX_EXECUTED_ACTION_ARGS_BYTES,
        );
        let staged_actions: Vec<StagedActionDigest> = trajectory
            .staged_actions()
            .iter()
            .take(MAX_FOOTPRINT_STAGED)
            .map(|action| {
                let compact_args = collapse_whitespace(&action.args.to_string());
                StagedActionDigest {
                    call_id: action.call_id.clone(),
                    tool: action.name.clone(),
                    args_preview: excerpt_head_tail(
                        &compact_args,
                        MAX_STAGED_ARGS_BYTES,
                        EXCERPT_MARKER,
                    ),
                }
            })
            .collect();

        Self {
            inputs,
            reads,
            writes,
            executed_actions,
            staged_actions,
            latest_reply,
        }
    }

    /// Eagerly folds a newly coalesced arrival and pruned `call_id`s into a live cached footprint
    /// so back-to-back arrivals observe the coalesced state before the worker wakes up.
    pub(crate) fn apply_coalesced_preview(
        &mut self,
        incoming: &Envelope,
        revoked_call_ids: &BTreeSet<String>,
    ) {
        if !revoked_call_ids.is_empty() {
            self.staged_actions
                .retain(|action| !revoked_call_ids.contains(&action.call_id));
        }
        let preview = summarize_text_parts(&incoming.parts, MAX_INPUT_PREVIEW_BYTES);
        if !preview.is_empty() {
            self.inputs.push(preview);
            if self.inputs.len() > MAX_FOOTPRINT_INPUTS {
                let excess = self.inputs.len() - MAX_FOOTPRINT_INPUTS;
                self.inputs.drain(..excess);
            }
        }
    }

    fn to_prompt_json(&self) -> serde_json::Value {
        let mut obj = serde_json::Map::new();
        obj.insert("inputs".to_owned(), json!(self.inputs));
        obj.insert(
            "reads".to_owned(),
            json!(format_bounded_resources(&self.reads)),
        );
        obj.insert(
            "writes".to_owned(),
            json!(format_bounded_resources(&self.writes)),
        );
        if !self.executed_actions.is_empty() {
            obj.insert("executed_actions".to_owned(), json!(self.executed_actions));
        }
        obj.insert("staged_actions".to_owned(), json!(self.staged_actions));
        if let Some(reply) = &self.latest_reply {
            obj.insert("latest_reply".to_owned(), json!(reply));
        }
        serde_json::Value::Object(obj)
    }
}

/// Decision produced by arrival commutativity classification `D_arr(x, u)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrivalVerdict {
    /// Incoming input is independent and may dispatch concurrently.
    Commute,
    /// Incoming input couples with the active trajectory and must coalesce into it, pruning any
    /// validated `revoked_call_ids` from `B_u`.
    Coalesce {
        /// Subset of `active.staged_actions` call IDs cancelled or superseded by the arrival.
        revoked_call_ids: BTreeSet<String>,
    },
}

/// Decision produced by commit/barrier commutativity validation `D_val(Δ, u)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationVerdict {
    /// Intervening commits commute semantically with the candidate trajectory; safe to commit.
    Commute,
    /// Structural or semantic conflict detected (or fail-closed fallback); trajectory must rebase.
    Conflict,
}

/// Deterministic Tier-1 structural filter result for validation `D_val(Δ, u)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier1ValidationVerdict {
    /// Zero intervening commits (`Δ` is empty); trivially commutative without calling Tier 2.
    Commute,
    /// Deterministic write overlap (`W_Δ ∩ (R_u ∪ W_u) ≠ ∅`) or stale commit window (`> 16`).
    Conflict,
    /// Non-empty intervening commits with no explicit structural overlap; requires Tier-2 check.
    NeedsSemanticCheck,
}

/// Validated Tier-2 arrival response parsed from `arbiter_model`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedArrivalResponse {
    /// Estimated coupling/coalescing probability in `[0.0, 1.0]`.
    pub conflict_probability: f64,
    /// Revoked staged action IDs filtered strictly against `active.staged_actions`.
    pub revoked_call_ids: BTreeSet<String>,
    /// Optional concise diagnostic reason (truncated for trace logging).
    pub reason: Option<String>,
}

/// Validated Tier-2 validation response parsed from `arbiter_model`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedValidationResponse {
    /// Estimated conflict probability in `[0.0, 1.0]`.
    pub conflict_probability: f64,
    /// Optional concise diagnostic reason (truncated for trace logging).
    pub reason: Option<String>,
}

#[derive(Deserialize)]
struct RawArrivalResponse {
    conflict_probability: f64,
    #[serde(default)]
    revoked_call_ids: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct RawValidationResponse {
    conflict_probability: f64,
    #[serde(default)]
    reason: Option<String>,
}

/// Executes the zero-cost deterministic Tier-1 structural filter for validation `D_val(Δ, u)`.
///
/// - Empty `intervening` → [`Tier1ValidationVerdict::Commute`].
/// - `intervening.len() > MAX_VALIDATION_COMMITS` → [`Tier1ValidationVerdict::Conflict`].
/// - Any intervening write overlapping `candidate.reads` or `candidate.writes` → [`Tier1ValidationVerdict::Conflict`].
/// - All other non-empty deltas (including pure conversational or passive `writes: []` commits)
///   → [`Tier1ValidationVerdict::NeedsSemanticCheck`].
#[must_use]
pub fn check_tier1_validation(
    intervening: &[ForegroundCommit],
    candidate: &TrajectoryFootprint,
) -> Tier1ValidationVerdict {
    if intervening.is_empty() {
        return Tier1ValidationVerdict::Commute;
    }
    if intervening.len() > MAX_VALIDATION_COMMITS {
        return Tier1ValidationVerdict::Conflict;
    }

    let delta_writes: Vec<String> = intervening
        .iter()
        .flat_map(|commit| commit.footprint.writes.iter().cloned())
        .collect();
    if !delta_writes.is_empty()
        && (resource_sets_overlap(&delta_writes, &candidate.reads)
            || resource_sets_overlap(&delta_writes, &candidate.writes))
    {
        return Tier1ValidationVerdict::Conflict;
    }

    Tier1ValidationVerdict::NeedsSemanticCheck
}

/// Strictly parses a Tier-2 arrival arbiter JSON response, rejecting missing or out-of-range
/// `conflict_probability` values and filtering `revoked_call_ids` against `valid_staged_call_ids`.
pub fn parse_arrival_response(
    raw: &str,
    valid_staged_call_ids: &BTreeSet<&str>,
) -> std::result::Result<ParsedArrivalResponse, String> {
    let cleaned = strip_optional_json_fence(raw);
    let parsed: RawArrivalResponse =
        serde_json::from_str(cleaned).map_err(|err| format!("invalid arrival JSON: {err}"))?;
    let conflict_probability = validate_probability(parsed.conflict_probability)?;
    let revoked_call_ids = parsed
        .revoked_call_ids
        .into_iter()
        .filter(|id| valid_staged_call_ids.contains(id.as_str()))
        .collect();
    let reason = sanitize_reason(parsed.reason);
    Ok(ParsedArrivalResponse {
        conflict_probability,
        revoked_call_ids,
        reason,
    })
}

/// Strictly parses a Tier-2 validation arbiter JSON response, rejecting missing or out-of-range
/// `conflict_probability` values.
pub fn parse_validation_response(
    raw: &str,
) -> std::result::Result<ParsedValidationResponse, String> {
    let cleaned = strip_optional_json_fence(raw);
    let parsed: RawValidationResponse =
        serde_json::from_str(cleaned).map_err(|err| format!("invalid validation JSON: {err}"))?;
    let conflict_probability = validate_probability(parsed.conflict_probability)?;
    let reason = sanitize_reason(parsed.reason);
    Ok(ParsedValidationResponse {
        conflict_probability,
        reason,
    })
}

/// Stateless two-tier commutativity arbiter backed by the kernel's metered [`InferCaller`].
#[derive(Clone)]
pub struct CommutativityArbiter {
    infer: InferCaller,
    telemetry: Arc<dyn Telemetry>,
    clock: Arc<dyn Clock>,
    timeout: Duration,
}

enum Tier2Failure {
    Cancelled,
    Failed(String),
}

#[derive(Clone, Copy)]
struct ArbiterDecisionTrace<'a> {
    kind: &'a str,
    tier: &'a str,
    verdict: &'a str,
    conflict_probability: Option<f64>,
    threshold: f64,
    revoked_count: usize,
    reason: Option<&'a str>,
}

impl CommutativityArbiter {
    /// Constructs a [`CommutativityArbiter`] using [`DEFAULT_ARBITER_TIMEOUT`] and full kernel
    /// usage/signal/metrics metering via [`InferCaller`].
    #[must_use]
    pub fn new(
        oracle: Arc<dyn Oracle>,
        blobs: Arc<dyn BlobStore>,
        telemetry: Arc<dyn Telemetry>,
        clock: Arc<dyn Clock>,
        metrics: Arc<RuntimeMetrics>,
        signals: Arc<SignalBus>,
    ) -> Self {
        let infer = InferCaller::new(
            Arc::clone(&clock),
            oracle,
            blobs,
            Arc::clone(&telemetry),
            metrics,
            signals,
        );
        Self {
            infer,
            telemetry,
            clock,
            timeout: DEFAULT_ARBITER_TIMEOUT,
        }
    }

    /// Overrides the per-call Tier-2 arbiter timeout (minimum 1 ms when non-zero).
    #[inline]
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Evaluates arrival commutativity `D_arr(incoming, active)`.
    ///
    /// Returns `Err(KernelError::Cancelled)` only when `cancel` fires cooperatively; absorbs
    /// timeout, Oracle, and malformed-output failures into Fail-Closed
    /// `Ok(ArrivalVerdict::Coalesce { revoked_call_ids: BTreeSet::new() })`.
    pub async fn check_arrival(
        &self,
        model: &str,
        reasoning_effort: Option<ReasoningEffort>,
        config: &ForegroundConcurrencyConfig,
        incoming: &Envelope,
        active: &TrajectoryFootprint,
        cancel: &CancelToken,
    ) -> Result<ArrivalVerdict> {
        if cancel.is_cancelled() {
            return Err(KernelError::Cancelled);
        }

        let incoming_preview = summarize_text_parts(&incoming.parts, MAX_INPUT_PREVIEW_BYTES);
        if incoming_preview.is_empty() {
            self.record_fallback_trace(
                "arrival",
                "coalesce",
                config.arrival_conflict_threshold,
                "empty incoming preview",
            );
            return Ok(ArrivalVerdict::Coalesce {
                revoked_call_ids: BTreeSet::new(),
            });
        }

        let user_prompt = json!({
            "incoming_input": incoming_preview,
            "active_task": active.to_prompt_json(),
        })
        .to_string();

        let raw = match self
            .invoke_tier2(
                "kernel:arbiter:arrival",
                model,
                reasoning_effort,
                ARRIVAL_ARBITER_SYSTEM_PROMPT,
                user_prompt,
                cancel,
            )
            .await
        {
            Ok(text) => text,
            Err(Tier2Failure::Cancelled) => return Err(KernelError::Cancelled),
            Err(Tier2Failure::Failed(err)) => {
                self.record_fallback_trace(
                    "arrival",
                    "coalesce",
                    config.arrival_conflict_threshold,
                    &err,
                );
                return Ok(ArrivalVerdict::Coalesce {
                    revoked_call_ids: BTreeSet::new(),
                });
            }
        };

        let valid_call_ids: BTreeSet<&str> = active
            .staged_actions
            .iter()
            .map(|action| action.call_id.as_str())
            .collect();
        let parsed = match parse_arrival_response(&raw, &valid_call_ids) {
            Ok(p) => p,
            Err(err) => {
                self.record_fallback_trace(
                    "arrival",
                    "coalesce",
                    config.arrival_conflict_threshold,
                    &err,
                );
                return Ok(ArrivalVerdict::Coalesce {
                    revoked_call_ids: BTreeSet::new(),
                });
            }
        };

        let coalesce = parsed.conflict_probability > config.arrival_conflict_threshold;
        let verdict = if coalesce {
            ArrivalVerdict::Coalesce {
                revoked_call_ids: parsed.revoked_call_ids,
            }
        } else {
            ArrivalVerdict::Commute
        };
        let (verdict_label, revoked_count) = match &verdict {
            ArrivalVerdict::Commute => ("commute", 0),
            ArrivalVerdict::Coalesce { revoked_call_ids } => ("coalesce", revoked_call_ids.len()),
        };
        self.record_decision_trace(ArbiterDecisionTrace {
            kind: "arrival",
            tier: "tier2",
            verdict: verdict_label,
            conflict_probability: Some(parsed.conflict_probability),
            threshold: config.arrival_conflict_threshold,
            revoked_count,
            reason: parsed.reason.as_deref(),
        });
        Ok(verdict)
    }

    /// Evaluates commit/barrier commutativity `D_val(intervening, candidate)`.
    ///
    /// Runs deterministic Tier 1 first (0ms, 0 tokens). When Tier 2 is required, returns
    /// `Err(KernelError::Cancelled)` only when `cancel` fires cooperatively, absorbing timeout,
    /// Oracle, and malformed-output failures into Fail-Closed `Ok(ValidationVerdict::Conflict)`.
    pub async fn check_validation(
        &self,
        model: &str,
        reasoning_effort: Option<ReasoningEffort>,
        config: &ForegroundConcurrencyConfig,
        intervening: &[ForegroundCommit],
        candidate: &TrajectoryFootprint,
        cancel: &CancelToken,
    ) -> Result<ValidationVerdict> {
        if cancel.is_cancelled() {
            return Err(KernelError::Cancelled);
        }

        match check_tier1_validation(intervening, candidate) {
            Tier1ValidationVerdict::Commute => return Ok(ValidationVerdict::Commute),
            Tier1ValidationVerdict::Conflict => {
                let reason = if intervening.len() > MAX_VALIDATION_COMMITS {
                    "intervening commit window exceeded cap"
                } else {
                    "explicit resource write overlap"
                };
                self.record_decision_trace(ArbiterDecisionTrace {
                    kind: "validation",
                    tier: "tier1",
                    verdict: "conflict",
                    conflict_probability: None,
                    threshold: config.validation_conflict_threshold,
                    revoked_count: 0,
                    reason: Some(reason),
                });
                return Ok(ValidationVerdict::Conflict);
            }
            Tier1ValidationVerdict::NeedsSemanticCheck => {}
        }

        let user_prompt = build_validation_prompt(intervening, candidate);
        let raw = match self
            .invoke_tier2(
                "kernel:arbiter:validation",
                model,
                reasoning_effort,
                VALIDATION_ARBITER_SYSTEM_PROMPT,
                user_prompt,
                cancel,
            )
            .await
        {
            Ok(text) => text,
            Err(Tier2Failure::Cancelled) => return Err(KernelError::Cancelled),
            Err(Tier2Failure::Failed(err)) => {
                self.record_fallback_trace(
                    "validation",
                    "conflict",
                    config.validation_conflict_threshold,
                    &err,
                );
                return Ok(ValidationVerdict::Conflict);
            }
        };

        let parsed = match parse_validation_response(&raw) {
            Ok(p) => p,
            Err(err) => {
                self.record_fallback_trace(
                    "validation",
                    "conflict",
                    config.validation_conflict_threshold,
                    &err,
                );
                return Ok(ValidationVerdict::Conflict);
            }
        };

        let verdict = if parsed.conflict_probability > config.validation_conflict_threshold {
            ValidationVerdict::Conflict
        } else {
            ValidationVerdict::Commute
        };
        let verdict_label = match verdict {
            ValidationVerdict::Commute => "commute",
            ValidationVerdict::Conflict => "conflict",
        };
        self.record_decision_trace(ArbiterDecisionTrace {
            kind: "validation",
            tier: "tier2",
            verdict: verdict_label,
            conflict_probability: Some(parsed.conflict_probability),
            threshold: config.validation_conflict_threshold,
            revoked_count: 0,
            reason: parsed.reason.as_deref(),
        });
        Ok(verdict)
    }

    fn record_fallback_trace(&self, kind: &str, verdict: &str, threshold: f64, reason: &str) {
        self.record_decision_trace(ArbiterDecisionTrace {
            kind,
            tier: "fallback",
            verdict,
            conflict_probability: None,
            threshold,
            revoked_count: 0,
            reason: Some(reason),
        });
    }

    async fn invoke_tier2(
        &self,
        caller: &str,
        model: &str,
        reasoning_effort: Option<ReasoningEffort>,
        system_prompt: &str,
        user_prompt: String,
        cancel: &CancelToken,
    ) -> std::result::Result<String, Tier2Failure> {
        if cancel.is_cancelled() {
            return Err(Tier2Failure::Cancelled);
        }
        let call_cancel = cancel.child();
        // Leave `max_tokens` unset (`None`) so providers apply each model's full native output
        // ceiling instead of truncating reasoning-by-default models mid-JSON or triggering HTTP 400
        // on smaller models; non-reasoning models still stop naturally at `}`.
        let mut req = GenerateRequest::prompt(caller, model, system_prompt, user_prompt)
            .with_temperature(0.0);
        if let Some(effort) = reasoning_effort {
            req = req.with_reasoning_effort(effort);
        }

        match tokio::time::timeout(self.timeout, self.infer.generate_text(req, &call_cancel)).await
        {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(KernelError::Cancelled)) if cancel.is_cancelled() => {
                Err(Tier2Failure::Cancelled)
            }
            Ok(Err(err)) => Err(Tier2Failure::Failed(format!(
                "oracle error ({}): {err}",
                err.code()
            ))),
            Err(_elapsed) => {
                call_cancel.cancel();
                if cancel.is_cancelled() {
                    Err(Tier2Failure::Cancelled)
                } else {
                    Err(Tier2Failure::Failed(format!(
                        "arbiter timeout after {}ms",
                        self.timeout.as_millis()
                    )))
                }
            }
        }
    }

    fn record_decision_trace(&self, trace: ArbiterDecisionTrace<'_>) {
        let mut payload = serde_json::Map::new();
        payload.insert("kind".to_owned(), json!(trace.kind));
        payload.insert("tier".to_owned(), json!(trace.tier));
        payload.insert("verdict".to_owned(), json!(trace.verdict));
        payload.insert("threshold".to_owned(), json!(trace.threshold));
        if let Some(prob) = trace.conflict_probability {
            payload.insert("conflict_probability".to_owned(), json!(prob));
        }
        if trace.revoked_count > 0 {
            payload.insert("revoked_count".to_owned(), json!(trace.revoked_count));
        }
        if let Some(r) = trace.reason {
            payload.insert(
                "reason".to_owned(),
                json!(truncate_utf8(
                    &collapse_whitespace(r),
                    MAX_TRACE_REASON_BYTES,
                    "..."
                )),
            );
        }
        self.telemetry.record(TelemetryEntry::Trace {
            kind: "foreground.arbiter_decision".to_owned(),
            payload: serde_json::Value::Object(payload),
            created_at: self.clock.now_ms(),
        });
    }
}

fn build_validation_prompt(
    intervening: &[ForegroundCommit],
    candidate: &TrajectoryFootprint,
) -> String {
    let updates: Vec<serde_json::Value> = intervening
        .iter()
        .map(|commit| {
            json!({
                "version": commit.version,
                "reads": format_bounded_resources(&commit.footprint.reads),
                "writes": format_bounded_resources(&commit.footprint.writes),
                "summary": commit.footprint.summary,
            })
        })
        .collect();
    json!({
        "recently_completed_updates": updates,
        "candidate_task": candidate.to_prompt_json(),
    })
    .to_string()
}

fn summarize_text_parts(parts: &[proto::event::Part], max_bytes: usize) -> String {
    let compact = collapse_whitespace(&flatten_parts_preview(parts));
    excerpt_head_tail(&compact, max_bytes, EXCERPT_MARKER)
}

fn format_bounded_resources(resources: &[String]) -> Vec<String> {
    if resources.len() <= MAX_PROMPT_RESOURCES {
        return resources.to_vec();
    }
    let mut out = Vec::with_capacity(MAX_PROMPT_RESOURCES + 1);
    out.extend(resources.iter().take(MAX_PROMPT_RESOURCES).cloned());
    out.push(format!(
        "... (+{} more)",
        resources.len() - MAX_PROMPT_RESOURCES
    ));
    out
}

fn strip_optional_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(after_open) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some(newline_idx) = after_open.find('\n') else {
        return trimmed;
    };
    let lang = after_open[..newline_idx].trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("json") {
        return trimmed;
    }
    let body = &after_open[newline_idx + 1..];
    let Some(stripped) = body.trim_end().strip_suffix("```") else {
        return trimmed;
    };
    stripped.trim()
}

fn validate_probability(value: f64) -> std::result::Result<f64, String> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(format!(
            "conflict_probability ({value}) must be finite and within [0.0, 1.0]"
        ));
    }
    Ok(value)
}

fn sanitize_reason(reason: Option<String>) -> Option<String> {
    reason.and_then(|raw| {
        let compact = collapse_whitespace(&raw);
        (!compact.is_empty()).then(|| truncate_utf8(&compact, MAX_TRACE_REASON_BYTES, "..."))
    })
}
