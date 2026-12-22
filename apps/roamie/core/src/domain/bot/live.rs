// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Signal stream is lossy. Keep only one bounded preview, and let committed
//! events replace the matching speculative portions independently of arrival order.

use super::{BotChange, BotEventId, BotTimeline, Content, Result, TurnId};
use crate::contract::{bot::BotPreview, chat::ExecutionStep};
use indexmap::IndexMap;
use proto::event::StreamFrame;

const MAX_PREVIEW_BYTES: usize = 16 * 1024;
const MAX_LIVE_CALLS: usize = 64;
const MAX_FIELD_BYTES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PreviewPhase {
    Active,
    Thinking,
    Failed,
}

#[derive(Clone)]
pub(super) struct LiveTurn {
    id: TurnId,
    text: String,
    pub(super) phase: PreviewPhase,
    pub(super) calls: IndexMap<String, (String, ExecutionStep)>,
    text_truncated: bool,
    calls_truncated: bool,
}

impl LiveTurn {
    fn new(id: TurnId) -> Self {
        Self {
            id,
            text: String::new(),
            phase: PreviewPhase::Active,
            calls: IndexMap::new(),
            text_truncated: false,
            calls_truncated: false,
        }
    }

    pub(super) fn reconcile(&mut self, content: &Content) {
        match content {
            Content::Assistant { .. } => {
                self.text.clear();
                self.text_truncated = false;
                if self.phase == PreviewPhase::Thinking {
                    self.phase = PreviewPhase::Active;
                }
            }
            Content::Result { call_id, .. } => {
                self.calls.shift_remove(call_id);
            }
            Content::Input { .. } => {}
        }
    }

    fn append(&mut self, text: &str) -> BotChange {
        if text.is_empty() || self.text_truncated {
            return BotChange::Unchanged;
        }
        let remaining = MAX_PREVIEW_BYTES - self.text.len();
        let end = text.floor_char_boundary(remaining);
        self.text.push_str(&text[..end]);
        self.text_truncated = end < text.len();
        BotChange::Delta
    }

    fn record_call(&mut self, id: String, name: String, phase: ExecutionStep) -> BotChange {
        if let Some((_, current)) = self.calls.get_mut(&id) {
            if *current == phase
                || phase == ExecutionStep::Running
                || matches!(current, ExecutionStep::Succeeded | ExecutionStep::Failed)
            {
                return BotChange::Unchanged;
            }
            *current = phase;
        } else if self.calls.len() >= MAX_LIVE_CALLS
            || id.is_empty()
            || id.len() > MAX_FIELD_BYTES
            || name.len() > MAX_FIELD_BYTES
        {
            if std::mem::replace(&mut self.calls_truncated, true) {
                return BotChange::Unchanged;
            }
        } else {
            self.calls.insert(id, (name, phase));
        }
        BotChange::Milestone
    }
}

impl BotTimeline {
    pub fn preview(&self) -> Option<BotPreview<'_>> {
        self.live.as_ref().map(|turn| BotPreview {
            turn_id: turn.id,
            text: &turn.text,
            truncated: turn.text_truncated || turn.calls_truncated,
            failed: turn.phase == PreviewPhase::Failed,
        })
    }

    pub(crate) fn finish_active_turn(&mut self) {
        if let Some(turn) = self.live.take() {
            self.finished_through = self.finished_through.max(Some(turn.id));
        }
    }

    pub(super) fn finish(&mut self, id: TurnId, anchor: Option<u64>) -> Result<BotChange> {
        if Some(id) < self.finished_through
            || self.live.as_ref().is_some_and(|current| id < current.id)
        {
            return Ok(BotChange::Unchanged);
        }
        let anchor = anchor.map(BotEventId::new).transpose()?;
        let missing = anchor.is_some_and(|target| {
            let outside_window =
                self.has_older && self.events.front().is_some_and(|first| target < first.id);
            !outside_window
                && self
                    .events
                    .binary_search_by_key(&target, |event| event.id)
                    .is_err()
        });
        let changed = self.live.as_ref().is_some_and(|turn| turn.id <= id);
        if changed {
            self.live = None;
        }
        self.finished_through = self.finished_through.max(Some(id));
        Ok(if missing {
            BotChange::RefreshHistory
        } else if changed {
            BotChange::Milestone
        } else {
            BotChange::Unchanged
        })
    }

    pub(super) fn apply_frame(&mut self, id: TurnId, frame: StreamFrame) -> Result<BotChange> {
        if let StreamFrame::End { event_id } = frame {
            return self.finish(id, event_id);
        }
        if Some(id) <= self.finished_through || self.live.as_ref().is_some_and(|turn| id < turn.id)
        {
            return Ok(BotChange::Unchanged);
        }
        if matches!(frame, StreamFrame::TrajectoryCoalesced { .. }) {
            return self.finish(id, None);
        }
        if self.live.as_ref().is_some_and(|turn| turn.id != id) {
            self.live = None;
        }
        let turn = self.live.get_or_insert_with(|| LiveTurn::new(id));
        if turn.phase == PreviewPhase::Failed {
            return Ok(BotChange::Unchanged);
        }
        Ok(match frame {
            StreamFrame::Text { text } => turn.append(&text),
            StreamFrame::Reasoning { .. } => {
                if std::mem::replace(&mut turn.phase, PreviewPhase::Thinking)
                    == PreviewPhase::Thinking
                {
                    BotChange::Unchanged
                } else {
                    BotChange::Delta
                }
            }
            StreamFrame::CapabilityCall { call_id, name, .. } => {
                turn.record_call(call_id, name, ExecutionStep::Running)
            }
            StreamFrame::CapabilityResult {
                call_id,
                name,
                is_error,
                staged,
                ..
            } => {
                let phase = if is_error {
                    ExecutionStep::Failed
                } else if staged {
                    ExecutionStep::Staged
                } else {
                    ExecutionStep::Succeeded
                };
                turn.record_call(call_id, name, phase)
            }
            StreamFrame::Error { .. } => {
                turn.phase = PreviewPhase::Failed;
                turn.calls.clear();
                BotChange::Milestone
            }
            StreamFrame::TrajectoryRebased { .. } => {
                *turn = LiveTurn::new(id);
                BotChange::Milestone
            }
            StreamFrame::TrajectoryBound { .. } => BotChange::Milestone,
            StreamFrame::End { .. } | StreamFrame::TrajectoryCoalesced { .. } => {
                BotChange::Unchanged
            }
        })
    }
}
