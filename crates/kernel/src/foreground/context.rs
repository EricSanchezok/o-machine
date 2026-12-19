// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground 4-zone physical `Context` projection (`Zone 0` static protocol & `claim`s,
//! `Zone 1` summary, `Zone 2` `Timeline::Foreground` history, and `Zone 3` dynamic/live tail).

use proto::control::{TimelineCompactReceipt, TimelineContextSnapshot, TimelineSurfaceSnapshot};
use proto::event::{Event, EventKind, Part, Source};
use proto::{Actor, ModelSlot};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::foreground::compactor::{ForegroundCompaction, ForegroundCompactor};
use crate::foreground::prompt::compose_foreground_system;
use crate::hook::{BeforeInferParams, HookRegistry, empty_bot_labels, run_before_infer};
use crate::oracle::{Context, ModelSpec, Oracle};
use crate::runtime::{
    LiveConfig, TurnSurface, advance_cold_media_watermark, align_context_items,
    archived_summary_event, compute_usage_pct, estimate_context_tokens, estimate_parts_tokens,
    flatten_parts_text, prune_event_media,
};
use crate::skill::SkillRegistry;
use crate::store::{BotSummary, EventStore, Timeline, load_uncompacted_events};
use crate::telemetry::Telemetry;

/// Immutable point-in-time snapshot of committed `Timeline::Foreground` state pinned by a
/// trajectory (`v_u`, `head_event_id`, and `Zone 1` compaction summary).
///
/// Capturing `compaction` strictly before `events.foreground_head()` guarantees
/// `compacted_through_id <= head_event_id` without acquiring a lock because compaction only folds
/// already-committed events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForegroundHistorySnapshot {
    /// Committed `foreground_commits.version` pinned by this snapshot (`0` when empty).
    pub version: u64,
    /// Highest committed `Event::id` on `Timeline::Foreground` visible to this snapshot (`0` when empty).
    pub head_event_id: u64,
    /// `Zone 1` archived compaction state active when the snapshot was captured.
    pub compaction: Option<ForegroundCompaction>,
}

/// Captures a lock-free consistent [`ForegroundHistorySnapshot`] by reading `Zone 1` compaction
/// strictly before reading [`EventStore::foreground_head`].
pub(crate) async fn capture_foreground_snapshot(
    events: &dyn EventStore,
    compactor: &ForegroundCompactor,
) -> Result<ForegroundHistorySnapshot> {
    let compaction = compactor.load().await?;
    let head = events.foreground_head().await?;
    Ok(ForegroundHistorySnapshot {
        version: head.version,
        head_event_id: head.last_event_id,
        compaction,
    })
}

/// Input bundle for [`build_foreground_context`].
pub(crate) struct ForegroundContextBuild<'a> {
    pub(crate) model: &'a ModelSpec,
    pub(crate) surface: &'a TurnSurface,
    pub(crate) snapshot: &'a ForegroundHistorySnapshot,
    pub(crate) media_pruned_through_id: u64,
    pub(crate) media_cache_ttl_ms: i64,
    pub(crate) media_keep_recent_turns: usize,
    pub(crate) turn_id: u64,
    pub(crate) trigger_parts: Vec<Part>,
    pub(crate) trigger_sources: Vec<Source>,
    pub(crate) pending_items: &'a [EventKind],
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
    pub(crate) committed_events: &'a [Event],
    pub(crate) turn_id: u64,
    pub(crate) trigger_parts: Vec<Part>,
    pub(crate) trigger_sources: Vec<Source>,
    pub(crate) pending_items: &'a [EventKind],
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

    let since_id = params
        .snapshot
        .compaction
        .as_ref()
        .map_or(0, |c| c.compacted_through_id);
    let committed = load_uncompacted_events(
        params.events,
        Timeline::Foreground,
        since_id,
        Some(params.snapshot.head_event_id),
    )
    .await?;
    let next_watermark = advance_cold_media_watermark(
        &committed,
        params.media_pruned_through_id,
        params.now_ms,
        params.media_cache_ttl_ms,
        params.media_keep_recent_turns,
        false,
    );

    let items = project_foreground_items(ForegroundItemsProjection {
        compaction: params.snapshot.compaction.as_ref(),
        model_id: &params.model.id,
        committed_events: &committed,
        turn_id: params.turn_id,
        trigger_parts: params.trigger_parts,
        trigger_sources: params.trigger_sources,
        pending_items: params.pending_items,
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

/// Single-track projector assembling Foreground `ctx.items` (`Zone 1` archived summary →
/// `Zone 2` committed snapshot events → `Zone 3A` live `BeforeInfer` + `<runtime_snapshot>` →
/// `Zone 3B` in-memory trajectory items → structural alignment) for both Turn start and Stage-1
/// `emergency_compact` rebuilds.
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

    for ev in params.committed_events {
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
            turn_id: Some(params.turn_id),
            trigger_parts: params.trigger_parts,
            trigger_sources: params.trigger_sources,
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
            obj.insert("mounted_groups".to_owned(), json!(bot.mounted_groups));
            if bot.mounted_skills != proto::MountedScope::All {
                obj.insert("mounted_skills".to_owned(), json!(bot.mounted_skills));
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

    items.extend(params.pending_items.iter().cloned());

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

/// Borrowed kernel subsystem references required to inspect or manually compact Foreground.
pub(crate) struct ForegroundInspectDeps<'a> {
    pub(crate) live_config: &'a LiveConfig,
    pub(crate) capabilities: &'a CapabilityRegistry,
    pub(crate) skills: &'a SkillRegistry,
    pub(crate) hooks: &'a HookRegistry,
    pub(crate) oracle: &'a dyn Oracle,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) compactor: &'a ForegroundCompactor,
}

/// Computes a read-only context occupancy snapshot for `Timeline::Foreground` (`timeline.context`).
pub(crate) async fn inspect_foreground_context(
    deps: &ForegroundInspectDeps<'_>,
    include_summary: bool,
) -> Result<TimelineContextSnapshot> {
    let cfg = deps.live_config.snapshot();
    let (default_model, default_effort) = cfg.resolve_slot(ModelSlot::Default);
    let model = default_model.to_owned();
    let max_context_tokens = deps
        .oracle
        .model(&model)
        .map(|spec| spec.max_context_tokens)
        .filter(|&n| n > 0);
    let surface = TurnSurface::for_foreground(deps.capabilities, deps.skills, deps.oracle, &cfg);
    let system = compose_foreground_system(&surface);
    let comp = deps.compactor.load().await?;
    let compacted_through_id = comp.as_ref().map_or(0, |c| c.compacted_through_id);
    let summary_ref = comp
        .as_ref()
        .filter(|c| c.compacted_through_id > 0)
        .map(|c| c.summary.as_str());
    let uncompacted = load_uncompacted_events(
        deps.events,
        Timeline::Foreground,
        compacted_through_id,
        None,
    )
    .await?;
    let estimated_tokens = estimate_context_tokens(&system, summary_ref, &uncompacted);
    let usage_pct = compute_usage_pct(estimated_tokens, max_context_tokens);
    let summary_bytes = summary_ref.map_or(0, str::len);
    Ok(TimelineContextSnapshot {
        timeline: "foreground".to_owned(),
        model,
        reasoning_effort: default_effort,
        estimated_tokens,
        max_context_tokens,
        usage_pct,
        uncompacted_events: uncompacted.len(),
        compacted_through_id,
        compacted_summary_bytes: summary_bytes,
        compacted_summary: if include_summary {
            summary_ref.map(str::to_owned)
        } else {
            None
        },
    })
}

/// Computes a read-only static `TurnSurface` snapshot for `Timeline::Foreground` (`timeline.surface`).
pub(crate) fn inspect_foreground_surface(
    deps: &ForegroundInspectDeps<'_>,
    include_prompt: bool,
) -> TimelineSurfaceSnapshot {
    let cfg = deps.live_config.snapshot();
    let surface = TurnSurface::for_foreground(deps.capabilities, deps.skills, deps.oracle, &cfg);
    let system = compose_foreground_system(&surface);
    let prompt_text = flatten_parts_text(&system);
    let static_prompt_bytes = prompt_text.len();
    let estimated_static_tokens = estimate_parts_tokens(&system);
    let capabilities = surface.summarize_capabilities();
    let cli_capabilities = surface.summarize_cli_capabilities();
    let static_slots = surface.summarize_slots();
    let model_routes = surface
        .model_routes
        .iter()
        .map(|(alias, _)| alias.clone())
        .collect();
    let hooks = deps.hooks.list_for_actor(None);
    let (default_model, default_effort) = cfg.resolve_slot(ModelSlot::Default);
    TimelineSurfaceSnapshot {
        timeline: "foreground".to_owned(),
        actor: Actor::Foreground,
        model: default_model.to_owned(),
        reasoning_effort: default_effort,
        capabilities,
        cli_capabilities,
        group_instructions_count: surface.group_instructions.len(),
        bot_claims: surface.bot_claims.to_vec(),
        skills: surface.skills,
        hooks,
        static_slots,
        model_routes,
        static_prompt_bytes,
        estimated_static_tokens,
        static_prompt: include_prompt.then_some(prompt_text),
    }
}

/// Executes Turn-boundary manual compaction for `Timeline::Foreground` under `tape_lock`
/// (`timeline.compact`).
pub(crate) async fn compact_foreground_locked(
    deps: &ForegroundInspectDeps<'_>,
    tape_lock: &tokio::sync::Mutex<()>,
    keep_recent: Option<usize>,
    instructions: Option<&str>,
    cancel: &CancelToken,
) -> Result<TimelineCompactReceipt> {
    let _tape_guard = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(KernelError::Cancelled),
        guard = tape_lock.lock() => guard,
    };
    let cfg = deps.live_config.snapshot();
    // History compaction intentionally discards reasoning effort per ADR 0021.
    let (default_model, _) = cfg.resolve_slot(ModelSlot::Default);
    let model = default_model.to_owned();
    let model_spec = deps
        .oracle
        .model(&model)
        .unwrap_or_else(|| ModelSpec::fallback(&model));
    let surface = TurnSurface::for_foreground(deps.capabilities, deps.skills, deps.oracle, &cfg);
    let system = compose_foreground_system(&surface);

    let before_comp = deps.compactor.load().await?;
    let prev_cursor = before_comp.as_ref().map_or(0, |c| c.compacted_through_id);
    let prev_summary = before_comp
        .as_ref()
        .filter(|c| c.compacted_through_id > 0)
        .map(|c| c.summary.as_str());
    let before_events =
        load_uncompacted_events(deps.events, Timeline::Foreground, prev_cursor, None).await?;
    let before_tokens = estimate_context_tokens(&system, prev_summary, &before_events);

    let min_recent_groups = keep_recent
        .unwrap_or(cfg.foreground_min_recent_groups)
        .max(1);
    let outcome = deps
        .compactor
        .compact_manual(
            &model,
            model_spec.max_context_tokens,
            min_recent_groups,
            instructions,
            cancel,
        )
        .await?;

    match outcome {
        Some((next, remaining)) => {
            let after_tokens =
                estimate_context_tokens(&system, Some(next.summary.as_str()), &remaining);
            Ok(TimelineCompactReceipt {
                timeline: "foreground".to_owned(),
                compacted: true,
                before_tokens,
                after_tokens,
                compacted_through_id: next.compacted_through_id,
                summary_bytes: next.summary.len(),
            })
        }
        None => Ok(TimelineCompactReceipt {
            timeline: "foreground".to_owned(),
            compacted: false,
            before_tokens,
            after_tokens: before_tokens,
            compacted_through_id: prev_cursor,
            summary_bytes: prev_summary.map_or(0, str::len),
        }),
    }
}
