// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only trigger IDs for this channel enter the mobile projection.

use super::ChatSession;
use crate::{
    Result, RoamieError,
    contract::{
        chat::TrajectoryState,
        identifiers::{ChannelEventId, TurnId},
    },
};
use proto::StreamFrame;

impl ChatSession {
    pub(super) fn apply_trajectory_frame(
        &mut self,
        raw_turn_id: u64,
        frame: StreamFrame,
    ) -> Result<bool> {
        // The gateway uses zero for errors outside a particular turn.
        if raw_turn_id == 0 {
            return Ok(false);
        }
        let turn_id = TurnId::new(raw_turn_id)?;
        match frame {
            StreamFrame::TrajectoryBound { triggers, .. } => {
                let source_id = &self.version.session_id.channel.source_id;
                let event_ids = triggers
                    .into_iter()
                    .filter(|trigger| {
                        trigger
                            .source
                            .as_ref()
                            .is_some_and(|source| &source.id == source_id)
                    })
                    .filter_map(|trigger| trigger.channel_event_id)
                    .map(ChannelEventId::new)
                    .collect::<Result<Vec<_>>>()?;
                Ok(self.bind_triggers(turn_id, event_ids))
            }
            StreamFrame::TrajectoryCoalesced { into_turn_id } => {
                let target = TurnId::new(into_turn_id)?;
                if turn_id == target {
                    return Err(RoamieError::InvalidTransition);
                }
                let Some(retired) = self.active_trajectories.remove(&turn_id) else {
                    return Ok(false);
                };
                // Workers finish independently. A late coalescence must not resurrect a target
                // that already ended. A newly visible target announces its own binding.
                if self.active_trajectories.contains_key(&target) {
                    self.bind_triggers(target, retired.trigger_event_ids);
                }
                Ok(true)
            }
            StreamFrame::TrajectoryRebased { retry, .. } => {
                let Some(active) = self.active_trajectories.get_mut(&turn_id) else {
                    return Ok(false);
                };
                if retry <= active.rebase_count {
                    return Ok(false);
                }
                active.rebase_count = retry;
                active.failed = false;
                Ok(true)
            }
            StreamFrame::Error { .. } => {
                let Some(active) = self.active_trajectories.get_mut(&turn_id) else {
                    return Ok(false);
                };
                Ok(!std::mem::replace(&mut active.failed, true))
            }
            StreamFrame::End { .. } => Ok(self.active_trajectories.remove(&turn_id).is_some()),
            StreamFrame::Text { .. }
            | StreamFrame::Reasoning { .. }
            | StreamFrame::CapabilityCall { .. }
            | StreamFrame::CapabilityResult { .. } => Ok(false),
        }
    }

    fn bind_triggers(&mut self, turn_id: TurnId, event_ids: Vec<ChannelEventId>) -> bool {
        if event_ids.is_empty() {
            return false;
        }
        let active = self
            .active_trajectories
            .entry(turn_id)
            .or_insert_with(|| TrajectoryState {
                turn_id,
                trigger_event_ids: Vec::new(),
                rebase_count: 0,
                failed: false,
            });
        let previous_count = active.trigger_event_ids.len();
        active.trigger_event_ids.extend(event_ids);
        active.trigger_event_ids.sort_unstable();
        active.trigger_event_ids.dedup();
        active.trigger_event_ids.len() != previous_count
    }
}
