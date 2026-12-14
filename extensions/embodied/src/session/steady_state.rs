// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-agnostic steady-state decision continuation ("coasting"):
//!
//! When a Body emits `STEADY_STATE_THRESHOLD` (`8`) consecutive perception frames whose
//! normalized substantive decision context (directive, state, options, decision axes, topics,
//! cues, active execution status, tensors, and vision frames — stripped of purely volatile
//! clock/age/micro-jitter telemetry) produces the exact same discrete/structured decision with
//! zero pending escalations or stalls, the session continues holding that committed decision
//! without invoking the remote Cerebellum (`0 ms`, `0` tokens).
//!
//! While coasting:
//! - Periodic local `body.execute` keepalives (`STEADY_STATE_KEEPALIVE_MS`) keep any Body's
//!   System-0 deadman watchdog satisfied while preserving instant safety fail-stop on real
//!   transport or daemon outages.
//! - Any substantive change (or stall, revision change, missing option/axis, non-accepted
//!   keepalive ack, or state transition) resets the tracker and wakes the remote Cerebellum
//!   immediately on that tick.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use crate::contract::{
    ActionMode, ActiveExecution, CerebellumStepRequest, DecisionAxisSpec, DiscreteOption,
};

/// Consecutive unchanged ticks with identical decision required before entering steady-state
/// continuation.
pub(crate) const STEADY_STATE_THRESHOLD: u32 = 8;

/// Interval between lightweight local `body.execute` keepalives while coasting so Body-side
/// System-0 deadman watchdogs stay alive without spamming transport or trace rings.
pub(crate) const STEADY_STATE_KEEPALIVE_MS: i64 = 5_000;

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

/// Outcome returned when checking whether the current perception tick can coast in steady state.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SteadyStateAction {
    /// World or decision context changed (or streak below threshold); invoke Cerebellum normally.
    EvaluateRemote,
    /// Already coasting and within the keepalive interval; skip remote call, `body.execute`, and
    /// trace-ring append.
    CoastSilent,
    /// Coast without remote inference and dispatch a local `body.execute` keepalive.
    /// When `record_entry_trace` is `true`, this is the entry tick into steady-state continuation
    /// and should emit one `SteadyStateContinued` trace record.
    CoastWithKeepalive {
        step_sequence: Option<u64>,
        record_entry_trace: bool,
        decision: CommittedDecision,
    },
}

/// Per-Body steady-state continuation tracker stored on `BodySession`.
#[derive(Debug, Default)]
pub(crate) struct SteadyStateTracker {
    last_fingerprint: Option<[u8; 32]>,
    committed: Option<CommittedDecision>,
    unchanged_streak: u32,
    coasting: bool,
    last_keepalive_ms: i64,
}

impl SteadyStateTracker {
    /// Clears all steady-state memory so the next perception evaluates the Cerebellum freshly.
    pub(crate) fn reset(&mut self) {
        self.last_fingerprint = None;
        self.committed = None;
        self.unchanged_streak = 0;
        self.coasting = false;
        self.last_keepalive_ms = 0;
    }

    /// Evaluates whether the current tick is eligible for steady-state continuation.
    ///
    /// Resets internal state immediately whenever the fingerprint, revisions, active cerebellum,
    /// stall flag, escalation gate, or option/axis validity no longer match.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_continuation(
        &mut self,
        mode: ActionMode,
        directive_revision: u64,
        control_revision: u64,
        cerebellum_id: &str,
        fingerprint: [u8; 32],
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
        if self.unchanged_streak < STEADY_STATE_THRESHOLD {
            return SteadyStateAction::EvaluateRemote;
        }
        let Some(ref committed) = self.committed else {
            self.reset();
            return SteadyStateAction::EvaluateRemote;
        };
        if self.last_fingerprint != Some(fingerprint)
            || committed.directive_revision != directive_revision
            || committed.control_revision != control_revision
            || committed.cerebellum_id != cerebellum_id
            || !is_decision_still_valid(committed, options, decision_axes)
        {
            self.reset();
            return SteadyStateAction::EvaluateRemote;
        }

        if !self.coasting {
            self.coasting = true;
            self.last_keepalive_ms = now_ms;
            return SteadyStateAction::CoastWithKeepalive {
                step_sequence: None,
                record_entry_trace: true,
                decision: committed.clone(),
            };
        }

        if now_ms.saturating_sub(self.last_keepalive_ms) >= STEADY_STATE_KEEPALIVE_MS {
            self.last_keepalive_ms = now_ms;
            return SteadyStateAction::CoastWithKeepalive {
                step_sequence: None,
                record_entry_trace: false,
                decision: committed.clone(),
            };
        }

        SteadyStateAction::CoastSilent
    }

    /// Records a completed non-escalating discrete/structured step to advance or restart the
    /// steady-state streak.
    pub(crate) fn record_decision(&mut self, fingerprint: [u8; 32], decision: CommittedDecision) {
        if self.last_fingerprint == Some(fingerprint) && self.committed.as_ref() == Some(&decision)
        {
            self.unchanged_streak = self.unchanged_streak.saturating_add(1);
        } else {
            self.last_fingerprint = Some(fingerprint);
            self.committed = Some(decision);
            self.unchanged_streak = 1;
            self.coasting = false;
            self.last_keepalive_ms = 0;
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
        hash_str(hasher, b"opt_lbl", &opt.label);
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
    ) || key.ends_with("_age_ms")
        || key.ends_with("_timestamp_ms")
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

/// Collapses purely monotonic tick/duration substrings (`(t=12340)` -> `(t=*)`, `for 12.5s` ->
/// `for *s`) inside `summary_text` for steady-state comparison without altering the prompt sent
/// to the Cerebellum.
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
