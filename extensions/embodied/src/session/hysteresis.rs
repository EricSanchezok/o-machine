// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-neutral action commitment and switching hysteresis (`HysteresisEvaluator`) preventing
//! discrete action thrashing without hardcoding genre or robot categories.

use std::collections::BTreeMap;

use crate::contract::{
    ActiveExecution, CerebellumConfidence, DecisionAxisSpec, DiscreteOption,
    HysteresisDecisionKind, HysteresisHint,
};

/// Last committed choice for one auxiliary `decision_axis`, used for declarative per-axis hysteresis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommittedAxisValue {
    pub(crate) value: String,
    pub(crate) committed_at_ms: i64,
}

/// Applies Body-declared per-axis `min_hold_ms` and `switch_margin` hysteresis across
/// `decision_axes`.
///
/// - When `preempted` is `true` (urgent primary option bypass), all newly selected axis choices
///   take effect immediately.
/// - When a previously committed value is no longer present in `axis.choices`, the new valid
///   selection takes effect immediately.
/// - Inside `min_hold_ms`, switching requires `(p_new - p_current) >= switch_margin` (when
///   `switch_margin` is configured > 0); otherwise the committed choice is held cleanly.
#[must_use]
pub(crate) fn evaluate_axis_hysteresis(
    axes: &[DecisionAxisSpec],
    selected: &BTreeMap<String, String>,
    probabilities: &BTreeMap<String, BTreeMap<String, f32>>,
    commits: &BTreeMap<String, CommittedAxisValue>,
    preempted: bool,
    now_ms: i64,
) -> (
    BTreeMap<String, String>,
    BTreeMap<String, CommittedAxisValue>,
) {
    let mut effective = BTreeMap::new();
    let mut next_commits = BTreeMap::new();

    for axis in axes {
        let Some(chosen) = selected.get(&axis.name) else {
            if let Some(prev) = commits.get(&axis.name)
                && axis.choices.contains_key(&prev.value)
            {
                next_commits.insert(axis.name.clone(), prev.clone());
            }
            continue;
        };
        if !axis.choices.contains_key(chosen) {
            continue;
        }

        let min_hold_ms = axis.min_hold_ms.unwrap_or(0);
        let switch_margin = axis
            .switch_margin
            .filter(|m| m.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);

        let held_value = if !preempted
            && min_hold_ms > 0
            && let Some(prev) = commits.get(&axis.name)
            && prev.value != *chosen
            && axis.choices.contains_key(&prev.value)
        {
            let elapsed_ms =
                u64::try_from(now_ms.saturating_sub(prev.committed_at_ms)).unwrap_or(0);
            if elapsed_ms < min_hold_ms {
                let allow_early_switch = if switch_margin > 0.0 {
                    probabilities.get(&axis.name).is_some_and(|dist| {
                        let p_new = dist.get(chosen).copied();
                        let p_cur = dist.get(&prev.value).copied().unwrap_or(0.0);
                        p_new.is_some_and(|new_p| (new_p - p_cur) >= switch_margin)
                    })
                } else {
                    false
                };
                if allow_early_switch { None } else { Some(prev) }
            } else {
                None
            }
        } else {
            None
        };

        if let Some(prev) = held_value {
            effective.insert(axis.name.clone(), prev.value.clone());
            next_commits.insert(axis.name.clone(), prev.clone());
        } else {
            let committed_at_ms = commits
                .get(&axis.name)
                .filter(|prev| prev.value == *chosen)
                .map_or(now_ms, |prev| prev.committed_at_ms);
            effective.insert(axis.name.clone(), chosen.clone());
            next_commits.insert(
                axis.name.clone(),
                CommittedAxisValue {
                    value: chosen.clone(),
                    committed_at_ms,
                },
            );
        }
    }

    (effective, next_commits)
}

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
