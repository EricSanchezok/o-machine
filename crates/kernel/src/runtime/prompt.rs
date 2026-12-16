// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared deterministic static-zone prompt renderers (`Zone 0` / `Zone B0`) preserving
//! byte-identical prefix KV-caching across Foreground and `Bot` turns.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use proto::capability::{
    GroupClaim, GroupInstructions, KERNEL_CAPABILITY_PATCH_BOT, KERNEL_CAPABILITY_READ_BLOB,
    KERNEL_CAPABILITY_SPAWN,
};
use proto::event::Part;
use proto::runtime::StaticSlot;
use proto::skill::SkillSummary;

use crate::oracle::ModelSpec;
use crate::runtime::TurnSurface;

/// Maximum per-group capability names listed verbatim in a `# Capability Group Instructions`
/// subheading before collapsing to a compact `prefix: <group>__*, N capabilities` summary.
const MAX_INLINE_GROUP_CAPABILITIES: usize = 12;

/// Renders `# Capability Group Instructions` symmetrically for Foreground and `Bot`s.
#[must_use]
pub(crate) fn render_capability_group_instructions(
    group_instructions: &[GroupInstructions],
) -> Option<Part> {
    if group_instructions.is_empty() {
        return None;
    }

    let mut out = String::from("# Capability Group Instructions");
    for item in group_instructions {
        out.push_str("\n\n## Group: ");
        out.push_str(&item.group);
        let mut qualifiers = Vec::with_capacity(2);
        if !item.capabilities.is_empty() {
            if item.capabilities.len() <= MAX_INLINE_GROUP_CAPABILITIES {
                qualifiers.push(format!("capabilities: {}", item.capabilities.join(", ")));
            } else {
                qualifiers.push(format!(
                    "prefix: {}__*, {} capabilities",
                    item.group,
                    item.capabilities.len()
                ));
            }
        }
        if !item.cli_capabilities.is_empty() {
            if item.cli_capabilities.len() <= MAX_INLINE_GROUP_CAPABILITIES {
                qualifiers.push(format!("via om-call: {}", item.cli_capabilities.join(", ")));
            } else {
                qualifiers.push(format!(
                    "via om-call: {} commands (run `om-call list`)",
                    item.cli_capabilities.len()
                ));
            }
        }
        if !qualifiers.is_empty() {
            let _ = write!(out, " ({})", qualifiers.join("; "));
        }
        out.push('\n');
        out.push_str(&item.instructions);
    }
    Some(Part::text(out))
}

/// Renders `# Delegatable Bot Capability Groups` for Foreground, annotating groups that are also
/// mounted directly on Foreground (`AgentExposure::Both`).
#[must_use]
pub(crate) fn render_delegatable_capability_groups(
    bot_claims: &[GroupClaim],
    surface: &TurnSurface,
) -> Option<Part> {
    if bot_claims.is_empty() {
        return None;
    }

    let guidance = match (
        surface.has_capability(KERNEL_CAPABILITY_SPAWN),
        surface.has_capability(KERNEL_CAPABILITY_PATCH_BOT),
    ) {
        (true, true) => format!(
            "\nPass these exact group names in `{KERNEL_CAPABILITY_SPAWN}` (`groups`) or `{KERNEL_CAPABILITY_PATCH_BOT}` (`add_groups`/`remove_groups`/`groups`) to manage a Bot's capabilities:"
        ),
        (true, false) => format!(
            "\nPass these exact group names in `{KERNEL_CAPABILITY_SPAWN}` (`groups`) to scope a Bot's capabilities:"
        ),
        (false, true) => format!(
            "\nPass these exact group names in `{KERNEL_CAPABILITY_PATCH_BOT}` (`add_groups`/`remove_groups`/`groups`) to manage a Bot's capabilities:"
        ),
        (false, false) => String::new(),
    };
    let mut out = format!("# Delegatable Bot Capability Groups{guidance}");
    for item in bot_claims {
        out.push_str("\n- ");
        out.push_str(&item.group);
        if surface.has_group(&item.group) {
            out.push_str(" [also mounted directly]");
        }
        if let Some(clauses) = surface
            .group_required_groups
            .get(&item.group)
            .filter(|clauses| !clauses.is_empty())
        {
            append_required_groups_tag(&mut out, clauses);
        }
        out.push_str(": ");
        out.push_str(&item.claim);
    }
    Some(Part::text(out))
}

/// Renders a static Skills catalog section (`# Delegatable Bot Skills` or `# Available Skills`).
#[must_use]
pub(crate) fn render_skills_section(
    heading: &str,
    guidance: Option<&str>,
    skills: &[SkillSummary],
    required_groups: Option<&BTreeMap<String, Vec<Vec<String>>>>,
) -> Option<Part> {
    if skills.is_empty() {
        return None;
    }

    let mut out = String::from(heading);
    if let Some(line) = guidance.map(str::trim).filter(|s| !s.is_empty()) {
        out.push('\n');
        out.push_str(line);
    }
    for item in skills {
        out.push_str("\n- ");
        out.push_str(&item.name);
        if let Some(clauses) = required_groups
            .and_then(|map| map.get(&item.name))
            .filter(|clauses| !clauses.is_empty())
        {
            append_required_groups_tag(&mut out, clauses);
        }
        out.push_str(": ");
        out.push_str(&item.description);
    }
    Some(Part::text(out))
}

fn append_required_groups_tag(out: &mut String, clauses: &[Vec<String>]) {
    let formatted: Vec<String> = clauses
        .iter()
        .filter(|clause| !clause.is_empty())
        .map(|clause| {
            if clause.len() == 1 {
                clause[0].clone()
            } else {
                format!("one of ({})", clause.join(" | "))
            }
        })
        .collect();
    if !formatted.is_empty() {
        let _ = write!(out, " [requires groups: {}]", formatted.join(", "));
    }
}

/// Renders `# Available Bot Model Routes` for Foreground when logical route aliases are configured
/// and `spawn` or `patch_bot` is mounted.
#[must_use]
pub(crate) fn render_model_routes_section(
    model_routes: &[(String, Option<ModelSpec>)],
    surface: &TurnSurface,
) -> Option<Part> {
    if model_routes.is_empty() {
        return None;
    }
    let guidance = match (
        surface.has_capability(KERNEL_CAPABILITY_SPAWN),
        surface.has_capability(KERNEL_CAPABILITY_PATCH_BOT),
    ) {
        (true, true) => format!(
            "\nPass these exact route aliases in `{KERNEL_CAPABILITY_SPAWN}` or `{KERNEL_CAPABILITY_PATCH_BOT}` (`model`) to choose a Bot's model:"
        ),
        (true, false) => format!(
            "\nPass these exact route aliases in `{KERNEL_CAPABILITY_SPAWN}` (`model`) to choose a Bot's model:"
        ),
        (false, true) => format!(
            "\nPass these exact route aliases in `{KERNEL_CAPABILITY_PATCH_BOT}` (`model`) to choose a Bot's model:"
        ),
        (false, false) => return None,
    };
    let mut out = format!("# Available Bot Model Routes{guidance}");
    for (alias, spec) in model_routes {
        out.push_str("\n- ");
        out.push_str(alias);
        if let Some(s) = spec {
            let _ = write!(out, ": {}/{}", s.vendor, s.id);
            match s.supports_reasoning {
                Some(true) => out.push_str(" (reasoning: yes)"),
                Some(false) => out.push_str(" (reasoning: no)"),
                None => {}
            }
        }
    }
    Some(Part::text(out))
}

/// Renders the blob forwarding and/or `read_blob` protocol rule strictly from `surface`.
///
/// Decouples blob forwarding (`blobs: ["<blob_id>", ...]`) from `read_blob` so a caller allowed to
/// forward blobs without `read_blob` still receives forwarding guidance, and vice versa.
#[must_use]
pub(crate) fn render_blob_rule(
    surface: &TurnSurface,
    forward_candidates: &[&str],
) -> Option<String> {
    let forwarders: Vec<String> = forward_candidates
        .iter()
        .copied()
        .filter(|cap| surface.has_capability(cap))
        .map(|cap| format!("`{cap}`"))
        .collect();
    let can_read = surface.has_capability(KERNEL_CAPABILITY_READ_BLOB);
    match (forwarders.is_empty(), can_read) {
        (true, false) => None,
        (true, true) => Some(format!(
            "Call `{KERNEL_CAPABILITY_READ_BLOB}` to read UTF-8 slices or reload pruned/referenced media blobs."
        )),
        (false, false) => Some(format!(
            "Forward media or file blobs in {} via `blobs` (pass existing blob IDs; never paste bare blob IDs as text alone).",
            forwarders.join(", ")
        )),
        (false, true) => Some(format!(
            "Forward media or file blobs in {} via `blobs` (pass existing blob IDs; never paste bare blob IDs as text alone); call `{KERNEL_CAPABILITY_READ_BLOB}` to read UTF-8 slices or reload pruned/referenced media blobs.",
            forwarders.join(", ")
        )),
    }
}

/// Returns whether at least one non-empty [`StaticSlot`] fits within `max_static_bytes`.
#[must_use]
pub(crate) fn has_rendered_static_slots(
    static_slots: &[StaticSlot],
    max_static_bytes: usize,
) -> bool {
    static_slots.iter().any(|slot| {
        let len = slot.content.trim().len();
        len > 0 && len <= max_static_bytes
    })
}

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
            let source_kind = if pass_ext { "extension" } else { "operator" };
            system.push(Part::text(format!(
                "<static_slot id=\"{}\" source=\"{source_kind}\">\n{text}\n</static_slot>",
                slot.slot_id
            )));
        }
    }
}
