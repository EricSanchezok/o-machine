// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground `ContextHook` projection pipeline, turn-boundary-safe sliding window alignment,
//! ghost-prompt filtering, and emergency `ContextOverflow` turn-group compaction.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use proto::capability::CapabilitySpec;
use proto::event::{Event, EventKind, Part, Source};
use serde_json::json;

use crate::engine::queue::{Interrupt, InterruptKind};
use crate::error::Result;
use crate::oracle::{Context, ModelSpec};
use crate::store::{EventStore, StateStore, Timeline};
use crate::worker::Job;

/// Read-only runtime situational snapshot passed to every [`ContextHook`] at turn start.
#[derive(Debug, Clone)]
pub struct RuntimeView {
    /// Coalesced interrupt batch triggering this Foreground turn.
    pub triggers: Vec<Interrupt>,
    /// Capabilities and context budget of the primary Foreground model.
    pub model: ModelSpec,
    /// `O(1)` snapshot of currently running background jobs.
    pub active_jobs: Arc<[Job]>,
    /// `O(1)` snapshot of currently online external capabilities.
    pub capabilities: Arc<[CapabilitySpec]>,
    /// `O(1)` snapshot of currently connected Data Plane client sources.
    pub active_sources: Arc<[Source]>,
    /// Sorted `O(1)` snapshot of recent `Timeline::Main` user event IDs cancelled before reply.
    pub cancelled_input_ids: Arc<[u64]>,
    /// Turn start timestamp in Unix epoch milliseconds.
    pub now: i64,
}

/// Pluggable projection hook assembling `Context` prior to Foreground inference.
#[async_trait]
pub trait ContextHook: Send + Sync {
    /// Populates or enriches `ctx` from authoritative `events`, `state`, and live `view`.
    async fn build(
        &self,
        ctx: &mut Context,
        events: &dyn EventStore,
        state: &dyn StateStore,
        view: &RuntimeView,
    ) -> Result<()>;
}

/// Built-in baseline [`ContextHook`] projecting recent main-timeline history with strict
/// `tool_use` / `tool_result` pairing, cancelled-input filtering, and trailing trigger alignment.
#[derive(Debug, Clone)]
pub struct DefaultContextHook {
    /// Optional base persona/system instructions.
    pub system_prompt: Option<String>,
    /// Maximum number of recent `Timeline::Main` events loaded into the sliding window.
    pub history_limit: usize,
}

impl Default for DefaultContextHook {
    fn default() -> Self {
        Self {
            system_prompt: None,
            history_limit: 64,
        }
    }
}

#[async_trait]
impl ContextHook for DefaultContextHook {
    async fn build(
        &self,
        ctx: &mut Context,
        events: &dyn EventStore,
        _state: &dyn StateStore,
        view: &RuntimeView,
    ) -> Result<()> {
        if let Some(prompt) = &self.system_prompt {
            ctx.system.push(Part::text(prompt.clone()));
        }

        if !view.capabilities.is_empty() || !view.active_jobs.is_empty() {
            ctx.system.push(Part::text(
                json!({
                    "online_capabilities": view.capabilities.as_ref(),
                    "active_jobs": view.active_jobs.as_ref(),
                    "active_sources": view.active_sources.as_ref(),
                    "now": view.now,
                })
                .to_string(),
            ));
        }

        let trigger_input_ids: BTreeSet<u64> = view
            .triggers
            .iter()
            .filter_map(|t| match &t.kind {
                InterruptKind::Input(ev) => Some(ev.id),
                InterruptKind::Cancel { .. } | InterruptKind::JobFinished { .. } => None,
            })
            .collect();

        let recent = events
            .tail(
                Timeline::Main { source_id: None },
                self.history_limit.max(1),
            )
            .await?;

        for ev in recent {
            if trigger_input_ids.contains(&ev.id) {
                continue;
            }
            if is_cancelled_user_event(&ev, &view.cancelled_input_ids) {
                continue;
            }
            ctx.items.push(project_historical_event(ev));
        }

        append_turn_triggers(&mut ctx.items, &view.triggers, &view.cancelled_input_ids);
        align_context_items(&mut ctx.items);
        Ok(())
    }
}

fn is_cancelled_user_event(ev: &Event, cancelled_ids: &[u64]) -> bool {
    matches!(ev.kind, EventKind::User { .. }) && cancelled_ids.binary_search(&ev.id).is_ok()
}

fn project_historical_event(ev: Event) -> EventKind {
    match ev.kind {
        EventKind::Assistant(mut turn) if ev.interrupted => {
            turn.parts.push(Part::text("[interrupted]"));
            EventKind::Assistant(turn)
        }
        other => other,
    }
}

fn append_turn_triggers(items: &mut Vec<EventKind>, triggers: &[Interrupt], cancelled_ids: &[u64]) {
    for trigger in triggers {
        match &trigger.kind {
            InterruptKind::Input(ev) if cancelled_ids.binary_search(&ev.id).is_err() => {
                items.push(ev.kind.clone());
            }
            InterruptKind::JobFinished { job, outcome } => {
                items.push(EventKind::User {
                    parts: vec![Part::text(
                        json!({
                            "background_job_finished": {
                                "job": job,
                                "outcome": outcome,
                            }
                        })
                        .to_string(),
                    )],
                });
            }
            InterruptKind::Input(_) | InterruptKind::Cancel { .. } => {}
        }
    }
}

/// Enforces LLM structural message invariants across `items`:
/// 1. Leading non-`User` items sliced at a sliding-window boundary are dropped so `items[0]` is `User`.
/// 2. Every `Assistant(calls)` turn is paired 1:1 with matching `CapabilityResult` items in call order,
///    and stray orphaned `CapabilityResult` items are stripped.
// Source: Anthropic & OpenAI Tool-Use Conversation History Invariants —
// https://docs.anthropic.com/en/docs/build-with-claude/tool-use
// Derived: sliding-window truncation must align to `User` turn boundaries and preserve atomic
// `tool_use` <-> `tool_result` groups to prevent permanent HTTP 400 rejection.
pub fn align_context_items(items: &mut Vec<EventKind>) {
    let Some(first_user) = items
        .iter()
        .position(|item| matches!(item, EventKind::User { .. }))
    else {
        items.clear();
        return;
    };
    if first_user > 0 {
        items.drain(0..first_user);
    }

    let raw = std::mem::take(items);
    let mut out = Vec::with_capacity(raw.len());
    let mut iter = raw.into_iter().peekable();

    while let Some(item) = iter.next() {
        match item {
            EventKind::User { parts } => out.push(EventKind::User { parts }),
            EventKind::CapabilityResult { .. } => {
                // Orphaned `tool_result` without an enclosing `Assistant(calls)` turn.
            }
            EventKind::Assistant(turn) if turn.calls.is_empty() => {
                out.push(EventKind::Assistant(turn));
            }
            EventKind::Assistant(turn) => {
                let expected_ids: Vec<String> =
                    turn.calls.iter().map(|c| c.call_id.clone()).collect();
                out.push(EventKind::Assistant(turn));

                let mut matched: HashMap<String, EventKind> = HashMap::new();
                while let Some(EventKind::CapabilityResult { .. }) = iter.peek() {
                    if let Some(EventKind::CapabilityResult {
                        call_id,
                        parts,
                        is_error,
                    }) = iter.next()
                    {
                        matched
                            .entry(call_id.clone())
                            .or_insert(EventKind::CapabilityResult {
                                call_id,
                                parts,
                                is_error,
                            });
                    }
                }

                for cid in expected_ids {
                    let result =
                        matched
                            .remove(&cid)
                            .unwrap_or_else(|| EventKind::CapabilityResult {
                                call_id: cid,
                                parts: vec![Part::text("[historical tool result unavailable]")],
                                is_error: true,
                            });
                    out.push(result);
                }
            }
        }
    }

    *items = out;
}

/// Emergency context compaction invoked when `Oracle::infer` returns `is_context_overflow()`.
///
/// Drops the oldest half of complete atomic `User` turn groups while keeping at least the active
/// trailing turn group intact. Returns `true` if at least one historical group was shed.
pub fn compact_context_for_overflow(ctx: &mut Context) -> bool {
    let mut groups: Vec<Vec<EventKind>> = Vec::new();
    let mut current: Vec<EventKind> = Vec::new();
    let mut current_has_response = false;

    for item in std::mem::take(&mut ctx.items) {
        match item {
            EventKind::User { .. } if current_has_response => {
                groups.push(std::mem::take(&mut current));
                current.push(item);
                current_has_response = false;
            }
            EventKind::User { .. } => {
                current.push(item);
            }
            other => {
                current_has_response = true;
                current.push(other);
            }
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }

    if groups.len() <= 1 {
        if let Some(only) = groups.pop() {
            ctx.items = only;
        }
        return false;
    }

    let drop_count = (groups.len() / 2).max(1).min(groups.len() - 1);
    for group in groups.into_iter().skip(drop_count) {
        ctx.items.extend(group);
    }
    align_context_items(&mut ctx.items);
    true
}
