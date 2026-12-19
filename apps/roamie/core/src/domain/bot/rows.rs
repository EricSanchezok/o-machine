// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fold after joining pages, so a result at the left edge can regain its call.
//! The kernel orders an assistant step as thinking, visible parts, then calls.

use std::collections::{BTreeMap, BTreeSet};

use super::{BotEvent, BotEventId, BotMessageOrigin, BotTimeline, Content};
use crate::contract::{
    bot::{BotProcessBlock, BotProcessStep, BotRow},
    chat::{ChatPart, ExecutionStep},
};

#[derive(Default)]
struct Process<'a> {
    first: Option<BotEventId>,
    steps: Vec<BotProcessStep<'a>>,
    pending: BTreeMap<&'a str, (usize, i64)>,
    completed: BTreeSet<&'a str>,
    interrupted: bool,
}

impl<'a> Process<'a> {
    fn push(&mut self, event: &BotEvent, step: BotProcessStep<'a>) {
        self.first.get_or_insert(event.id);
        self.interrupted |= event.interrupted;
        self.steps.push(step);
    }

    fn result(&mut self, event: &BotEvent, id: &'a str, failed: bool) {
        self.completed.insert(id);
        self.interrupted |= event.interrupted;
        let outcome = if failed {
            ExecutionStep::Failed
        } else {
            ExecutionStep::Succeeded
        };
        if let Some((index, start)) = self.pending.remove(id)
            && let BotProcessStep::Capability {
                phase,
                result_event_id,
                elapsed_ms,
                ..
            } = &mut self.steps[index]
        {
            *phase = Some(outcome);
            *result_event_id = Some(event.id);
            *elapsed_ms = event
                .created_at_ms
                .checked_sub(start)
                .and_then(|ms| u64::try_from(ms).ok());
        } else {
            self.push(
                event,
                BotProcessStep::Capability {
                    name: None,
                    call_event_id: None,
                    result_event_id: Some(event.id),
                    phase: Some(outcome),
                    elapsed_ms: None,
                },
            );
        }
    }

    fn merge_live(&mut self, turn: &'a super::LiveTurn) {
        if turn.phase == super::live::PreviewPhase::Thinking {
            self.steps.push(BotProcessStep::Thinking { event_id: None });
        }
        for (id, (name, current)) in &turn.calls {
            if let Some(&(index, _)) = self.pending.get(id.as_str())
                && let BotProcessStep::Capability { phase, .. } = &mut self.steps[index]
            {
                *phase = Some(*current);
            } else if !self.completed.contains(id.as_str()) {
                self.steps.push(BotProcessStep::Capability {
                    name: Some(name),
                    phase: Some(*current),
                    call_event_id: None,
                    result_event_id: None,
                    elapsed_ms: None,
                });
            }
        }
    }

    fn flush(&mut self, rows: &mut Vec<BotRow<'a>>) {
        if self.steps.is_empty() {
            return;
        }
        let process = std::mem::take(self);
        rows.push(BotRow::Process(BotProcessBlock {
            first_event_id: process.first,
            steps: process.steps,
            interrupted: process.interrupted,
        }));
    }

    fn message(
        &mut self,
        rows: &mut Vec<BotRow<'a>>,
        event: &BotEvent,
        origin: BotMessageOrigin,
        parts: &'a [ChatPart],
    ) {
        self.flush(rows);
        rows.push(BotRow::Message {
            event_id: event.id,
            created_at_ms: event.created_at_ms,
            interrupted: event.interrupted,
            origin,
            parts,
        });
    }
}

impl BotTimeline {
    /// Borrow visible content. The host can fold or expand each process block independently.
    pub fn rows(&self) -> Vec<BotRow<'_>> {
        let mut rows = Vec::with_capacity(self.events.len());
        let mut process = Process::default();
        for event in self.events.iter() {
            match &event.content {
                Content::Input { origin, parts } => {
                    process.message(&mut rows, event, *origin, parts);
                }
                Content::Assistant {
                    thought,
                    parts,
                    calls,
                } => {
                    if *thought {
                        process.push(
                            event,
                            BotProcessStep::Thinking {
                                event_id: Some(event.id),
                            },
                        );
                    }
                    if !parts.is_empty() || (event.interrupted && calls.is_empty() && !thought) {
                        process.message(&mut rows, event, BotMessageOrigin::Assistant, parts);
                    }
                    for call in calls {
                        process
                            .pending
                            .insert(&call.id, (process.steps.len(), event.created_at_ms));
                        process.push(
                            event,
                            BotProcessStep::Capability {
                                name: Some(&call.name),
                                call_event_id: Some(event.id),
                                result_event_id: None,
                                phase: None,
                                elapsed_ms: None,
                            },
                        );
                    }
                }
                Content::Result { call_id, failed } => process.result(event, call_id, *failed),
            }
        }
        if let Some(turn) = &self.live {
            process.merge_live(turn);
        }
        process.flush(&mut rows);
        rows
    }
}
