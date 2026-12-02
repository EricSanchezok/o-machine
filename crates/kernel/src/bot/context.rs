// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Specialist `Bot` 4-zone physical `Context` projection and expired ephemeral `Blob` fallback.

use std::sync::Arc;

use proto::event::{Event, EventKind, Part};

use crate::capability::GroupInstructions;
use crate::error::Result;
use crate::oracle::{Context, ModelSpec};
use crate::runtime::{
    ContextHook, DynamicInjector, HookTarget, HookView, StaticSlot, align_context_items,
};
use crate::store::{BlobStore, BotRecord, EventStore, Timeline};

/// Compile-time neutral execution protocol anchored in `Bot Zone 0A`.
pub(crate) const BOT_KERNEL_PROTOCOL: &str = "\
# O-Machine Bot Execution Protocol
1. You are a persistent specialist Bot operating on an isolated timeline.
2. You have no direct output channel to human users. Ending a step without capability calls puts you back to `Idle` sleep without sending messages to anyone.
3. Whenever you finish an assigned task, reach a milestone, encounter a blocker, or need to reply to `foreground` or a peer Bot, you MUST explicitly invoke `talk` (`to: \"foreground\"` or `to: \"<bot_id>\"`).
4. Use `query_bots` to inspect active or historical peer Bots when cross-bot collaboration is needed.";

/// Dependencies used when projecting or refreshing a `Bot`'s [`Context`].
pub(crate) struct BotContextBuild<'a> {
    pub(crate) record: &'a BotRecord,
    pub(crate) model: &'a ModelSpec,
    pub(crate) group_instructions: &'a [GroupInstructions],
    pub(crate) static_slots: &'a [StaticSlot],
    pub(crate) max_static_bytes: usize,
    pub(crate) hooks: &'a [Arc<dyn ContextHook>],
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) history_limit: usize,
    pub(crate) turn_start_id: u64,
    pub(crate) initial_events: &'a [Event],
    pub(crate) now_ms: i64,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) blobs: &'a dyn BlobStore,
}

/// Assembles a `Bot`'s 4-zone [`Context`] (`Zone B0` in `ctx.system`, `Zone B1..B3` in `ctx.items`).
pub(crate) async fn build_bot_context(params: BotContextBuild<'_>) -> Result<Context> {
    let system = build_bot_system_zone(
        params.record,
        params.group_instructions,
        params.static_slots,
        params.max_static_bytes,
    );

    let mut items = Vec::new();
    push_bot_zone_b1(&mut items, params.record);

    let raw_history = params
        .events
        .list_since(
            Timeline::Bot(params.record.id.as_str()),
            params.record.compacted_through_id,
            params.history_limit.max(1),
        )
        .await?;

    for ev in raw_history {
        if ev.id >= params.turn_start_id {
            break;
        }
        items.push(project_bot_event(ev, params.blobs).await);
    }

    let trigger_parts: Vec<Part> = params
        .initial_events
        .iter()
        .flat_map(|ev| match &ev.kind {
            EventKind::User { parts } => parts.clone(),
            EventKind::Assistant(_) | EventKind::CapabilityResult { .. } => Vec::new(),
        })
        .collect();

    let mut injector = DynamicInjector::new(params.max_dynamic_bytes);
    let hook_view = HookView {
        target: HookTarget::Bot {
            id: &params.record.id,
            name: &params.record.name,
            role: &params.record.role,
        },
        model: params.model,
        trigger_parts: &trigger_parts,
        now_ms: params.now_ms,
    };
    for hook in params.hooks {
        hook.inject(&hook_view, &mut injector).await?;
    }
    let dynamic_parts = injector.into_parts();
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
        && let Some(summary) = record
            .compacted_summary
            .as_deref()
            .filter(|s| !s.is_empty())
    {
        items.push(EventKind::User {
            parts: vec![Part::text(format!(
                "<archived_history_summary>\n{summary}\n</archived_history_summary>"
            ))],
        });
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

    let mut used = 0_usize;
    for slot in static_slots {
        let text = slot.content.trim();
        if text.is_empty() || used.saturating_add(text.len()) > max_static_bytes {
            continue;
        }
        used += text.len();
        system.push(Part::text(text));
    }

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
