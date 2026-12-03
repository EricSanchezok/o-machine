// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground 4-zone physical `Context` projection (`Zone 0` static protocol & `claim`s,
//! `Zone 1` summary, `Zone 2` `Timeline::Foreground` history, and `Zone 3` dynamic/live tail).

use std::sync::Arc;

use proto::event::{Event, EventKind, Part, Source};
use serde_json::json;

use crate::capability::GroupClaim;
use crate::error::Result;
use crate::foreground::compactor::ForegroundCompaction;
use crate::oracle::{Context, ModelSpec};
use crate::runtime::{
    ContextHook, DynamicInjector, HookTarget, HookView, StaticSlot, align_context_items,
};
use crate::store::{BotSummary, EventStore, Timeline, load_uncompacted_events};

/// Compile-time neutral core protocol anchored in `Foreground Zone 0A`.
pub(crate) const FOREGROUND_KERNEL_PROTOCOL: &str = "\
# O-Machine Foreground Protocol
1. You are the singleton Foreground stream of consciousness orchestrating multi-channel interactions and specialist Bots.
2. Outward messages to external human channels MUST explicitly invoke `send` (`target`, `parts`). Plain assistant text without `send` remains private internal thought on `Timeline::Foreground`.
3. Delegate specialized or multi-step work to persistent Bots: `spawn` when no suitable Bot exists in the live `bots` roster, `talk` to assign tasks or follow up, `stop` to interrupt an active run, `close` to retire a finished Bot, and `query_bots` to search beyond the 64-slot live roster.
4. Incoming user inputs carry `[source: <id> (<kind>)]`; Bot reports carry `[from: bot:<id> (<name>)]`.";

/// Input bundle for [`build_foreground_context`].
pub(crate) struct ForegroundContextBuild<'a> {
    pub(crate) model: &'a ModelSpec,
    pub(crate) bot_claims: &'a [GroupClaim],
    pub(crate) static_slots: &'a [StaticSlot],
    pub(crate) max_static_bytes: usize,
    pub(crate) compaction: Option<&'a ForegroundCompaction>,
    pub(crate) turn_start_id: u64,
    pub(crate) initial_events: &'a [Event],
    pub(crate) hooks: &'a [Arc<dyn ContextHook>],
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) active_sources: &'a [Source],
    pub(crate) bots_roster: &'a [BotSummary],
    pub(crate) now_ms: i64,
    pub(crate) events: &'a dyn EventStore,
}

/// Projects Foreground's 4-zone, 7-slot [`Context`].
pub(crate) async fn build_foreground_context(
    params: ForegroundContextBuild<'_>,
) -> Result<Context> {
    let system = build_fg_system_zone(
        params.bot_claims,
        params.static_slots,
        params.max_static_bytes,
    );

    let mut items = Vec::new();

    if let Some(comp) = params.compaction
        && comp.compacted_through_id > 0
        && !comp.summary.trim().is_empty()
    {
        items.push(EventKind::User {
            parts: vec![Part::text(format!(
                "<archived_history_summary>\n{}\n</archived_history_summary>",
                comp.summary.trim()
            ))],
        });
    }

    let since_id = params.compaction.map_or(0, |c| c.compacted_through_id);
    let history = load_uncompacted_events(params.events, Timeline::Foreground, since_id).await?;

    for ev in history {
        if ev.id >= params.turn_start_id {
            break;
        }
        items.push(project_fg_event(ev));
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
    let view = HookView {
        target: HookTarget::Foreground,
        model: params.model,
        trigger_parts: &trigger_parts,
        now_ms: params.now_ms,
    };
    for hook in params.hooks {
        hook.inject(&view, &mut injector).await?;
    }
    let dynamic_parts = injector.into_parts();
    if !dynamic_parts.is_empty() {
        items.push(EventKind::User {
            parts: dynamic_parts,
        });
    }

    let snapshot_json = json!({
        "now_ms": params.now_ms,
        "active_sources": params.active_sources,
        "bots": params.bots_roster,
    });
    items.push(EventKind::User {
        parts: vec![Part::text(format!(
            "<runtime_snapshot>\n{snapshot_json}\n</runtime_snapshot>"
        ))],
    });

    for ev in params.initial_events {
        items.push(project_fg_event(ev.clone()));
    }

    align_context_items(&mut items);
    Ok(Context { system, items })
}

/// Rebuilds Foreground `ctx.items` in-place after synchronous emergency compaction updates `compaction`.
pub(crate) async fn rebuild_foreground_items_after_compaction(
    items: &mut Vec<EventKind>,
    compaction: &ForegroundCompaction,
    events: &dyn EventStore,
) -> Result<()> {
    let remaining = load_uncompacted_events(
        events,
        Timeline::Foreground,
        compaction.compacted_through_id,
    )
    .await?;
    items.clear();
    if compaction.compacted_through_id > 0 && !compaction.summary.trim().is_empty() {
        items.push(EventKind::User {
            parts: vec![Part::text(format!(
                "<archived_history_summary>\n{}\n</archived_history_summary>",
                compaction.summary.trim()
            ))],
        });
    }
    for ev in remaining {
        items.push(project_fg_event(ev));
    }
    align_context_items(items);
    Ok(())
}

fn build_fg_system_zone(
    bot_claims: &[GroupClaim],
    static_slots: &[StaticSlot],
    max_static_bytes: usize,
) -> Vec<Part> {
    let mut system = vec![Part::text(FOREGROUND_KERNEL_PROTOCOL)];

    if !bot_claims.is_empty() {
        let mut claims_block = String::from("# Delegatable Bot Capability Groups");
        for item in bot_claims {
            claims_block.push_str("\n- ");
            claims_block.push_str(&item.group);
            claims_block.push_str(": ");
            claims_block.push_str(&item.claim);
        }
        system.push(Part::text(claims_block));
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

fn project_fg_event(ev: Event) -> EventKind {
    match ev.kind {
        EventKind::Assistant(mut turn) if ev.interrupted => {
            turn.parts.push(Part::text("[interrupted]"));
            EventKind::Assistant(turn)
        }
        other => other,
    }
}
