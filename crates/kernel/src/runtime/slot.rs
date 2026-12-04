// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Static `Zone 0C` / `Zone B0D` prompt slot primitives preserving prefix KV-caching across turns.

use proto::event::Part;
use serde::{Deserialize, Serialize};

/// Host- or extension-configured static system-prompt block rendered in `Zone 0C` / `Zone B0D`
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
