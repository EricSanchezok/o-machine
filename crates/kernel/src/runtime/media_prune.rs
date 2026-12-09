// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cache-aware historical media projection pruning (`cache-ttl` monotonic watermark) and
//! zero-LLM-cost Stage-0 `ContextOverflow` micro-pruning.
//!
//! Historical `Part::Blob` items are never mutated inside `EventStore`; instead, context projection
//! replaces aged binary references with restorable placeholders carrying the exact `BlobId` so the
//! model can call built-in `read_blob` on demand.

use proto::BlobId;
use proto::capability::KERNEL_CAPABILITY_READ_BLOB;
use proto::event::{Event, EventKind, Part};

use crate::oracle::Context;
use crate::runtime::align::{select_bot_cut, select_foreground_cut};

/// Renders a restorable placeholder for a pruned historical `Part::Blob`.
// Source: Manus, "Context Engineering for AI Agents: Lessons from Building Manus" —
// https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus
// Derived: restorable compression keeps the content-addressed `blob_id` visible so the model can
// re-materialize omitted media on demand via `read_blob`.
#[must_use]
pub(crate) fn format_pruned_media_placeholder(
    id: &BlobId,
    mime: &str,
    name: Option<&str>,
) -> String {
    match name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(filename) => format!(
            "[earlier media omitted: blob_id={id} name={filename} mime={mime}; call {KERNEL_CAPABILITY_READ_BLOB} to re-inspect]"
        ),
        None => format!(
            "[earlier media omitted: blob_id={id} mime={mime}; call {KERNEL_CAPABILITY_READ_BLOB} to re-inspect]"
        ),
    }
}

/// Computes the next monotonic `media_pruned_through_id` watermark for a timeline's uncompacted
/// historical events (strictly before the incoming turn's `turn_start_id`).
///
/// - When `cache_ttl_ms <= 0` (disabled), returns `0` immediately so runtime hot-reload deactivation
///   clears any prior watermark.
/// - When `history` is empty or `now_ms - last.created_at < cache_ttl_ms` (provider Prompt Cache is
///   still warm), returns `current_watermark` unchanged so warm prefixes are never invalidated.
/// - Once the cache is cold (`idle >= cache_ttl_ms`), advances monotonically to protect the most
///   recent `keep_recent_turns` completed turns (`0` prunes all completed history while still
///   leaving the current turn intact). Never retreats below `current_watermark` so subsequent warm
///   turns do not un-prune previously collapsed media and bust the newly built cache.
// Source: OpenClaw `cache-ttl` context pruning & Anthropic `computer-use-demo` prompt-cache rules —
// https://docs.openclaw.ai/concepts/session-pruning
// Derived: pruning only after prompt-cache expiry with a monotonic watermark prevents mid-burst
// cache invalidation and cross-turn prune/un-prune oscillation.
#[must_use]
pub fn advance_cold_media_watermark(
    history: &[Event],
    current_watermark: u64,
    now_ms: i64,
    cache_ttl_ms: i64,
    keep_recent_turns: usize,
    is_bot: bool,
) -> u64 {
    if cache_ttl_ms <= 0 {
        return 0;
    }
    let Some(last) = history.last() else {
        return current_watermark;
    };
    let idle_ms = now_ms.saturating_sub(last.created_at);
    if idle_ms < cache_ttl_ms {
        return current_watermark;
    }

    let cut_id = if keep_recent_turns == 0 {
        Some(last.id)
    } else if is_bot {
        select_foreground_cut(history, keep_recent_turns)
            .or_else(|| select_bot_cut(history, keep_recent_turns))
            .map(|(id, _)| id)
    } else {
        select_foreground_cut(history, keep_recent_turns).map(|(id, _)| id)
    };

    cut_id.map_or(current_watermark, |id| current_watermark.max(id))
}

/// Replaces every `Part::Blob` inside `kind` with a restorable `read_blob` text placeholder,
/// leaving `Part::Text`, `Part::Data`, tool-call pairing, and reasoning blocks untouched.
#[must_use]
pub fn prune_event_media(kind: EventKind) -> EventKind {
    match kind {
        EventKind::User { parts } => EventKind::User {
            parts: prune_parts_media(parts),
        },
        EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } => EventKind::CapabilityResult {
            call_id,
            parts: prune_parts_media(parts),
            is_error,
        },
        EventKind::Assistant(mut turn) => {
            turn.parts = prune_parts_media(turn.parts);
            EventKind::Assistant(turn)
        }
    }
}

/// Stage-0 `ContextOverflow` recovery: strips older `Part::Blob` attachments from `ctx.items` at
/// zero LLM compaction cost while preserving the active trailing turn (or active trailing atomic
/// tool step when overflow occurs within a single multi-step turn).
///
/// Returns `true` when at least one `Part::Blob` was replaced by a restorable placeholder.
// Source: Anthropic Context Editing (`clear_tool_uses`) & Claude Code micro-compaction —
// https://docs.anthropic.com/en/docs/build-with-claude/context-editing
// Derived: clearing bulky historical media before invoking emergency summarization resolves
// media-driven context overflow in `0ms` without sacrificing text reasoning history.
pub fn prune_historical_media_for_overflow(ctx: &mut Context) -> bool {
    if let Some(last_group_start) = find_last_user_group_start(&ctx.items)
        && last_group_start > 0
        && prune_blobs_in_range(&mut ctx.items[..last_group_start])
    {
        return true;
    }

    if let Some(last_step_start) = find_last_atomic_step_start(&ctx.items)
        && last_step_start > 0
        && prune_blobs_in_range(&mut ctx.items[..last_step_start])
    {
        return true;
    }

    false
}

fn prune_parts_media(parts: Vec<Part>) -> Vec<Part> {
    parts
        .into_iter()
        .map(|part| match part {
            Part::Blob { id, mime, name } => {
                Part::text(format_pruned_media_placeholder(&id, &mime, name.as_deref()))
            }
            other => other,
        })
        .collect()
}

fn prune_blobs_in_range(slice: &mut [EventKind]) -> bool {
    let mut changed = false;
    for item in slice {
        let parts = match item {
            EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => parts,
            EventKind::Assistant(turn) => &mut turn.parts,
        };
        for part in parts.iter_mut() {
            if let Part::Blob { id, mime, name } = part {
                *part = Part::text(format_pruned_media_placeholder(id, mime, name.as_deref()));
                changed = true;
            }
        }
    }
    changed
}

fn find_last_user_group_start(items: &[EventKind]) -> Option<usize> {
    let mut group_starts = Vec::new();
    let mut current_has_response = false;

    for (idx, item) in items.iter().enumerate() {
        match item {
            EventKind::User { .. } => {
                if group_starts.is_empty() || current_has_response {
                    group_starts.push(idx);
                    current_has_response = false;
                }
            }
            EventKind::Assistant(_) | EventKind::CapabilityResult { .. } => {
                if !group_starts.is_empty() {
                    current_has_response = true;
                }
            }
        }
    }

    (group_starts.len() >= 2)
        .then(|| group_starts.last().copied())
        .flatten()
}

fn find_last_atomic_step_start(items: &[EventKind]) -> Option<usize> {
    let mut unit_starts = Vec::new();
    let mut idx = 0;

    while idx < items.len() {
        unit_starts.push(idx);
        match &items[idx] {
            EventKind::Assistant(turn) if !turn.calls.is_empty() => {
                idx += 1;
                while idx < items.len() && matches!(items[idx], EventKind::CapabilityResult { .. })
                {
                    idx += 1;
                }
            }
            EventKind::User { .. }
            | EventKind::Assistant(_)
            | EventKind::CapabilityResult { .. } => {
                idx += 1;
            }
        }
    }

    (unit_starts.len() >= 2)
        .then(|| unit_starts.last().copied())
        .flatten()
}
