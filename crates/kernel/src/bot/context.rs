// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Specialist `Bot` 4-zone physical `Context` projection and expired ephemeral `Blob` fallback.

use proto::event::{Event, EventKind, Part};
use proto::skill::SkillSummary;

use crate::cancel::CancelToken;
use crate::capability::GroupInstructions;
use crate::clock::Clock;
use crate::error::Result;
use crate::hook::{Actor, BeforeInferParams, HookRegistry, run_before_infer};
use crate::oracle::{Context, ModelSpec};
use crate::runtime::{
    StaticSlot, align_context_items, append_static_slots, archived_summary_event,
};
use crate::store::{BlobStore, BotRecord, EventStore, Timeline, load_uncompacted_events};
use crate::telemetry::Telemetry;

/// Compile-time neutral execution protocol anchored in `Bot Zone B0A`.
pub(crate) const BOT_KERNEL_PROTOCOL: &str =
    include_str!("../../prompts/bot_kernel_protocol.md").trim_ascii();

/// Dependencies used when projecting or refreshing a `Bot`'s [`Context`].
pub(crate) struct BotContextBuild<'a> {
    pub(crate) record: &'a BotRecord,
    pub(crate) model: &'a ModelSpec,
    pub(crate) group_instructions: &'a [GroupInstructions],
    pub(crate) skills: &'a [SkillSummary],
    pub(crate) static_slots: &'a [StaticSlot],
    pub(crate) max_static_bytes: usize,
    pub(crate) hooks: &'a HookRegistry,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) turn_start_id: u64,
    pub(crate) initial_events: &'a [Event],
    pub(crate) now_ms: i64,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) blobs: &'a dyn BlobStore,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Assembles a `Bot`'s 4-zone [`Context`] (`Zone B0` in `ctx.system`, `Zone B1..B3` in `ctx.items`).
pub(crate) async fn build_bot_context(params: BotContextBuild<'_>) -> Result<Context> {
    let filtered_slots: Vec<StaticSlot>;
    let static_slots = if params.record.policy.is_unrestricted_static_slots() {
        params.static_slots
    } else {
        filtered_slots = params
            .static_slots
            .iter()
            .filter(|slot| params.record.policy.allows_static_slot(&slot.slot_id))
            .cloned()
            .collect();
        filtered_slots.as_slice()
    };
    let system = build_bot_system_zone(
        params.record,
        params.group_instructions,
        params.skills,
        static_slots,
        params.max_static_bytes,
    );

    let mut items = Vec::new();
    push_bot_zone_b1(&mut items, params.record);

    let raw_history = load_uncompacted_events(
        params.events,
        Timeline::Bot(params.record.id.as_str()),
        params.record.compacted_through_id,
    )
    .await?;

    for ev in raw_history {
        if ev.id >= params.turn_start_id {
            break;
        }
        items.push(project_bot_event(ev, params.blobs).await);
    }

    let dynamic_parts = run_before_infer(
        params.hooks,
        BeforeInferParams {
            actor: Actor::Bot {
                id: params.record.id.clone(),
                name: params.record.name.clone(),
                role: Some(params.record.role.clone()),
                hop: 0,
            },
            policy: Some(&params.record.policy),
            model_id: &params.model.id,
            initial_events: params.initial_events,
            max_dynamic_bytes: params.max_dynamic_bytes,
            now_ms: params.now_ms,
            cancel: params.cancel,
            telemetry: params.telemetry,
            clock: params.clock,
        },
    )
    .await;
    if !dynamic_parts.is_empty() {
        items.push(EventKind::User {
            parts: dynamic_parts,
        });
    }

    for ev in params.initial_events {
        items.push(project_bot_event(ev.clone(), params.blobs).await);
    }

    align_context_items(&mut items);
    Ok(Context { system, items })
}

/// Rebuilds `ctx.items` in-place after step-synchronous compaction updates `record`.
pub(crate) async fn rebuild_bot_items_after_compaction(
    items: &mut Vec<EventKind>,
    record: &BotRecord,
    remaining_events: &[Event],
    blobs: &dyn BlobStore,
) {
    items.clear();
    push_bot_zone_b1(items, record);
    for ev in remaining_events {
        items.push(project_bot_event(ev.clone(), blobs).await);
    }
    align_context_items(items);
}

fn push_bot_zone_b1(items: &mut Vec<EventKind>, record: &BotRecord) {
    if record.compacted_through_id > 0
        && let Some(summary) = record.compacted_summary.as_deref()
        && let Some(summary_item) = archived_summary_event(summary)
    {
        items.push(summary_item);
    }

    if let Some(anchor) = &record.anchor
        && record.compacted_through_id >= anchor.event_id
        && !anchor.parts.is_empty()
    {
        items.push(EventKind::User {
            parts: anchor.parts.clone(),
        });
    }
}

fn build_bot_system_zone(
    record: &BotRecord,
    group_instructions: &[GroupInstructions],
    skills: &[SkillSummary],
    static_slots: &[StaticSlot],
    max_static_bytes: usize,
) -> Vec<Part> {
    let mut system = vec![Part::text(BOT_KERNEL_PROTOCOL)];

    let mut identity = format!(
        "# Bot Identity\n- id: {}\n- name: {}\n- role: {}",
        record.id, record.name, record.role
    );
    if let Some(extra) = record
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        identity.push_str("\n\n## Instructions\n");
        identity.push_str(extra);
    }
    system.push(Part::text(identity));

    if !group_instructions.is_empty() {
        let mut manual = String::from("# Capability Group Instructions");
        for item in group_instructions {
            manual.push_str("\n## Group: ");
            manual.push_str(&item.group);
            manual.push('\n');
            manual.push_str(&item.instructions);
        }
        system.push(Part::text(manual));
    }

    if !skills.is_empty() {
        let mut block = String::from(
            "# Available Skills\nWhen workspace is available, synced skill files live under `$OMACHINE_SKILLS_DIR/<name>/`; otherwise call `read_skill` to inspect `SKILL.md` or nested files.",
        );
        for item in skills {
            block.push_str("\n- ");
            block.push_str(&item.name);
            block.push_str(": ");
            block.push_str(&item.description);
        }
        system.push(Part::text(block));
    }

    append_static_slots(&mut system, static_slots, max_static_bytes);

    system
}

async fn project_bot_event(ev: Event, blobs: &dyn BlobStore) -> EventKind {
    match ev.kind {
        EventKind::User { parts } => EventKind::User {
            parts: sanitize_ephemeral_blobs(parts, blobs).await,
        },
        EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } => EventKind::CapabilityResult {
            call_id,
            parts: sanitize_ephemeral_blobs(parts, blobs).await,
            is_error,
        },
        EventKind::Assistant(mut turn) => {
            turn.parts = sanitize_ephemeral_blobs(turn.parts, blobs).await;
            if ev.interrupted {
                turn.parts.push(Part::text("[interrupted]"));
            }
            EventKind::Assistant(turn)
        }
    }
}

async fn sanitize_ephemeral_blobs(parts: Vec<Part>, blobs: &dyn BlobStore) -> Vec<Part> {
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            Part::Blob { id, mime, name } => {
                if blobs.head(&id).await.is_ok() {
                    out.push(Part::Blob { id, mime, name });
                } else {
                    out.push(Part::text(format!("[ephemeral blob expired: {id}]")));
                }
            }
            other => out.push(other),
        }
    }
    out
}
