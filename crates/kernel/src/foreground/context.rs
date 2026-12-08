// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground 4-zone physical `Context` projection (`Zone 0` static protocol & `claim`s,
//! `Zone 1` summary, `Zone 2` `Timeline::Foreground` history, and `Zone 3` dynamic/live tail).

use proto::event::{Event, EventKind, Part, Source};
use proto::skill::SkillSummary;
use serde_json::json;

use crate::cancel::CancelToken;
use crate::capability::GroupClaim;
use crate::clock::Clock;
use crate::error::Result;
use crate::foreground::compactor::ForegroundCompaction;
use crate::hook::{Actor, BeforeInferParams, HookRegistry, run_before_infer};
use crate::oracle::{Context, ModelSpec};
use crate::runtime::{
    StaticSlot, advance_cold_media_watermark, align_context_items, append_static_slots,
    archived_summary_event, prune_event_media,
};
use crate::store::{BotSummary, EventStore, Timeline, load_uncompacted_events};
use crate::telemetry::Telemetry;

/// Compile-time neutral core protocol anchored in `Foreground Zone 0A`.
pub(crate) const FOREGROUND_KERNEL_PROTOCOL: &str =
    include_str!("../../prompts/foreground_kernel_protocol.md").trim_ascii();

/// Input bundle for [`build_foreground_context`].
pub(crate) struct ForegroundContextBuild<'a> {
    pub(crate) model: &'a ModelSpec,
    pub(crate) bot_claims: &'a [GroupClaim],
    pub(crate) skills: &'a [SkillSummary],
    pub(crate) static_slots: &'a [StaticSlot],
    pub(crate) max_static_bytes: usize,
    pub(crate) compaction: Option<&'a ForegroundCompaction>,
    pub(crate) media_pruned_through_id: u64,
    pub(crate) media_cache_ttl_ms: i64,
    pub(crate) media_keep_recent_turns: usize,
    pub(crate) turn_start_id: u64,
    pub(crate) initial_events: &'a [Event],
    pub(crate) hooks: &'a HookRegistry,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) active_sources: &'a [Source],
    pub(crate) bots_roster: &'a [BotSummary],
    pub(crate) now_ms: i64,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Projects Foreground's 4-zone, 7-slot [`Context`] and returns the updated monotonic
/// `media_pruned_through_id` watermark.
pub(crate) async fn build_foreground_context(
    params: ForegroundContextBuild<'_>,
) -> Result<(Context, u64)> {
    let fg_slots: Vec<StaticSlot> = params
        .static_slots
        .iter()
        .filter(|slot| slot.exposure.allows_foreground())
        .cloned()
        .collect();
    let system = build_foreground_system_zone(
        params.bot_claims,
        params.skills,
        &fg_slots,
        params.max_static_bytes,
    );

    let mut items = Vec::new();

    if let Some(comp) = params.compaction
        && comp.compacted_through_id > 0
        && let Some(summary_item) = archived_summary_event(&comp.summary)
    {
        items.push(summary_item);
    }

    let since_id = params.compaction.map_or(0, |c| c.compacted_through_id);
    let history: Vec<Event> =
        load_uncompacted_events(params.events, Timeline::Foreground, since_id)
            .await?
            .into_iter()
            .take_while(|ev| ev.id < params.turn_start_id)
            .collect();

    let next_watermark = advance_cold_media_watermark(
        &history,
        params.media_pruned_through_id,
        params.now_ms,
        params.media_cache_ttl_ms,
        params.media_keep_recent_turns,
        false,
    );

    for ev in history {
        items.push(project_foreground_event(ev, next_watermark));
    }

    let dynamic_parts = run_before_infer(
        params.hooks,
        BeforeInferParams {
            actor: Actor::Foreground,
            policy: None,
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
        items.push(project_foreground_event(ev.clone(), 0));
    }

    align_context_items(&mut items);
    Ok((Context { system, items }, next_watermark))
}

/// Rebuilds Foreground `ctx.items` in-place after synchronous emergency compaction updates `compaction`.
pub(crate) async fn rebuild_foreground_items_after_compaction(
    items: &mut Vec<EventKind>,
    compaction: &ForegroundCompaction,
    media_pruned_through_id: u64,
    events: &dyn EventStore,
) -> Result<()> {
    let remaining = load_uncompacted_events(
        events,
        Timeline::Foreground,
        compaction.compacted_through_id,
    )
    .await?;
    items.clear();
    if compaction.compacted_through_id > 0
        && let Some(summary_item) = archived_summary_event(&compaction.summary)
    {
        items.push(summary_item);
    }
    for ev in remaining {
        items.push(project_foreground_event(ev, media_pruned_through_id));
    }
    align_context_items(items);
    Ok(())
}

fn build_foreground_system_zone(
    bot_claims: &[GroupClaim],
    skills: &[SkillSummary],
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

    if !skills.is_empty() {
        let mut skills_block = String::from("# Delegatable Bot Skills");
        for item in skills {
            skills_block.push_str("\n- ");
            skills_block.push_str(&item.name);
            skills_block.push_str(": ");
            skills_block.push_str(&item.description);
        }
        system.push(Part::text(skills_block));
    }

    append_static_slots(&mut system, static_slots, max_static_bytes);

    system
}

fn project_foreground_event(ev: Event, media_pruned_through_id: u64) -> EventKind {
    let id = ev.id;
    let kind = match ev.kind {
        EventKind::Assistant(mut turn) if ev.interrupted => {
            turn.parts.push(Part::text("[interrupted]"));
            EventKind::Assistant(turn)
        }
        other => other,
    };
    if media_pruned_through_id > 0 && id <= media_pruned_through_id {
        prune_event_media(kind)
    } else {
        kind
    }
}
