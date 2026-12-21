// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Specialist `Bot` 4-zone physical `Context` projection and expired ephemeral `Blob` fallback.

use std::collections::BTreeMap;
use std::sync::Arc;

use proto::event::{Event, EventKind, Part, Source};
use serde_json::json;

use crate::bot::prompt::compose_bot_system;
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::hook::{Actor, BeforeInferParams, HookRegistry, run_before_infer};
use crate::oracle::{Context, ModelSpec};
use crate::runtime::{
    TurnSurface, advance_cold_media_watermark, align_context_items, archived_summary_event,
    prune_event_media,
};
use crate::store::{BlobStore, BotRecord, EventStore, Timeline, load_uncompacted_events};
use crate::telemetry::Telemetry;

/// Dependencies used when projecting a `Bot`'s full [`Context`] at Turn start.
pub(crate) struct BotContextBuild<'a> {
    pub(crate) record: &'a BotRecord,
    pub(crate) bot_labels: &'a Arc<BTreeMap<String, String>>,
    pub(crate) actor: Actor,
    pub(crate) model: &'a ModelSpec,
    pub(crate) surface: &'a TurnSurface,
    pub(crate) hooks: &'a HookRegistry,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) media_pruned_through_id: u64,
    pub(crate) media_cache_ttl_ms: i64,
    pub(crate) media_keep_recent_turns: usize,
    pub(crate) turn_id: u64,
    pub(crate) turn_start_id: u64,
    pub(crate) initial_events: &'a [Event],
    pub(crate) now_ms: i64,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) blobs: &'a dyn BlobStore,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Dependencies for single-track `Bot` `ctx.items` projection (shared by Turn start and
/// mid-turn post-compaction rebuilds).
pub(crate) struct BotItemsProjection<'a> {
    pub(crate) record: &'a BotRecord,
    pub(crate) bot_labels: &'a Arc<BTreeMap<String, String>>,
    pub(crate) actor: Actor,
    pub(crate) model_id: &'a str,
    pub(crate) turn_id: u64,
    pub(crate) turn_start_id: u64,
    pub(crate) trigger_events: &'a [Event],
    pub(crate) uncompacted_events: &'a [Event],
    pub(crate) media_pruned_through_id: u64,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) now_ms: i64,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) hooks: &'a HookRegistry,
    pub(crate) blobs: &'a dyn BlobStore,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Assembles a `Bot`'s 4-zone [`Context`] (`Zone B0` in `ctx.system`, `Zone B1..B3` in `ctx.items`)
/// from `params.surface` and returns the updated monotonic `media_pruned_through_id` watermark.
pub(crate) async fn build_bot_context(params: BotContextBuild<'_>) -> Result<(Context, u64)> {
    let system = compose_bot_system(params.record, params.surface);

    let uncompacted = load_uncompacted_events(
        params.events,
        Timeline::Bot(params.record.id.as_str()),
        params.record.compacted_through_id,
        None,
    )
    .await?;
    let split = uncompacted.partition_point(|ev| ev.id < params.turn_start_id);
    let next_watermark = advance_cold_media_watermark(
        &uncompacted[..split],
        params.media_pruned_through_id,
        params.now_ms,
        params.media_cache_ttl_ms,
        params.media_keep_recent_turns,
        true,
    );

    let items = project_bot_items(BotItemsProjection {
        record: params.record,
        bot_labels: params.bot_labels,
        actor: params.actor,
        model_id: &params.model.id,
        turn_id: params.turn_id,
        turn_start_id: params.turn_start_id,
        trigger_events: params.initial_events,
        uncompacted_events: &uncompacted,
        media_pruned_through_id: next_watermark,
        max_dynamic_bytes: params.max_dynamic_bytes,
        now_ms: params.now_ms,
        cancel: params.cancel,
        hooks: params.hooks,
        blobs: params.blobs,
        telemetry: params.telemetry,
        clock: params.clock,
    })
    .await;

    Ok((Context { system, items }, next_watermark))
}

/// Single-track projector assembling `Bot` `ctx.items` (`Zone B1` → pre-turn history → live
/// `BeforeInfer` `Zone 3A` → current-turn events → structural alignment) for both Turn start and
/// mid-turn post-compaction rebuilds.
pub(crate) async fn project_bot_items(params: BotItemsProjection<'_>) -> Vec<EventKind> {
    let mut items = Vec::new();
    push_bot_zone_b1(&mut items, params.record);

    let split = params
        .uncompacted_events
        .partition_point(|ev| ev.id < params.turn_start_id);
    let (before_turn, from_turn) = params.uncompacted_events.split_at(split);
    let protected_anchor_id = params.record.anchor.as_ref().map(|a| a.event_id);

    for ev in before_turn {
        let prune = params.media_pruned_through_id > 0
            && ev.id <= params.media_pruned_through_id
            && protected_anchor_id != Some(ev.id);
        items.push(project_bot_event(ev.clone(), prune, params.blobs).await);
    }

    let trigger_parts: Vec<Part> = params
        .trigger_events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::User { parts } => Some(parts.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    let trigger_sources: Vec<Source> = params
        .trigger_events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::User { .. } => ev.source.clone(),
            _ => None,
        })
        .collect();
    let dynamic_parts = run_before_infer(
        params.hooks,
        BeforeInferParams {
            actor: params.actor,
            policy: Some(&params.record.policy),
            bot_labels: params.bot_labels,
            model_id: params.model_id,
            turn_id: Some(params.turn_id),
            trigger_parts,
            trigger_sources,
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
        "now_utc": proto::time::format_utc_rfc3339_with_weekday(params.now_ms),
    });
    items.push(EventKind::User {
        parts: vec![Part::text(format!(
            "<runtime_snapshot>\n{snapshot_json}\n</runtime_snapshot>"
        ))],
    });

    for ev in from_turn {
        let prune = params.media_pruned_through_id > 0
            && ev.id <= params.media_pruned_through_id
            && protected_anchor_id != Some(ev.id);
        items.push(project_bot_event(ev.clone(), prune, params.blobs).await);
    }

    align_context_items(&mut items);
    items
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
            parts: wrap_task_anchor_parts(&anchor.parts),
        });
    }
}

fn wrap_task_anchor_parts(parts: &[Part]) -> Vec<Part> {
    if let [Part::Text { text }] = parts {
        return vec![Part::text(format!("<task_anchor>\n{text}\n</task_anchor>"))];
    }
    let mut wrapped = Vec::with_capacity(parts.len() + 2);
    wrapped.push(Part::text("<task_anchor>"));
    wrapped.extend(parts.iter().cloned());
    wrapped.push(Part::text("</task_anchor>"));
    wrapped
}

async fn project_bot_event(ev: Event, prune_media: bool, blobs: &dyn BlobStore) -> EventKind {
    let kind = if prune_media {
        prune_event_media(ev.kind)
    } else {
        ev.kind
    };
    match kind {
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
