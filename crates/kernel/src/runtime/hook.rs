// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Controlled context extension boundaries: static `Zone 0` text slots (`StaticSlot`) and
//! quota-bounded per-turn `ContextHook` / `DynamicInjector` targeting `Zone 3A` exclusively.

use std::sync::Arc;

use async_trait::async_trait;
use proto::BotId;
use proto::event::{Event, EventKind, Part};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::clock::Clock;
use crate::error::Result;
use crate::oracle::ModelSpec;
use crate::telemetry::{Telemetry, TelemetryEntry};

/// Host-configured static system-prompt extension block rendered in `Zone 0C` / `Zone B0D`
/// in deterministic `slot_id` lexicographical order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticSlot {
    /// Stable identifier controlling deterministic ordering in `Zone 0`.
    pub slot_id: String,
    /// Static Markdown/text content.
    pub content: String,
}

impl StaticSlot {
    /// Constructs a [`StaticSlot`].
    #[must_use]
    pub fn new(slot_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            slot_id: slot_id.into(),
            content: content.into(),
        }
    }
}

/// Identifies which agent tier is assembling its `Context`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookTarget<'a> {
    /// Singleton Foreground mind.
    Foreground,
    /// Specialist `Bot`.
    Bot {
        /// Persistent `Bot` identifier.
        id: &'a BotId,
        /// `Bot` handle.
        name: &'a str,
        /// One-sentence `Bot` responsibility.
        role: &'a str,
    },
}

/// Read-only view supplied to [`ContextHook::inject`] when a turn initializes its `Context`.
#[derive(Debug, Clone, Copy)]
pub struct HookView<'a> {
    /// Agent tier assembling context.
    pub target: HookTarget<'a>,
    /// Primary `ModelSpec` serving this agent.
    pub model: &'a ModelSpec,
    /// Read-only slice of incoming `Part`s triggering this turn.
    pub trigger_parts: &'a [Part],
    /// Current timestamp in Unix epoch milliseconds.
    pub now_ms: i64,
}

/// Quota-guarded write-only sink appending transient per-turn context parts into `Zone 3A`.
///
/// Physically prevents extensions from mutating `Zone 0`, `Zone 1`, `Zone 2`, or `req.capabilities`.
#[derive(Debug)]
pub struct DynamicInjector {
    parts: Vec<Part>,
    used_bytes: usize,
    max_bytes: usize,
}

impl DynamicInjector {
    /// Creates a [`DynamicInjector`] capped at `max_bytes` total UTF-8 payload.
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            parts: Vec::new(),
            used_bytes: 0,
            max_bytes,
        }
    }

    /// Remaining byte budget available in `Zone 3A`.
    #[inline]
    pub fn remaining_bytes(&self) -> usize {
        self.max_bytes.saturating_sub(self.used_bytes)
    }

    /// Appends a transient text block into `Zone 3A` if within quota, returning `true` when accepted.
    pub fn push_text(&mut self, text: impl Into<String>) -> bool {
        let text = text.into();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return true;
        }
        let cost = trimmed.len();
        if self.used_bytes.saturating_add(cost) > self.max_bytes {
            return false;
        }
        self.used_bytes += cost;
        self.parts.push(Part::text(trimmed));
        true
    }

    /// Consumes the injector and returns all accepted `Zone 3A` parts.
    pub(crate) fn into_parts(self) -> Vec<Part> {
        self.parts
    }
}

/// Controlled per-turn dynamic context extension hook writing strictly into `Zone 3A`.
#[async_trait]
pub trait ContextHook: Send + Sync {
    /// Inspects read-only `view` and optionally pushes transient reference text into `injector`.
    async fn inject(&self, view: &HookView<'_>, injector: &mut DynamicInjector) -> Result<()>;
}

/// Appends non-empty [`StaticSlot`] blocks into `system` within the `max_static_bytes` UTF-8 budget.
pub(crate) fn append_static_slots(
    system: &mut Vec<Part>,
    static_slots: &[StaticSlot],
    max_static_bytes: usize,
) {
    let mut used = 0_usize;
    for slot in static_slots {
        let text = slot.content.trim();
        if text.is_empty() || used.saturating_add(text.len()) > max_static_bytes {
            continue;
        }
        used += text.len();
        system.push(Part::text(text));
    }
}

/// Input bundle for [`collect_dynamic_hook_parts`].
pub(crate) struct DynamicHookInput<'a> {
    pub(crate) target: HookTarget<'a>,
    pub(crate) model: &'a ModelSpec,
    pub(crate) initial_events: &'a [Event],
    pub(crate) hooks: &'a [Arc<dyn ContextHook>],
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) now_ms: i64,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Extracts triggering user [`Part`]s and runs every [`ContextHook`] against a quota-bounded
/// [`DynamicInjector`], isolating individual hook failures into telemetry traces so third-party
/// extensions cannot abort Foreground or `Bot` turns.
pub(crate) async fn collect_dynamic_hook_parts(input: DynamicHookInput<'_>) -> Vec<Part> {
    let trigger_parts: Vec<Part> = input
        .initial_events
        .iter()
        .flat_map(|ev| match &ev.kind {
            EventKind::User { parts } => parts.clone(),
            EventKind::Assistant(_) | EventKind::CapabilityResult { .. } => Vec::new(),
        })
        .collect();

    let mut injector = DynamicInjector::new(input.max_dynamic_bytes);
    let view = HookView {
        target: input.target,
        model: input.model,
        trigger_parts: &trigger_parts,
        now_ms: input.now_ms,
    };
    let target_label = match input.target {
        HookTarget::Foreground => "foreground".to_owned(),
        HookTarget::Bot { id, .. } => format!("bot:{id}"),
    };
    for (hook_index, hook) in input.hooks.iter().enumerate() {
        if let Err(err) = hook.inject(&view, &mut injector).await {
            input.telemetry.record(TelemetryEntry::Trace {
                kind: "runtime.context_hook_error".to_owned(),
                payload: json!({
                    "target": target_label,
                    "hook_index": hook_index,
                    "code": err.code(),
                    "message": err.to_string(),
                }),
                created_at: input.clock.now_ms(),
            });
        }
    }
    injector.into_parts()
}
