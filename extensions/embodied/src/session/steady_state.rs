// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-agnostic steady-state, single-option quiet, and event-driven cruise decision
//! continuation ("coasting"):
//!
//! 1. **Substantive Steady-State Continuation (`STEADY_STATE_THRESHOLD = 3`)**:
//!    When a Body emits `3` consecutive perception frames whose normalized substantive decision
//!    context (stripped of purely volatile clock/age/countdown/micro-jitter telemetry) produces
//!    the exact same discrete/structured decision with zero pending escalations or stalls, the
//!    session holds that committed decision locally (`0 ms`, `0` tokens) with periodic local
//!    `body.execute` keepalives (`STEADY_STATE_KEEPALIVE_MS`). Any substantive shift wakes the
//!    remote Cerebellum immediately (`0 ms`).
//! 2. **Single-Option Quiet Continuation (`SINGLE_OPTION_QUIET_THRESHOLD = 1`)**:
//!    When there is only one valid action option, zero active topics, zero sensory cues, zero
//!    vision frames, and no stall, once the Cerebellum has committed its decision (including any
//!    multi-choice decision axes) under that quiet structure, the session continues holding that
//!    decision locally (`0 ms`, `0` tokens) until a second option, topic, cue, axis-choice change,
//!    stall, or revision change arrives (`0 ms` wakeup).
//! 3. **Event-Driven Smooth-Cruise Continuation (`CRUISE_RECHECK_MS = 2_000 ms`)**:
//!    While an `active_execution` is actively progressing across frames (`substantive` fingerprint
//!    advancing) with `committed.option_id == exec.action_id` confirmed across `>= 2` remote ticks,
//!    zero cues, zero `High`/`Urgent` topics, zero vision frames, and an unchanged menu/topic/axis
//!    structure (`cruise` fingerprint), remote re-evaluation is throttled to `CRUISE_RECHECK_MS`
//!    while preserving `0 ms` immediate wakeup on any cue, high-urgency topic, option/topic/axis
//!    change, completion, stall, or revision bump.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use crate::contract::{
    ActionMode, ActiveExecution, CerebellumStepRequest, DecisionAxisSpec, DiscreteOption,
    EscalationUrgency,
};

/// Consecutive unchanged ticks with identical decision required before entering substantive
/// steady-state continuation.
pub(crate) const STEADY_STATE_THRESHOLD: u32 = 3;

/// Remote confirmations required under an unchanged single-option quiet menu before local
/// continuation begins.
pub(crate) const SINGLE_OPTION_QUIET_THRESHOLD: u32 = 1;

/// Consecutive remote confirmations of an actively progressing `active_execution` required before
/// event-driven cruise throttling engages.
pub(crate) const CRUISE_STREAK_THRESHOLD: u32 = 2;

/// Interval between routine remote Cerebellum rechecks during smooth active cruise.
pub(crate) const CRUISE_RECHECK_MS: i64 = 2_000;

/// Interval between lightweight local `body.execute` keepalives while coasting so Body-side
/// System-0 deadman watchdogs stay alive without spamming transport or trace rings.
pub(crate) const STEADY_STATE_KEEPALIVE_MS: i64 = 5_000;

/// Active local continuation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContinuationMode {
    Substantive,
    SingleOptionQuiet,
    Cruise,
}

impl ContinuationMode {
    #[must_use]
    pub(crate) const fn entry_note(self) -> &'static str {
        match self {
            Self::Substantive => "steady-state continuation active after 3 unchanged ticks",
            Self::SingleOptionQuiet => {
                "single-option quiet continuation active (1 option, 0 topics, 0 cues)"
            }
            Self::Cruise => "event-driven cruise continuation active (2000ms recheck)",
        }
    }
}

/// Multi-layer deterministic fingerprints computed per control tick for steady-state, single-option
/// quiet, and event-driven cruise continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContinuationFingerprints {
    pub(crate) substantive: [u8; 32],
    pub(crate) single_option_quiet: Option<[u8; 32]>,
    pub(crate) cruise: Option<[u8; 32]>,
}

/// Snapshot of a committed discrete/structured decision held across steady-state continuation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CommittedDecision {
    pub(crate) directive_revision: u64,
    pub(crate) control_revision: u64,
    pub(crate) cerebellum_id: String,
    pub(crate) option_id: String,
    pub(crate) axis_choices: BTreeMap<String, String>,
    pub(crate) params: Map<String, Value>,
}

/// Outcome returned when checking whether the current perception tick can coast locally.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SteadyStateAction {
    /// World or decision context changed (or recheck/streak requires evaluation); invoke Cerebellum.
    EvaluateRemote,
    /// Already coasting and within the keepalive/recheck interval; skip remote call,
    /// `body.execute`, and trace-ring append.
    CoastSilent,
    /// Coast without remote inference and dispatch a local `body.execute` keepalive.
    /// When `record_entry_trace` is `true`, this is the entry tick into continuation and should
    /// emit one `SteadyStateContinued` trace record carrying `mode.entry_note()`.
    CoastWithKeepalive {
        step_sequence: Option<u64>,
        record_entry_trace: bool,
        mode: ContinuationMode,
        decision: CommittedDecision,
    },
}

/// Per-Body continuation tracker stored on `BodySession`.
#[derive(Debug, Default)]
pub(crate) struct SteadyStateTracker {
    last_substantive_fp: Option<[u8; 32]>,
    last_quiet_fp: Option<[u8; 32]>,
    last_cruise_fp: Option<[u8; 32]>,
    committed: Option<CommittedDecision>,
    substantive_streak: u32,
    quiet_streak: u32,
    cruise_streak: u32,
    coasting_mode: Option<ContinuationMode>,
    cruise_trace_emitted: bool,
    last_remote_eval_ms: i64,
    last_keepalive_ms: i64,
}

impl SteadyStateTracker {
    /// Clears all continuation memory so the next perception evaluates the Cerebellum freshly.
    pub(crate) fn reset(&mut self) {
        self.last_substantive_fp = None;
        self.last_quiet_fp = None;
        self.last_cruise_fp = None;
        self.committed = None;
        self.substantive_streak = 0;
        self.quiet_streak = 0;
        self.cruise_streak = 0;
        self.coasting_mode = None;
        self.cruise_trace_emitted = false;
        self.last_remote_eval_ms = 0;
        self.last_keepalive_ms = 0;
    }

    /// Evaluates whether the current tick is eligible for substantive steady-state, single-option
    /// quiet, or event-driven cruise continuation.
    ///
    /// Resets internal state immediately whenever revisions, active cerebellum, stall flag,
    /// escalation gate, option/axis validity, or active coasting invariants no longer match.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_continuation(
        &mut self,
        mode: ActionMode,
        directive_revision: u64,
        control_revision: u64,
        cerebellum_id: &str,
        fingerprints: ContinuationFingerprints,
        options: &[DiscreteOption],
        decision_axes: &[DecisionAxisSpec],
        active_execution: Option<&ActiveExecution>,
        has_pending_escalation: bool,
        now_ms: i64,
    ) -> SteadyStateAction {
        if !matches!(
            mode,
            ActionMode::DiscreteChoice | ActionMode::StructuredCommand
        ) {
            self.reset();
            return SteadyStateAction::EvaluateRemote;
        }
        if has_pending_escalation || active_execution.is_some_and(|exec| exec.stalled) {
            self.reset();
            return SteadyStateAction::EvaluateRemote;
        }
        let Some(ref committed) = self.committed else {
            return SteadyStateAction::EvaluateRemote;
        };
        if committed.directive_revision != directive_revision
            || committed.control_revision != control_revision
            || committed.cerebellum_id != cerebellum_id
            || !is_decision_still_valid(committed, options, decision_axes)
        {
            self.reset();
            return SteadyStateAction::EvaluateRemote;
        }

        // 1. Exact substantive steady state (stationary world & context).
        if self.substantive_streak >= STEADY_STATE_THRESHOLD
            && self.last_substantive_fp == Some(fingerprints.substantive)
        {
            return self.enter_or_keepalive(
                ContinuationMode::Substantive,
                committed.clone(),
                now_ms,
            );
        }

        // 2. Single-option quiet continuation (1 option, 0 topics, 0 cues, unchanged axis choices).
        if self.quiet_streak >= SINGLE_OPTION_QUIET_THRESHOLD
            && fingerprints.single_option_quiet.is_some()
            && self.last_quiet_fp == fingerprints.single_option_quiet
        {
            return self.enter_or_keepalive(
                ContinuationMode::SingleOptionQuiet,
                committed.clone(),
                now_ms,
            );
        }

        // 3. Event-driven smooth-cruise continuation (actively progressing execution, unchanged
        //    menu/topic/axis structure, 0 cues, 0 High/Urgent topics, 2000ms routine recheck).
        if self.cruise_streak >= CRUISE_STREAK_THRESHOLD
            && fingerprints.cruise.is_some()
            && self.last_cruise_fp == fingerprints.cruise
            && active_execution
                .is_some_and(|exec| !exec.stalled && exec.action_id == committed.option_id)
        {
            if now_ms.saturating_sub(self.last_remote_eval_ms) >= CRUISE_RECHECK_MS {
                // Trigger routine periodic recheck while retaining cruise_streak & trace flag so
                // an identical confirmation resumes smoothly without re-paying 2 warm-up ticks.
                return SteadyStateAction::EvaluateRemote;
            }
            if self.coasting_mode != Some(ContinuationMode::Cruise) {
                self.coasting_mode = Some(ContinuationMode::Cruise);
                if !self.cruise_trace_emitted {
                    self.cruise_trace_emitted = true;
                    self.last_keepalive_ms = now_ms;
                    return SteadyStateAction::CoastWithKeepalive {
                        step_sequence: None,
                        record_entry_trace: true,
                        mode: ContinuationMode::Cruise,
                        decision: committed.clone(),
                    };
                }
            }
            if now_ms.saturating_sub(self.last_keepalive_ms) >= STEADY_STATE_KEEPALIVE_MS {
                self.last_keepalive_ms = now_ms;
                return SteadyStateAction::CoastWithKeepalive {
                    step_sequence: None,
                    record_entry_trace: false,
                    mode: ContinuationMode::Cruise,
                    decision: committed.clone(),
                };
            }
            return SteadyStateAction::CoastSilent;
        }

        if self.coasting_mode.is_some() {
            self.reset();
        }
        SteadyStateAction::EvaluateRemote
    }

    fn enter_or_keepalive(
        &mut self,
        target_mode: ContinuationMode,
        decision: CommittedDecision,
        now_ms: i64,
    ) -> SteadyStateAction {
        if self.coasting_mode != Some(target_mode) {
            self.coasting_mode = Some(target_mode);
            self.last_keepalive_ms = now_ms;
            return SteadyStateAction::CoastWithKeepalive {
                step_sequence: None,
                record_entry_trace: true,
                mode: target_mode,
                decision,
            };
        }

        if now_ms.saturating_sub(self.last_keepalive_ms) >= STEADY_STATE_KEEPALIVE_MS {
            self.last_keepalive_ms = now_ms;
            return SteadyStateAction::CoastWithKeepalive {
                step_sequence: None,
                record_entry_trace: false,
                mode: target_mode,
                decision,
            };
        }

        SteadyStateAction::CoastSilent
    }

    /// Records a completed non-escalating discrete/structured step to advance or restart
    /// steady-state, single-option quiet, and cruise streaks.
    pub(crate) fn record_decision(
        &mut self,
        fingerprints: ContinuationFingerprints,
        decision: CommittedDecision,
        active_execution: Option<&ActiveExecution>,
        now_ms: i64,
    ) {
        let same_decision = self.committed.as_ref() == Some(&decision);
        let substantive_same =
            same_decision && self.last_substantive_fp == Some(fingerprints.substantive);
        let substantive_changed = self
            .last_substantive_fp
            .is_some_and(|prev| prev != fingerprints.substantive);

        if substantive_same {
            self.substantive_streak = self.substantive_streak.saturating_add(1);
        } else {
            self.substantive_streak = 1;
        }

        if let Some(qfp) = fingerprints.single_option_quiet {
            if same_decision && self.last_quiet_fp == Some(qfp) {
                self.quiet_streak = self.quiet_streak.saturating_add(1);
            } else {
                self.quiet_streak = 1;
            }
            self.last_quiet_fp = Some(qfp);
        } else {
            self.quiet_streak = 0;
            self.last_quiet_fp = None;
        }

        let cruise_matches_active = active_execution
            .is_some_and(|exec| !exec.stalled && exec.action_id == decision.option_id);
        if let Some(cfp) = fingerprints.cruise.filter(|_| cruise_matches_active) {
            if same_decision && self.last_cruise_fp == Some(cfp) {
                // Advance cruise streak only during active motion/progress (substantive state
                // changing) or on a confirmed periodic cruise recheck, so stationary sessions
                // still wake immediately on unexpected position disturbances.
                if substantive_changed || self.cruise_streak >= CRUISE_STREAK_THRESHOLD {
                    self.cruise_streak = self.cruise_streak.saturating_add(1);
                }
            } else {
                self.cruise_streak = 1;
                self.cruise_trace_emitted = false;
            }
            self.last_cruise_fp = Some(cfp);
        } else {
            self.cruise_streak = 0;
            self.last_cruise_fp = None;
            self.cruise_trace_emitted = false;
        }

        self.last_substantive_fp = Some(fingerprints.substantive);
        self.committed = Some(decision);
        self.last_remote_eval_ms = now_ms;
        self.last_keepalive_ms = now_ms;
        if !same_decision
            || self.coasting_mode != Some(ContinuationMode::Cruise)
            || self.cruise_streak < CRUISE_STREAK_THRESHOLD
        {
            self.coasting_mode = None;
        }
    }
}

fn is_decision_still_valid(
    decision: &CommittedDecision,
    options: &[DiscreteOption],
    decision_axes: &[DecisionAxisSpec],
) -> bool {
    if !options.iter().any(|opt| opt.id == decision.option_id) {
        return false;
    }
    decision.axis_choices.iter().all(|(axis_name, choice)| {
        decision_axes
            .iter()
            .find(|axis| axis.name == *axis_name)
            .is_some_and(|axis| axis.choices.contains_key(choice))
    })
}

/// Computes the multi-layer continuation fingerprints for a single control tick.
#[must_use]
pub(crate) fn compute_continuation_fingerprints(
    step_req: &CerebellumStepRequest,
    control_revision: u64,
    cerebellum_id: &str,
) -> ContinuationFingerprints {
    let substantive = compute_substantive_fingerprint(step_req, control_revision, cerebellum_id);
    let single_option_quiet =
        compute_single_option_quiet_fingerprint(step_req, control_revision, cerebellum_id);
    let cruise = compute_cruise_fingerprint(step_req, control_revision, cerebellum_id);
    ContinuationFingerprints {
        substantive,
        single_option_quiet,
        cruise,
    }
}

fn compute_single_option_quiet_fingerprint(
    step_req: &CerebellumStepRequest,
    control_revision: u64,
    cerebellum_id: &str,
) -> Option<[u8; 32]> {
    if step_req.action_request.options.len() != 1
        || !step_req.action_request.topics.is_empty()
        || !step_req.perception.cues.is_empty()
        || !step_req.perception.frames.is_empty()
        || !step_req.perception.tensors.is_empty()
        || step_req
            .perception
            .active_execution
            .as_ref()
            .is_some_and(|exec| exec.stalled)
    {
        return None;
    }

    let mut hasher = Sha256::new();
    hash_u64(&mut hasher, b"dir_rev", step_req.directive_revision);
    hash_u64(&mut hasher, b"ctrl_rev", control_revision);
    hash_str(&mut hasher, b"cereb", cerebellum_id);
    hash_str(&mut hasher, b"mode", step_req.action_request.mode.as_str());
    hash_str(
        &mut hasher,
        b"sole_opt",
        &step_req.action_request.options[0].id,
    );
    hash_decision_axis_structure(&mut hasher, &step_req.action_request.decision_axes);
    hash_u64(
        &mut hasher,
        b"esc_len",
        step_req.action_request.escalation_codes.len() as u64,
    );
    for code in &step_req.action_request.escalation_codes {
        hash_str(&mut hasher, b"esc", code);
    }
    Some(hasher.finalize().into())
}

fn compute_cruise_fingerprint(
    step_req: &CerebellumStepRequest,
    control_revision: u64,
    cerebellum_id: &str,
) -> Option<[u8; 32]> {
    let exec = step_req
        .perception
        .active_execution
        .as_ref()
        .filter(|exec| !exec.stalled)?;
    if !step_req.perception.cues.is_empty()
        || !step_req.perception.frames.is_empty()
        || !step_req.perception.tensors.is_empty()
        || step_req.action_request.topics.values().any(|topic| {
            matches!(
                topic.urgency,
                EscalationUrgency::High | EscalationUrgency::Urgent
            )
        })
    {
        return None;
    }

    let mut hasher = Sha256::new();
    hash_u64(&mut hasher, b"dir_rev", step_req.directive_revision);
    hash_u64(&mut hasher, b"ctrl_rev", control_revision);
    hash_str(&mut hasher, b"cereb", cerebellum_id);
    hash_str(&mut hasher, b"mode", step_req.action_request.mode.as_str());
    hash_str(&mut hasher, b"exec_id", &exec.action_id);
    hasher.update([u8::from(exec.interruptible)]);

    let mut opt_keys: Vec<(&str, bool, bool)> = step_req
        .action_request
        .options
        .iter()
        .map(|opt| (opt.id.as_str(), opt.interruptible, opt.preempt_hysteresis))
        .collect();
    opt_keys.sort_unstable();
    hash_u64(&mut hasher, b"opts_len", opt_keys.len() as u64);
    for (id, interruptible, preempt_hysteresis) in opt_keys {
        hash_str(&mut hasher, b"opt_id", id);
        hasher.update([u8::from(interruptible), u8::from(preempt_hysteresis)]);
    }

    hash_u64(
        &mut hasher,
        b"topics_len",
        step_req.action_request.topics.len() as u64,
    );
    for (code, topic) in &step_req.action_request.topics {
        hash_str(&mut hasher, b"topic_k", code);
        hash_str(&mut hasher, b"topic_urg", topic.urgency.as_str());
        hasher.update([u8::from(topic.halt_cerebellum)]);
    }

    hash_decision_axis_structure(&mut hasher, &step_req.action_request.decision_axes);
    hash_u64(
        &mut hasher,
        b"esc_len",
        step_req.action_request.escalation_codes.len() as u64,
    );
    for code in &step_req.action_request.escalation_codes {
        hash_str(&mut hasher, b"esc", code);
    }
    Some(hasher.finalize().into())
}

fn hash_decision_axis_structure(hasher: &mut Sha256, decision_axes: &[DecisionAxisSpec]) {
    hash_u64(hasher, b"axes_len", decision_axes.len() as u64);
    for axis in decision_axes {
        hash_str(hasher, b"axis_name", &axis.name);
        hash_u64(hasher, b"axis_choices", axis.choices.len() as u64);
        for choice_id in axis.choices.keys() {
            hash_str(hasher, b"ac_k", choice_id);
        }
    }
}

/// Computes a deterministic SHA-256 fingerprint over all semantically substantive inputs of a
/// Cerebellum decision tick while excluding purely volatile clocks, ages, and sub-0.1 micro-jitter.
#[must_use]
pub(crate) fn compute_substantive_fingerprint(
    step_req: &CerebellumStepRequest,
    control_revision: u64,
    cerebellum_id: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();

    hash_u64(&mut hasher, b"dir_rev", step_req.directive_revision);
    hash_u64(&mut hasher, b"ctrl_rev", control_revision);
    hash_str(&mut hasher, b"cereb", cerebellum_id);
    hash_str(&mut hasher, b"mode", step_req.action_request.mode.as_str());

    if let Some(ref guidance) = step_req.body_guidance {
        hash_str(&mut hasher, b"guidance", guidance);
    }

    hash_str(&mut hasher, b"intent", &step_req.directive.intent);
    hash_u64(
        &mut hasher,
        b"rules_len",
        step_req.directive.rules.len() as u64,
    );
    for rule in &step_req.directive.rules {
        hash_str(&mut hasher, b"rule", rule);
    }
    hash_exact_json(
        &mut hasher,
        &Value::Object(step_req.directive.params.clone()),
    );

    let normalized_summary = normalize_volatile_clock_tokens(&step_req.perception.summary_text);
    hash_str(&mut hasher, b"summary", &normalized_summary);

    hasher.update(b"\0state:");
    hash_normalized_state_json(&mut hasher, &step_req.perception.state);

    hash_u64(
        &mut hasher,
        b"tensors_len",
        step_req.perception.tensors.len() as u64,
    );
    for tensor in &step_req.perception.tensors {
        hash_str(&mut hasher, b"t_name", &tensor.name);
        hash_u64(&mut hasher, b"t_shape_len", tensor.shape.len() as u64);
        for dim in &tensor.shape {
            hasher.update((*dim as u64).to_le_bytes());
        }
        hash_u64(&mut hasher, b"t_vals_len", tensor.values.len() as u64);
        for &val in &tensor.values {
            hasher.update(quantize_f64(f64::from(val), 100.0, 0.005).to_le_bytes());
        }
    }

    hash_u64(
        &mut hasher,
        b"frames_len",
        step_req.perception.frames.len() as u64,
    );
    for frame in &step_req.perception.frames {
        hash_str(&mut hasher, b"f_stream", &frame.stream_id);
        hash_str(&mut hasher, b"f_mime", &frame.mime);
        hash_u64(&mut hasher, b"f_w", u64::from(frame.width.unwrap_or(0)));
        hash_u64(&mut hasher, b"f_h", u64::from(frame.height.unwrap_or(0)));
        hash_u64(&mut hasher, b"f_len", frame.data_base64.len() as u64);
        let bytes_hash = Sha256::digest(frame.data_base64.as_bytes());
        hasher.update(bytes_hash);
    }

    hash_u64(
        &mut hasher,
        b"cues_len",
        step_req.perception.cues.len() as u64,
    );
    for cue in &step_req.perception.cues {
        hash_str(&mut hasher, b"cue_src", &cue.source);
        hash_str(&mut hasher, b"cue_txt", &cue.text);
    }

    match &step_req.perception.active_execution {
        None => hasher.update(b"\0exec:none"),
        Some(exec) => {
            hash_str(&mut hasher, b"exec_id", &exec.action_id);
            hasher.update([u8::from(exec.interruptible), u8::from(exec.stalled)]);
        }
    }

    hash_action_request(&mut hasher, &step_req.action_request);

    hasher.finalize().into()
}

fn hash_action_request(hasher: &mut Sha256, req: &crate::contract::CerebellumActionRequest) {
    hash_u64(hasher, b"opts_len", req.options.len() as u64);
    for opt in &req.options {
        hash_str(hasher, b"opt_id", &opt.id);
        let normalized_label = normalize_volatile_clock_tokens(&opt.label);
        hash_str(hasher, b"opt_lbl", &normalized_label);
        if let Some(ref target_ref) = opt.target_ref {
            hash_str(hasher, b"opt_ref", target_ref);
        }
        hasher.update([
            u8::from(opt.interruptible),
            u8::from(opt.preempt_hysteresis),
        ]);
        hash_u64(hasher, b"opt_tags", opt.tags.len() as u64);
        for tag in &opt.tags {
            hash_str(hasher, b"tag", tag);
        }
        if let Some(est_ms) = opt.estimated_duration_ms {
            hash_u64(hasher, b"opt_est", est_ms);
        }
    }

    hash_u64(hasher, b"axes_len", req.decision_axes.len() as u64);
    for axis in &req.decision_axes {
        hash_str(hasher, b"axis_name", &axis.name);
        hash_u64(hasher, b"axis_choices", axis.choices.len() as u64);
        for (choice_id, choice_desc) in &axis.choices {
            hash_str(hasher, b"ac_k", choice_id);
            hash_str(hasher, b"ac_v", choice_desc);
        }
    }

    hash_u64(hasher, b"topics_len", req.topics.len() as u64);
    for (code, topic) in &req.topics {
        hash_str(hasher, b"topic_k", code);
        hash_str(hasher, b"topic_sum", &topic.summary);
        hash_str(hasher, b"topic_urg", topic.urgency.as_str());
        hasher.update([u8::from(topic.halt_cerebellum)]);
    }

    hash_u64(hasher, b"esc_len", req.escalation_codes.len() as u64);
    for code in &req.escalation_codes {
        hash_str(hasher, b"esc", code);
    }
}

fn hash_u64(hasher: &mut Sha256, tag: &[u8], val: u64) {
    hasher.update(b"\0");
    hasher.update(tag);
    hasher.update(b":");
    hasher.update(val.to_le_bytes());
}

fn hash_str(hasher: &mut Sha256, tag: &[u8], val: &str) {
    hasher.update(b"\0");
    hasher.update(tag);
    hasher.update(b":");
    hasher.update((val.len() as u64).to_le_bytes());
    hasher.update(val.as_bytes());
}

fn is_volatile_state_key(key: &str) -> bool {
    matches!(
        key,
        "revision"
            | "timestamp_ms"
            | "updated_at_ms"
            | "age_ms"
            | "elapsed_ms"
            | "time_of_day"
            | "steady_view_ms"
            | "look_angles_radians"
            | "despawn_eta_s"
            | "directive_ttl_remaining_s"
    ) || key.ends_with("_age_ms")
        || key.ends_with("_timestamp_ms")
        || key.ends_with("_eta_s")
        || key.ends_with("_remaining_s")
}

#[allow(clippy::cast_possible_truncation)]
fn quantize_f64(value: f64, scale: f64, zero_deadband: f64) -> i64 {
    const SAFE_MAX: f64 = 9_007_199_254_740_991.0; // 2^53 - 1 exact f64 integer range
    if !value.is_finite() || value.abs() < zero_deadband {
        return 0;
    }
    (value * scale).round().clamp(-SAFE_MAX, SAFE_MAX) as i64
}

fn hash_normalized_state_json(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Null => hasher.update([0]),
        Value::Bool(b) => hasher.update([1, u8::from(*b)]),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                hasher.update([2]);
                hasher.update(i.to_le_bytes());
            } else if let Some(u) = num.as_u64() {
                hasher.update([3]);
                hasher.update(u.to_le_bytes());
            } else if let Some(f) = num.as_f64() {
                // Quantize floats to 0.1 with a 0.085 near-zero deadband so physics/gravity dust
                // never busts steady state while any >= 0.1 substantive shift wakes immediately.
                hasher.update([4]);
                hasher.update(quantize_f64(f, 10.0, 0.085).to_le_bytes());
            }
        }
        Value::String(s) => {
            hasher.update([5]);
            hasher.update((s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
        }
        Value::Array(items) => {
            hasher.update([6]);
            hasher.update((items.len() as u64).to_le_bytes());
            for item in items {
                hash_normalized_state_json(hasher, item);
            }
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map
                .iter()
                .filter(|(k, _)| !is_volatile_state_key(k))
                .collect();
            entries.sort_by_key(|(a, _)| *a);
            hasher.update([7]);
            hasher.update((entries.len() as u64).to_le_bytes());
            for (k, v) in entries {
                hasher.update((k.len() as u64).to_le_bytes());
                hasher.update(k.as_bytes());
                hash_normalized_state_json(hasher, v);
            }
        }
    }
}

fn hash_exact_json(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Null => hasher.update([0]),
        Value::Bool(b) => hasher.update([1, u8::from(*b)]),
        Value::Number(num) => {
            hasher.update([2]);
            let s = num.to_string();
            hasher.update((s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
        }
        Value::String(s) => {
            hasher.update([3]);
            hasher.update((s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
        }
        Value::Array(items) => {
            hasher.update([4]);
            hasher.update((items.len() as u64).to_le_bytes());
            for item in items {
                hash_exact_json(hasher, item);
            }
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            hasher.update([5]);
            hasher.update((entries.len() as u64).to_le_bytes());
            for (k, v) in entries {
                hasher.update((k.len() as u64).to_le_bytes());
                hasher.update(k.as_bytes());
                hash_exact_json(hasher, v);
            }
        }
    }
}

/// Collapses purely monotonic tick/duration/countdown substrings (`(t=12340)` -> `(t=*)`,
/// `for 12.5s` -> `for *s`, `~297s` -> `~*s`) for steady-state comparison without altering the
/// prompt sent to the Cerebellum.
fn normalize_volatile_clock_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        // Match `(t=<digits>)`
        if bytes[i..].starts_with(b"(t=") {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 3 && j < bytes.len() && bytes[j] == b')' {
                out.push_str("(t=*)");
                i = j + 1;
                continue;
            }
        }

        // Match `~<digits>s` countdown tokens bounded by non-alphanumeric after `s`
        if bytes[i] == b'~' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1
                && j < bytes.len()
                && bytes[j] == b's'
                && (j + 1 == bytes.len() || !bytes[j + 1].is_ascii_alphanumeric())
            {
                out.push_str("~*s");
                i = j + 1;
                continue;
            }
        }

        // Match `for <digits>[.<digits>]s` bounded by non-alphanumeric characters
        let prev_is_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if prev_is_boundary && bytes[i..].starts_with(b"for ") {
            let mut j = i + 4;
            let num_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > num_start {
                if j < bytes.len() && bytes[j] == b'.' {
                    let frac_start = j + 1;
                    let mut k = frac_start;
                    while k < bytes.len() && bytes[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > frac_start {
                        j = k;
                    }
                }
                if j < bytes.len()
                    && bytes[j] == b's'
                    && (j + 1 == bytes.len() || !bytes[j + 1].is_ascii_alphanumeric())
                {
                    out.push_str("for *s");
                    i = j + 1;
                    continue;
                }
            }
        }

        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}
