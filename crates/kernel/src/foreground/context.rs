// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground 4-zone physical `Context` projection (`Zone 0` static protocol & `claim`s,
//! `Zone 1` summary, `Zone 2` `Timeline::Foreground` history, and `Zone 3` dynamic/live tail).

use proto::event::{Event, EventKind, Part, Source};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::foreground::compactor::ForegroundCompaction;
use crate::foreground::prompt::compose_foreground_system;
use crate::hook::{Actor, BeforeInferParams, HookRegistry, empty_bot_labels, run_before_infer};
use crate::oracle::{Context, ModelSpec};
use crate::runtime::{
    TurnSurface, advance_cold_media_watermark, align_context_items, archived_summary_event,
    prune_event_media,
};
use crate::store::{BotSummary, EventStore, Timeline, load_uncompacted_events};
use crate::telemetry::Telemetry;

/// Input bundle for [`build_foreground_context`].
pub(crate) struct ForegroundContextBuild<'a> {
    pub(crate) model: &'a ModelSpec,
    pub(crate) surface: &'a TurnSurface,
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

/// Input bundle for single-track Foreground `ctx.items` projection (shared by Turn start and
/// Stage-1 `emergency_compact` rebuilds).
pub(crate) struct ForegroundItemsProjection<'a> {
    pub(crate) compaction: Option<&'a ForegroundCompaction>,
    pub(crate) model_id: &'a str,
    pub(crate) turn_start_id: u64,
    pub(crate) trigger_events: &'a [Event],
    pub(crate) uncompacted_events: &'a [Event],
    pub(crate) media_pruned_through_id: u64,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) active_sources: &'a [Source],
    pub(crate) bots_roster: &'a [BotSummary],
    pub(crate) now_ms: i64,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) hooks: &'a HookRegistry,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Projects Foreground's 4-zone [`Context`] from `params.surface` and returns the updated
/// monotonic `media_pruned_through_id` watermark.
pub(crate) async fn build_foreground_context(
    params: ForegroundContextBuild<'_>,
) -> Result<(Context, u64)> {
    let system = compose_foreground_system(params.surface);

    let since_id = params.compaction.map_or(0, |c| c.compacted_through_id);
    let uncompacted =
        load_uncompacted_events(params.events, Timeline::Foreground, since_id).await?;
    let split = uncompacted.partition_point(|ev| ev.id < params.turn_start_id);
    let next_watermark = advance_cold_media_watermark(
        &uncompacted[..split],
        params.media_pruned_through_id,
        params.now_ms,
        params.media_cache_ttl_ms,
        params.media_keep_recent_turns,
        false,
    );

    let items = project_foreground_items(ForegroundItemsProjection {
        compaction: params.compaction,
        model_id: &params.model.id,
        turn_start_id: params.turn_start_id,
        trigger_events: params.initial_events,
        uncompacted_events: &uncompacted,
        media_pruned_through_id: next_watermark,
        max_dynamic_bytes: params.max_dynamic_bytes,
        active_sources: params.active_sources,
        bots_roster: params.bots_roster,
        now_ms: params.now_ms,
        cancel: params.cancel,
        hooks: params.hooks,
        telemetry: params.telemetry,
        clock: params.clock,
    })
    .await;

    Ok((Context { system, items }, next_watermark))
}

/// Single-track projector assembling Foreground `ctx.items` (`Zone 1` → pre-turn history → live
/// `BeforeInfer` `Zone 3A` → `<runtime_snapshot>` → current-turn events → structural alignment)
/// for both Turn start and Stage-1 `emergency_compact` rebuilds.
pub(crate) async fn project_foreground_items(
    params: ForegroundItemsProjection<'_>,
) -> Vec<EventKind> {
    let mut items = Vec::new();

    if let Some(comp) = params.compaction
        && comp.compacted_through_id > 0
        && let Some(summary_item) = archived_summary_event(&comp.summary)
    {
        items.push(summary_item);
    }

    let split = params
        .uncompacted_events
        .partition_point(|ev| ev.id < params.turn_start_id);
    let (before_turn, from_turn) = params.uncompacted_events.split_at(split);

    for ev in before_turn {
        items.push(project_foreground_event(
            ev.clone(),
            params.media_pruned_through_id,
        ));
    }

    let dynamic_parts = run_before_infer(
        params.hooks,
        BeforeInferParams {
            actor: Actor::Foreground,
            policy: None,
            bot_labels: empty_bot_labels(),
            model_id: params.model_id,
            initial_events: params.trigger_events,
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

    let bots_view: Vec<serde_json::Value> = params
        .bots_roster
        .iter()
        .map(|bot| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_owned(), json!(bot.id));
            if let Some(owner) = &bot.owner {
                obj.insert("owner".to_owned(), json!(owner));
            }
            obj.insert("name".to_owned(), json!(bot.name));
            obj.insert("role".to_owned(), json!(bot.role));
            if let Some(model) = &bot.model {
                obj.insert("model".to_owned(), json!(model));
            }
            if let Some(effort) = bot.reasoning_effort {
                obj.insert("reasoning_effort".to_owned(), json!(effort));
            }
            if !bot.labels.is_empty() {
                obj.insert("labels".to_owned(), json!(bot.labels));
            }
            obj.insert("status".to_owned(), json!(bot.status));
            if let Some(note) = &bot.status_note {
                obj.insert("status_note".to_owned(), json!(note));
            }
            obj.insert(
                "updated_at_utc".to_owned(),
                json!(proto::time::format_utc_rfc3339(bot.updated_at)),
            );
            serde_json::Value::Object(obj)
        })
        .collect();
    let snapshot_json = json!({
        "now_utc": proto::time::format_utc_rfc3339_with_weekday(params.now_ms),
        "active_sources": params.active_sources,
        "bots": bots_view,
    });
    items.push(EventKind::User {
        parts: vec![Part::text(format!(
            "<runtime_snapshot>\n{snapshot_json}\n</runtime_snapshot>"
        ))],
    });

    for ev in from_turn {
        items.push(project_foreground_event(
            ev.clone(),
            params.media_pruned_through_id,
        ));
    }

    align_context_items(&mut items);
    items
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
