// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground activity is shared across surfaces. Keep only local trigger IDs and the
//! minimum evidence needed to rule out ambiguous attribution or cancellation.

use std::collections::BTreeMap;

use proto::{
    SourceId, StreamFrame, TrajectoryTrigger, capability::KERNEL_CAPABILITY_SEND, event::Part,
};
use serde::Deserialize;

use super::{ChatSession, Projection};
use crate::{
    Result, RoamieError,
    contract::{
        cancellation::{CancellationPlan, CancellationScope},
        chat::{ExecutionStep, TrajectoryState},
        identifiers::{ChannelEventId, TurnId},
        machine::SessionId,
        voice::VoiceEffect,
    },
};

#[derive(Default)]
pub(super) struct TrajectoryTracker {
    turns: BTreeMap<TurnId, TrackedTurn>,
}

struct TrackedTurn {
    state: TrajectoryState,
    answer: AnswerEvidence,
    // Correlation stays private. Snapshots only expose phases, never call IDs or payloads.
    step_indices: BTreeMap<String, usize>,
}

#[derive(Default)]
enum AnswerEvidence {
    #[default]
    Missing,
    Confirmed(ChannelEventId),
    Ambiguous,
}

/// Private projection of the kernel's released send receipt. Never expose tool parts to the host.
#[derive(Deserialize)]
struct SendReceipt {
    status: String,
    target: SourceId,
    event_id: u64,
}

impl TrackedTurn {
    fn clear_steps(&mut self) {
        self.step_indices.clear();
        self.state.steps.clear();
        self.state.steps_truncated = false;
    }

    fn observe_step(&mut self, call_id: String, phase: ExecutionStep) -> bool {
        // Bound both the public projection and its private correlation table per attempt.
        const MAX_STEPS: usize = 64;
        const MAX_CALL_ID_BYTES: usize = 256;
        if !self.is_visible() || self.state.has_other_triggers || self.state.failed {
            return false;
        }
        if let Some(index) = self.step_indices.get(&call_id) {
            let current = &mut self.state.steps[*index];
            if *current == phase
                || phase == ExecutionStep::Running
                || matches!(current, ExecutionStep::Succeeded | ExecutionStep::Failed)
            {
                return false;
            }
            *current = phase;
            return true;
        }
        if self.state.steps.len() >= MAX_STEPS
            || call_id.is_empty()
            || call_id.len() > MAX_CALL_ID_BYTES
        {
            return !std::mem::replace(&mut self.state.steps_truncated, true);
        }
        self.step_indices.insert(call_id, self.state.steps.len());
        self.state.steps.push(phase);
        true
    }

    fn is_visible(&self) -> bool {
        !self.state.trigger_event_ids.is_empty()
    }

    fn bind(&mut self, ids: Vec<ChannelEventId>, has_other_triggers: bool) -> bool {
        let count = self.state.trigger_event_ids.len();
        let shared = self.state.has_other_triggers;
        self.state.has_other_triggers |= has_other_triggers;
        if has_other_triggers {
            self.clear_steps();
        }
        self.state.trigger_event_ids.extend(ids);
        self.state.trigger_event_ids.sort_unstable();
        self.state.trigger_event_ids.dedup();
        self.is_visible()
            && (count != self.state.trigger_event_ids.len()
                || shared != self.state.has_other_triggers)
    }

    fn record_send(&mut self, parts: &[Part], channel: &SourceId) {
        if !self.is_visible() || self.state.has_other_triggers {
            return;
        }
        let [Part::Text { text }] = parts else {
            self.answer = AnswerEvidence::Ambiguous;
            return;
        };
        let Ok(receipt) = serde_json::from_str::<SendReceipt>(text) else {
            self.answer = AnswerEvidence::Ambiguous;
            return;
        };
        if receipt.target != *channel {
            return;
        }
        let Ok(event_id) = ChannelEventId::new(receipt.event_id) else {
            self.answer = AnswerEvidence::Ambiguous;
            return;
        };
        if receipt.status != "sent" {
            self.answer = AnswerEvidence::Ambiguous;
            return;
        }
        self.answer = match self.answer {
            AnswerEvidence::Missing => AnswerEvidence::Confirmed(event_id),
            AnswerEvidence::Confirmed(known) if known == event_id => {
                AnswerEvidence::Confirmed(known)
            }
            _ => AnswerEvidence::Ambiguous,
        };
    }

    fn confirmed_answer(&self) -> Option<(ChannelEventId, ChannelEventId)> {
        let [input] = self.state.trigger_event_ids.as_slice() else {
            return None;
        };
        let AnswerEvidence::Confirmed(output) = self.answer else {
            return None;
        };
        (!self.state.failed && !self.state.has_other_triggers && output > *input)
            .then_some((*input, output))
    }
}

impl TrajectoryTracker {
    pub(super) fn clear(&mut self) -> bool {
        let visible = self.turns.values().any(TrackedTurn::is_visible);
        self.turns.clear();
        visible
    }

    fn bind(
        &mut self,
        turn_id: TurnId,
        triggers: Vec<TrajectoryTrigger>,
        channel: &SourceId,
    ) -> Result<bool> {
        // A missing End under backpressure must not turn a long session into an unbounded
        // map. Recover with a new callback generation instead of evicting a live owner.
        if self.turns.len() >= proto::runtime::MAX_FOREGROUND_CONCURRENT_TRAJECTORIES
            && !self.turns.contains_key(&turn_id)
        {
            return Err(RoamieError::TrajectoryLimitExceeded);
        }
        let mut ids = Vec::new();
        let mut shared = false;
        for trigger in triggers {
            match (trigger.source, trigger.channel_event_id) {
                (Some(source), Some(id)) if source.id == *channel => {
                    ids.push(ChannelEventId::new(id)?);
                }
                _ => shared = true,
            }
        }
        // A foreign or Bot input can be bound before our input arrives in the same turn.
        let turn = self.turns.entry(turn_id).or_insert_with(|| TrackedTurn {
            state: TrajectoryState {
                turn_id,
                trigger_event_ids: Vec::new(),
                has_other_triggers: false,
                steps: Vec::new(),
                steps_truncated: false,
                rebase_count: 0,
                failed: false,
            },
            answer: AnswerEvidence::Missing,
            step_indices: BTreeMap::new(),
        });
        Ok(turn.bind(ids, shared))
    }

    fn coalesce(&mut self, retired: TurnId, target: TurnId) -> Result<bool> {
        if retired == target {
            return Err(RoamieError::InvalidTransition);
        }
        let Some(previous) = self.turns.remove(&retired) else {
            return Ok(false);
        };
        let mut changed = previous.is_visible();
        // Independent workers can deliver this after the survivor has finished.
        if let Some(survivor) = self.turns.get_mut(&target) {
            survivor.answer = AnswerEvidence::Ambiguous;
            changed |= survivor.bind(
                previous.state.trigger_event_ids,
                previous.state.has_other_triggers,
            );
        }
        Ok(changed)
    }
}

impl ChatSession {
    pub fn active_trajectories(&self) -> impl Iterator<Item = &TrajectoryState> {
        self.trajectories
            .turns
            .values()
            .filter(|turn| turn.is_visible())
            .map(|turn| &turn.state)
    }

    /// Only a targeted Control request is safe. A bare Data Cancel can abort unrelated work.
    /// The runtime must recheck the session and targets before dispatch. End frames retire turns.
    pub fn prepare_cancellation(
        &self,
        scope: CancellationScope,
        session_id: &SessionId,
    ) -> Result<CancellationPlan> {
        self.require_active(session_id)?;
        if !self.environment.planes.control {
            return Err(RoamieError::CancellationUnavailable);
        }
        self.environment.require_delivery_connection()?;
        let turn_ids: Vec<_> = self
            .active_trajectories()
            .filter(|turn| turn.allows_targeted_cancel())
            .filter(|turn| match scope {
                CancellationScope::Trajectory { turn_id } => turn.turn_id == turn_id,
                CancellationScope::ActiveChannelTrajectories => true,
            })
            .map(|turn| turn.turn_id)
            .collect();
        if turn_ids.is_empty() {
            return Err(RoamieError::CancellationUnavailable);
        }
        Ok(CancellationPlan {
            session_id: session_id.clone(),
            turn_ids,
        })
    }

    pub(super) fn apply_trajectory_frame(
        &mut self,
        raw_turn_id: u64,
        frame: StreamFrame,
    ) -> Result<Option<VoiceEffect>> {
        if raw_turn_id == 0 {
            return Ok(None);
        }
        let turn_id = TurnId::new(raw_turn_id)?;
        let channel = &self.version.session_id.channel.source_id;
        let tracker = &mut self.trajectories;
        let changed = match frame {
            StreamFrame::TrajectoryBound { triggers, .. } => {
                tracker.bind(turn_id, triggers, channel)?
            }
            StreamFrame::TrajectoryCoalesced { into_turn_id } => {
                tracker.coalesce(turn_id, TurnId::new(into_turn_id)?)?
            }
            StreamFrame::TrajectoryRebased { retry, .. } => {
                let Some(turn) = tracker.turns.get_mut(&turn_id) else {
                    return Ok(None);
                };
                if retry <= turn.state.rebase_count {
                    return Ok(None);
                }
                turn.state.rebase_count = retry;
                turn.state.failed = false;
                turn.clear_steps();
                turn.answer = AnswerEvidence::Missing;
                turn.is_visible()
            }
            StreamFrame::Error { .. } => {
                let Some(turn) = tracker.turns.get_mut(&turn_id) else {
                    return Ok(None);
                };
                turn.is_visible() && !std::mem::replace(&mut turn.state.failed, true)
            }
            StreamFrame::CapabilityCall { call_id, .. } => tracker
                .turns
                .get_mut(&turn_id)
                .is_some_and(|turn| turn.observe_step(call_id, ExecutionStep::Running)),
            StreamFrame::CapabilityResult {
                call_id,
                name,
                parts,
                is_error,
                staged,
            } => {
                let Some(turn) = tracker.turns.get_mut(&turn_id) else {
                    return Ok(None);
                };
                let phase = if is_error {
                    ExecutionStep::Failed
                } else if staged {
                    ExecutionStep::Staged
                } else {
                    if name == KERNEL_CAPABILITY_SEND {
                        turn.record_send(&parts, channel);
                    }
                    ExecutionStep::Succeeded
                };
                turn.observe_step(call_id, phase)
            }
            StreamFrame::End { event_id } => {
                let Some(turn) = tracker.turns.remove(&turn_id) else {
                    return Ok(None);
                };
                if !turn.is_visible() {
                    return Ok(None);
                }
                self.advance_revision(Projection::Trajectories);
                // End anchors the Foreground tape. Only the send receipt identifies a channel output.
                if event_id.is_some_and(|id| id != 0)
                    && let Some((input, output)) = turn.confirmed_answer()
                {
                    return self.confirm_voice_answer(input, output);
                }
                return Ok(None);
            }
            StreamFrame::Text { .. } | StreamFrame::Reasoning { .. } => false,
        };
        if changed {
            self.advance_revision(Projection::Trajectories);
        }
        Ok(None)
    }
}
