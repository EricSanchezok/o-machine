// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-gate configurable [`EscalationGate`] waking the bound specialist `Bot` via idempotent
//! `bot.talk` using open `{ code, urgency, halt_cerebellum }` tuples without hardcoded domain enums.

use std::collections::BTreeMap;

use crate::contract::{
    ActiveExecution, BodyEvent, CerebellumConfidence, CerebellumEscalation, EscalationUrgency,
    MediaFrameRef,
};

/// Effective configuration knobs for [`EscalationGate`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct EscalationGateConfig {
    /// Consecutive ticks required to confirm non-urgent Cerebellum escalations / Gate-2 uncertainty.
    pub(crate) confirm_ticks: u32,
    /// Minimum cooldown seconds between repeated non-urgent escalations for the same `code`.
    pub(crate) cooldown_secs: u64,
    /// Gate-2 top-1 probability floor (`0.0` disables).
    pub(crate) min_confidence: f32,
    /// Gate-2 normalized Shannon entropy ceiling (`1.0` disables).
    pub(crate) max_entropy: f32,
}

/// Output produced when one of the three escalation gates fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EscalationDecision {
    /// Open domain escalation reason code.
    pub(crate) code: String,
    /// Urgency mapped 1:1 to O-Machine `bot.talk` `Priority`.
    pub(crate) urgency: EscalationUrgency,
    /// Whether the Cerebellum loop should halt while waiting for Brain instructions.
    pub(crate) halt_cerebellum: bool,
    /// Human/Brain-readable explanation.
    pub(crate) reason: String,
    /// Optional `frame_id` attached by a Body hard event for `/v1/blobs` upload.
    pub(crate) frame_id: Option<String>,
    /// Optional inline [`MediaFrameRef`] attached by a Body hard event (e.g. over `stdio`).
    pub(crate) frame: Option<MediaFrameRef>,
}

/// Stateful per-Body three-gate escalation evaluator with consecutive confirmation and cooldown.
#[derive(Debug, Default)]
pub(crate) struct EscalationGate {
    pending_code: Option<String>,
    pending_code_ticks: u32,
    uncertain_ticks: u32,
    last_emitted_ms: BTreeMap<String, i64>,
}

impl EscalationGate {
    /// Clears consecutive confirmation counters (called on `stop`).
    pub(crate) fn reset_debounce(&mut self) {
        self.pending_code = None;
        self.pending_code_ticks = 0;
        self.uncertain_ticks = 0;
    }

    /// Clears debounce counters AND per-code cooldown timestamps when starting a brand-new
    /// directive or detaching, so rapid back-to-back subtasks (e.g. consecutive `subtask_succeeded`
    /// alerts across distinct `directive_revision`s) are never suppressed by an older directive's
    /// cooldown window.
    pub(crate) fn reset_for_new_directive(&mut self) {
        self.reset_debounce();
        self.last_emitted_ms.clear();
    }

    /// Returns `true` when either Gate 1 or Gate 2 has a multi-tick confirmation in progress.
    #[inline]
    #[must_use]
    pub(crate) const fn has_pending(&self) -> bool {
        self.pending_code_ticks > 0 || self.uncertain_ticks > 0
    }

    /// Evaluates Gate 1 (explicit Cerebellum escalation) and Gate 2 (confidence / entropy / stalled).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn evaluate_cerebellum_step(
        &mut self,
        escalation: &CerebellumEscalation,
        confidence: &CerebellumConfidence,
        active_execution: Option<&ActiveExecution>,
        stop_probability: Option<f32>,
        cfg: EscalationGateConfig,
        now_ms: i64,
    ) -> Option<EscalationDecision> {
        let confirm_ticks = cfg.confirm_ticks.max(1);

        // Gate 1: Explicit Cerebellum escalation code.
        if let Some(raw_code) = escalation
            .code
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            self.uncertain_ticks = 0;
            if escalation.urgency == EscalationUrgency::Urgent {
                self.pending_code = None;
                self.pending_code_ticks = 0;
                self.last_emitted_ms.insert(raw_code.to_owned(), now_ms);
                return Some(EscalationDecision {
                    code: raw_code.to_owned(),
                    urgency: EscalationUrgency::Urgent,
                    halt_cerebellum: true,
                    reason: escalation
                        .reason
                        .clone()
                        .unwrap_or_else(|| format!("urgent cerebellum escalation '{raw_code}'")),
                    frame_id: None,
                    frame: None,
                });
            }

            if self.pending_code.as_deref() == Some(raw_code) {
                self.pending_code_ticks = self.pending_code_ticks.saturating_add(1);
            } else {
                self.pending_code = Some(raw_code.to_owned());
                self.pending_code_ticks = 1;
            }

            if self.pending_code_ticks >= confirm_ticks
                && self.cooldown_elapsed(raw_code, cfg.cooldown_secs, now_ms)
            {
                self.pending_code = None;
                self.pending_code_ticks = 0;
                self.last_emitted_ms.insert(raw_code.to_owned(), now_ms);
                return Some(EscalationDecision {
                    code: raw_code.to_owned(),
                    urgency: escalation.urgency,
                    halt_cerebellum: escalation.halt_cerebellum,
                    reason: escalation
                        .reason
                        .clone()
                        .unwrap_or_else(|| format!("cerebellum escalated '{raw_code}'")),
                    frame_id: None,
                    frame: None,
                });
            }
            return None;
        }

        // No explicit Gate-1 code on this tick; clear Gate-1 debounce state.
        self.pending_code = None;
        self.pending_code_ticks = 0;

        // Check optional ActionChunk `stop_probability` high completion signal.
        if let Some(stop_p) = stop_probability
            && stop_p >= 0.85
        {
            let code = "subtask_stop_signaled";
            if self.cooldown_elapsed(code, cfg.cooldown_secs, now_ms) {
                self.last_emitted_ms.insert(code.to_owned(), now_ms);
                return Some(EscalationDecision {
                    code: code.to_owned(),
                    urgency: EscalationUrgency::Normal,
                    halt_cerebellum: true,
                    reason: format!("cerebellum reported stop_probability={stop_p:.2}"),
                    frame_id: None,
                    frame: None,
                });
            }
        }

        // Gate 2: Low confidence, high normalized entropy, or Body-reported execution stall.
        let low_conf = cfg.min_confidence > 0.0
            && confidence
                .top1_probability
                .is_some_and(|p| p < cfg.min_confidence);
        let high_entropy = cfg.max_entropy < 1.0
            && confidence
                .normalized_entropy
                .is_some_and(|h| h > cfg.max_entropy);
        let stalled = active_execution.is_some_and(|a| a.stalled);

        if low_conf || high_entropy || stalled {
            self.uncertain_ticks = self.uncertain_ticks.saturating_add(1);
            if self.uncertain_ticks >= confirm_ticks
                && self.cooldown_elapsed("uncertain_or_stuck", cfg.cooldown_secs, now_ms)
            {
                self.uncertain_ticks = 0;
                self.last_emitted_ms
                    .insert("uncertain_or_stuck".to_owned(), now_ms);
                let mut reasons = Vec::new();
                if low_conf && let Some(p) = confidence.top1_probability {
                    reasons.push(format!(
                        "top1_probability={p:.2} < {:.2}",
                        cfg.min_confidence
                    ));
                }
                if high_entropy && let Some(h) = confidence.normalized_entropy {
                    reasons.push(format!(
                        "normalized_entropy={h:.2} > {:.2}",
                        cfg.max_entropy
                    ));
                }
                if stalled && let Some(active) = active_execution {
                    reasons.push(format!(
                        "active_execution '{}' stalled after {}ms",
                        active.action_id, active.elapsed_ms
                    ));
                }
                return Some(EscalationDecision {
                    code: "uncertain_or_stuck".to_owned(),
                    urgency: EscalationUrgency::High,
                    halt_cerebellum: true,
                    reason: reasons.join("; "),
                    frame_id: None,
                    frame: None,
                });
            }
        } else {
            self.uncertain_ticks = 0;
        }

        None
    }

    /// Evaluates Gate 3 (direct Body asynchronous hard events).
    pub(crate) fn evaluate_body_event(
        &mut self,
        event: &BodyEvent,
        cooldown_secs: u64,
        now_ms: i64,
    ) -> Option<EscalationDecision> {
        match event {
            BodyEvent::Emergency {
                code,
                summary,
                frame_id,
                frame,
            } => {
                self.last_emitted_ms.insert(code.clone(), now_ms);
                Some(EscalationDecision {
                    code: code.clone(),
                    urgency: EscalationUrgency::Urgent,
                    halt_cerebellum: true,
                    reason: summary.clone(),
                    frame_id: frame_id.clone(),
                    frame: frame.clone(),
                })
            }
            BodyEvent::Alert {
                code,
                urgency,
                halt_cerebellum,
                cooldown_secs: alert_cooldown_secs,
                summary,
                frame_id,
                frame,
            } => {
                let effective_cooldown =
                    alert_cooldown_secs.map_or(cooldown_secs, |s| s.min(3_600));
                if *urgency != EscalationUrgency::Urgent
                    && !self.cooldown_elapsed(code, effective_cooldown, now_ms)
                {
                    return None;
                }
                self.last_emitted_ms.insert(code.clone(), now_ms);
                Some(EscalationDecision {
                    code: code.clone(),
                    urgency: *urgency,
                    halt_cerebellum: *halt_cerebellum || *urgency == EscalationUrgency::Urgent,
                    reason: summary.clone(),
                    frame_id: frame_id.clone(),
                    frame: frame.clone(),
                })
            }
            BodyEvent::ExecutionStuck {
                action_id,
                elapsed_ms,
            } => {
                let code = "execution_stuck";
                if !self.cooldown_elapsed(code, cooldown_secs, now_ms) {
                    return None;
                }
                self.last_emitted_ms.insert(code.to_owned(), now_ms);
                Some(EscalationDecision {
                    code: code.to_owned(),
                    urgency: EscalationUrgency::High,
                    halt_cerebellum: false,
                    reason: format!("body reported action '{action_id}' stuck for {elapsed_ms}ms"),
                    frame_id: None,
                    frame: None,
                })
            }
            BodyEvent::Dialogue { .. }
            | BodyEvent::HumanTakeover { .. }
            | BodyEvent::SafetyLockChanged { .. } => None,
        }
    }

    fn cooldown_elapsed(&self, code: &str, cooldown_secs: u64, now_ms: i64) -> bool {
        if cooldown_secs == 0 {
            return true;
        }
        let Some(&last_ms) = self.last_emitted_ms.get(code) else {
            return true;
        };
        let window_ms = i64::try_from(cooldown_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        now_ms.saturating_sub(last_ms) >= window_ms
    }
}
