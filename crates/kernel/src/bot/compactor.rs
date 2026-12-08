// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Step-synchronous `Bot` rolling compactor producing a single factual `compacted_summary`
//! while deterministically preserving `BotRecord.anchor` (the latest `User` message).

use serde_json::json;

use crate::bot::context::rebuild_bot_items_after_compaction;
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::oracle::{Context, GenerateRequest, InferCaller};
use crate::runtime::{
    archive_transcript_budget, exceeds_compaction_watermark, format_archive_transcript,
    select_bot_cut,
};
use crate::store::{BlobStore, BotRecord, BotStore, EventStore, Timeline, load_uncompacted_events};
use crate::telemetry::{Telemetry, TelemetryEntry, Usage};

const BOT_COMPACTOR_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/bot_compactor_system.md").trim_ascii();

/// Dependencies for [`maybe_compact_bot`] and [`compact_bot_now`].
pub(crate) struct BotCompactionDeps<'a> {
    pub(crate) model: &'a str,
    pub(crate) max_context_tokens: usize,
    pub(crate) watermark_pct: u8,
    pub(crate) min_recent_steps: usize,
    pub(crate) media_pruned_through_id: u64,
    pub(crate) infer: &'a InferCaller,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) bots: &'a dyn BotStore,
    pub(crate) blobs: &'a dyn BlobStore,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Checks whether `usage` crossed the `Bot`'s soft context watermark; if so, synchronously
/// summarizes older steps into `record.compacted_summary`, persists `record`, and rebuilds `ctx.items`.
pub(crate) async fn maybe_compact_bot(
    deps: BotCompactionDeps<'_>,
    record: &mut BotRecord,
    usage: &Usage,
    ctx: &mut Context,
    cancel: &CancelToken,
) -> Result<bool> {
    if !exceeds_compaction_watermark(
        usage.total_context_tokens(),
        deps.max_context_tokens,
        deps.watermark_pct,
    ) {
        return Ok(false);
    }
    compact_bot_now(deps, record, ctx, cancel).await
}

/// Synchronously compacts older steps on `Timeline::Bot(record.id)` into `record.compacted_summary`
/// regardless of watermark (used by both proactive compaction and Stage-1 `ContextOverflow` recovery).
pub(crate) async fn compact_bot_now(
    deps: BotCompactionDeps<'_>,
    record: &mut BotRecord,
    ctx: &mut Context,
    cancel: &CancelToken,
) -> Result<bool> {
    let history = load_uncompacted_events(
        deps.events,
        Timeline::Bot(record.id.as_str()),
        record.compacted_through_id,
    )
    .await?;

    let Some((cut_event_id, cut_len)) = select_bot_cut(&history, deps.min_recent_steps) else {
        return Ok(false);
    };

    let prompt = format_archive_transcript(
        record.compacted_summary.as_deref(),
        &history[..cut_len],
        archive_transcript_budget(deps.max_context_tokens),
    );
    let caller = format!("kernel:bot_compactor:{}", record.id);
    let summary = deps
        .infer
        .generate_text(
            GenerateRequest::prompt(&caller, deps.model, BOT_COMPACTOR_SYSTEM_PROMPT, prompt),
            cancel,
        )
        .await?;

    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }

    let previous_cursor = record.compacted_through_id;
    let now = deps.clock.now_ms();
    let applied = deps
        .bots
        .update_compaction(&record.id, cut_event_id, trimmed, now)
        .await?;
    if !applied {
        return Ok(false);
    }

    record.compacted_through_id = cut_event_id;
    record.compacted_summary = Some(trimmed.to_owned());
    record.updated_at = record.updated_at.max(now);

    rebuild_bot_items_after_compaction(
        &mut ctx.items,
        record,
        &history[cut_len..],
        deps.media_pruned_through_id,
        deps.blobs,
    )
    .await;

    deps.telemetry.record(TelemetryEntry::Trace {
        kind: "bot.compacted".to_owned(),
        payload: json!({
            "bot_id": record.id,
            "previous_cursor": previous_cursor,
            "compacted_through_id": cut_event_id,
            "archived_events": cut_len,
        }),
        created_at: now,
    });
    Ok(true)
}
