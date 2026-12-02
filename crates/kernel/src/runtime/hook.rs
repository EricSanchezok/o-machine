// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Controlled context extension boundaries: static `Zone 0` text slots (`StaticSlot`) and
//! quota-bounded per-turn `ContextHook` / `DynamicInjector` targeting `Zone 3A` exclusively.

use async_trait::async_trait;
use proto::BotId;
use proto::event::Part;
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::oracle::ModelSpec;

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
