// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Step-synchronous `Bot` rolling compactor producing a single factual `compacted_summary`
//! while deterministically preserving `BotRecord.anchor` (the latest `User` message).

use std::fmt::Write as _;

use proto::event::{Event, EventKind, Part};
use serde_json::json;

use crate::bot::context::rebuild_bot_items_after_compaction;
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::oracle::{Context, GenerateRequest, InferCaller};
use crate::runtime::select_bot_cut;
use crate::store::{BlobStore, BotRecord, BotStore, EventStore, Timeline};
use crate::telemetry::{Telemetry, TelemetryEntry, Usage};

const BOT_COMPACTOR_SYSTEM_PROMPT: &str = "\
Summarize the archived Bot execution log concisely and factually.
Preserve concrete state, file paths, coordinates, identifiers, completed milestones, errors resolved, and key findings.
Output plain Markdown summary text only.";

/// Dependencies for [`maybe_compact_bot`].
pub(crate) struct BotCompactionParams<'a> {
    pub(crate) model: &'a str,
    pub(crate) context_limit: usize,
    pub(crate) watermark_pct: u8,
    pub(crate) min_recent_steps: usize,
    pub(crate) history_scan_limit: usize,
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
    params: BotCompactionParams<'_>,
    record: &mut BotRecord,
    usage: &Usage,
    ctx: &mut Context,
    cancel: &CancelToken,
) -> Result<bool> {
    if params.watermark_pct == 0 || params.context_limit == 0 {
        return Ok(false);
    }
    let threshold =
        (params.context_limit as u64).saturating_mul(u64::from(params.watermark_pct)) / 100;
    if threshold == 0 || usage.total_context_tokens() < threshold {
        return Ok(false);
    }

    let history = params
        .events
        .list_since(
            Timeline::Bot(record.id.as_str()),
            record.compacted_through_id,
            params.history_scan_limit.max(16),
        )
        .await?;

    let Some((cut_event_id, cut_len)) = select_bot_cut(&history, params.min_recent_steps) else {
        return Ok(false);
    };

    let prompt = format_compaction_input(record.compacted_summary.as_deref(), &history[..cut_len]);
    let caller_tag = format!("kernel:bot_compactor:{}", record.id);
    let summary = params
        .infer
        .generate_text(
            GenerateRequest::prompt(
                &caller_tag,
                params.model,
                BOT_COMPACTOR_SYSTEM_PROMPT,
                prompt,
            ),
            cancel,
        )
        .await?;

    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }

    let prev_cursor = record.compacted_through_id;
    record.compacted_through_id = cut_event_id;
    record.compacted_summary = Some(trimmed.to_owned());
    record.updated_at = params.clock.now_ms();
    params.bots.put(record).await?;

    rebuild_bot_items_after_compaction(&mut ctx.items, record, &history[cut_len..], params.blobs)
        .await;

    params.telemetry.record(TelemetryEntry::Trace {
        kind: "bot.compacted".to_owned(),
        payload: json!({
            "bot_id": record.id,
            "previous_cursor": prev_cursor,
            "compacted_through_id": cut_event_id,
            "archived_events": cut_len,
        }),
        created_at: record.updated_at,
    });
    Ok(true)
}

fn format_compaction_input(prev_summary: Option<&str>, events: &[Event]) -> String {
    let mut buf = String::new();
    if let Some(prev) = prev_summary.filter(|s| !s.is_empty()) {
        let _ = writeln!(buf, "<previous_summary>\n{prev}\n</previous_summary>\n");
    }
    buf.push_str("<events_to_archive>\n");
    for ev in events {
        match &ev.kind {
            EventKind::User { parts } => {
                let _ = writeln!(buf, "[User #{}] {}", ev.id, extract_parts_preview(parts));
            }
            EventKind::Assistant(turn) => {
                let calls: Vec<&str> = turn.calls.iter().map(|c| c.name.as_str()).collect();
                let _ = writeln!(
                    buf,
                    "[Assistant #{} calls={:?}] {}",
                    ev.id,
                    calls,
                    extract_parts_preview(&turn.parts)
                );
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let _ = writeln!(
                    buf,
                    "[Result #{} call={} err={is_error}] {}",
                    ev.id,
                    call_id,
                    extract_parts_preview(parts)
                );
            }
        }
    }
    buf.push_str("</events_to_archive>");
    buf
}

fn extract_parts_preview(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(text);
            }
            Part::Blob { id, mime, .. } => {
                let _ = write!(out, "[blob {id} {mime}]");
            }
            Part::Data { kind, .. } => {
                let _ = write!(out, "[data {kind}]");
            }
        }
    }
    if out.len() > 2048 {
        let end = out.floor_char_boundary(2048);
        out.truncate(end);
        out.push_str("...[truncated]");
    }
    out
}
