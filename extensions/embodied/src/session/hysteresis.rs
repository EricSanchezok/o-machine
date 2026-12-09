// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-neutral action commitment and switching hysteresis (`HysteresisEvaluator`) preventing
//! discrete action thrashing without hardcoding genre or robot categories.

use crate::contract::{
    ActiveExecution, CerebellumConfidence, DiscreteOption, HysteresisDecisionKind, HysteresisHint,
};

/// Effective hysteresis parameters resolved from runtime config, Body hint, and operator override.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HysteresisPolicy {
    /// Minimum probability margin `(p_new - p_current)` required to switch during `min_commit_ms` (`0.0` disables).
    pub(crate) switch_margin: f32,
    /// Minimum commit window in milliseconds (`0` disables).
    pub(crate) min_commit_ms: u64,
}

impl HysteresisPolicy {
    /// Resolves effective policy with precedence: operator override > Body handshake hint > runtime default.
    #[must_use]
    pub(crate) fn resolve(
        default_switch_margin: f32,
        default_min_commit_ms: u64,
        body_hint: Option<HysteresisHint>,
        operator_override: Option<HysteresisHint>,
    ) -> Self {
        let switch_margin = operator_override
            .and_then(|h| h.switch_margin)
            .or_else(|| body_hint.and_then(|h| h.switch_margin))
            .unwrap_or(default_switch_margin)
            .clamp(0.0, 1.0);
        let min_commit_ms = operator_override
            .and_then(|h| h.min_commit_ms)
            .or_else(|| body_hint.and_then(|h| h.min_commit_ms))
            .unwrap_or(default_min_commit_ms);
        Self {
            switch_margin,
            min_commit_ms,
        }
    }
}

/// Evaluates whether `selected_option_id` should execute now, preempt via Body-declared
/// `preempt_hysteresis`, or hold the currently executing action.
#[must_use]
pub(crate) fn evaluate_discrete_hysteresis(
    selected_option_id: &str,
    active_execution: Option<&ActiveExecution>,
    options: &[DiscreteOption],
    confidence: &CerebellumConfidence,
    policy: HysteresisPolicy,
) -> HysteresisDecisionKind {
    let Some(active) = active_execution else {
        return HysteresisDecisionKind::Executed;
    };

    if active.action_id == selected_option_id {
        return HysteresisDecisionKind::Executed;
    }

    let preempt = options
        .iter()
        .find(|o| o.id == selected_option_id)
        .is_some_and(|o| o.preempt_hysteresis);

    if preempt {
        return HysteresisDecisionKind::Preempted;
    }

    if !active.interruptible {
        return HysteresisDecisionKind::HeldByNonInterruptible;
    }

    if policy.min_commit_ms > 0 && active.elapsed_ms < policy.min_commit_ms {
        if policy.switch_margin <= 0.0 {
            return HysteresisDecisionKind::Executed;
        }
        let p_new = confidence
            .distribution
            .get(selected_option_id)
            .copied()
            .or(confidence.top1_probability);
        let p_cur = confidence
            .distribution
            .get(&active.action_id)
            .copied()
            .unwrap_or(0.0);

        match p_new {
            Some(new_prob) if (new_prob - p_cur) >= policy.switch_margin => {
                return HysteresisDecisionKind::Executed;
            }
            _ => return HysteresisDecisionKind::HeldByCommitWindow,
        }
    }

    HysteresisDecisionKind::Executed
}
