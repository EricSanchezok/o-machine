// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Static `Zone 0C` / `Zone B0D` prompt slot rendering preserving prefix KV-caching across turns.

use proto::event::Part;
use proto::runtime::StaticSlot;

/// Appends non-empty [`StaticSlot`] blocks into `system` within the `max_static_bytes` UTF-8 budget.
///
/// Renders in two deterministic lexicographical passes to preserve prefix KV-caching while ensuring
/// operator-owned slots (`!slot_id.starts_with("ext:")`, e.g. `persona`, `rules`, `style`) are
/// never starved or evicted by extension-owned `ext:<id>:*` slots.
pub(crate) fn append_static_slots(
    system: &mut Vec<Part>,
    static_slots: &[StaticSlot],
    max_static_bytes: usize,
) {
    let mut used = 0_usize;
    for pass_ext in [false, true] {
        for slot in static_slots {
            if slot.slot_id.starts_with("ext:") != pass_ext {
                continue;
            }
            let text = slot.content.trim();
            if text.is_empty() || used.saturating_add(text.len()) > max_static_bytes {
                continue;
            }
            used += text.len();
            system.push(Part::text(text));
        }
    }
}
