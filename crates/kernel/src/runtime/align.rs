// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic context alignment, compaction cut-point selection, and emergency overflow trimming.

use std::collections::HashMap;
use std::fmt::Write as _;

use proto::event::{Event, EventKind, Part};

use crate::oracle::Context;

/// Enforces LLM structural message invariants across `items`:
/// 1. Leading non-`User` items are dropped so `items[0]` is always `EventKind::User`.
/// 2. Every `Assistant(calls)` turn is paired 1:1 with matching `CapabilityResult` items in call order,
///    and stray orphaned `CapabilityResult` items are stripped.
// Source: Anthropic & OpenAI Tool-Use Conversation History Invariants —
// https://docs.anthropic.com/en/docs/build-with-claude/tool-use
// Derived: context projections must preserve atomic `tool_use` <-> `tool_result` groups and start
// with a `User` turn to prevent permanent HTTP 400 rejection.
pub fn align_context_items(items: &mut Vec<EventKind>) {
    let Some(first_user) = items
        .iter()
        .position(|item| matches!(item, EventKind::User { .. }))
    else {
        items.clear();
        return;
    };
    if first_user > 0 {
        items.drain(0..first_user);
    }

    let raw = std::mem::take(items);
    let mut out = Vec::with_capacity(raw.len());
    let mut iter = raw.into_iter().peekable();

    while let Some(item) = iter.next() {
        match item {
            EventKind::User { parts } => out.push(EventKind::User { parts }),
            EventKind::CapabilityResult { .. } => {}
            EventKind::Assistant(turn) if turn.calls.is_empty() => {
                out.push(EventKind::Assistant(turn));
            }
            EventKind::Assistant(turn) => {
                let expected_ids: Vec<String> =
                    turn.calls.iter().map(|c| c.call_id.clone()).collect();
                out.push(EventKind::Assistant(turn));

                let mut matched: HashMap<String, EventKind> = HashMap::new();
                while let Some(EventKind::CapabilityResult { .. }) = iter.peek() {
                    if let Some(EventKind::CapabilityResult {
                        call_id,
                        parts,
                        is_error,
                    }) = iter.next()
                    {
                        matched
                            .entry(call_id.clone())
                            .or_insert(EventKind::CapabilityResult {
                                call_id,
                                parts,
                                is_error,
                            });
                    }
                }

                for cid in expected_ids {
                    let result =
                        matched
                            .remove(&cid)
                            .unwrap_or_else(|| EventKind::CapabilityResult {
                                call_id: cid,
                                parts: vec![Part::text("[historical tool result unavailable]")],
                                is_error: true,
                            });
                    out.push(result);
                }
            }
        }
    }

    *items = out;
}

/// Selects a Foreground compaction cut-point strictly before a `User` turn boundary while keeping
/// at least `min_recent_groups` complete `User` groups uncompressed in `Zone 2A`.
///
/// Returns `Some((cut_event_id, slice_end_exclusive))` when a valid prefix can be archived.
pub fn select_foreground_cut(events: &[Event], min_recent_groups: usize) -> Option<(u64, usize)> {
    let keep = min_recent_groups.max(1);
    let mut user_group_starts: Vec<usize> = Vec::new();
    let mut prev_was_user_only = false;

    for (idx, ev) in events.iter().enumerate() {
        match &ev.kind {
            EventKind::User { .. } => {
                if !prev_was_user_only {
                    user_group_starts.push(idx);
                    prev_was_user_only = true;
                }
            }
            EventKind::Assistant(_) | EventKind::CapabilityResult { .. } => {
                prev_was_user_only = false;
            }
        }
    }

    if user_group_starts.len() <= keep {
        return None;
    }

    let cut_before_idx = user_group_starts[user_group_starts.len() - keep];
    if cut_before_idx == 0 {
        return None;
    }

    let cut_event_id = events[cut_before_idx - 1].id;
    Some((cut_event_id, cut_before_idx))
}

/// Selects a `Bot` compaction cut-point aligned to atomic step boundaries (never splitting an
/// `Assistant(calls)` event from its trailing `CapabilityResult`s) while retaining at least
/// `min_recent_steps` trailing step units uncompressed.
///
/// Even when cutting before an `Assistant(calls)` step inside a long single-task tool run, `Bot`
/// deterministically re-inserts `BotRecord.anchor` (`User` role) right after `compacted_summary`
/// so `User -> Assistant(calls)` validity is always preserved.
pub fn select_bot_cut(events: &[Event], min_recent_steps: usize) -> Option<(u64, usize)> {
    let keep = min_recent_steps.max(1);
    let mut unit_starts: Vec<usize> = Vec::new();
    let mut idx = 0;

    while idx < events.len() {
        unit_starts.push(idx);
        match &events[idx].kind {
            EventKind::Assistant(turn) if !turn.calls.is_empty() => {
                idx += 1;
                while idx < events.len()
                    && matches!(events[idx].kind, EventKind::CapabilityResult { .. })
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

    if unit_starts.len() <= keep {
        return None;
    }

    let cut_before_idx = unit_starts[unit_starts.len() - keep];
    if cut_before_idx == 0 {
        return None;
    }

    let cut_event_id = events[cut_before_idx - 1].id;
    Some((cut_event_id, cut_before_idx))
}

/// Emergency context trimming invoked when `Oracle::infer` returns `is_context_overflow()`
/// and Stage-1 compaction could not shrink the prompt sufficiently.
///
/// - When multiple `User` turn groups exist, drops the oldest half of complete `User` groups while
///   keeping at least the trailing active turn group intact.
/// - When only a single `User` turn group exists (e.g. a long single-task `Bot` tool chain),
///   preserves the leading `User` prefix (summary + goal anchor) and drops the oldest half of
///   trailing atomic `(Assistant(calls), CapabilityResult*)` step units.
///
/// Returns `true` if at least one historical group or step unit was shed.
pub fn trim_context_for_overflow(ctx: &mut Context) -> bool {
    let mut groups: Vec<Vec<EventKind>> = Vec::new();
    let mut current: Vec<EventKind> = Vec::new();
    let mut current_has_response = false;

    for item in ctx.items.drain(..) {
        match &item {
            EventKind::User { .. } if current_has_response => {
                groups.push(std::mem::take(&mut current));
                current_has_response = false;
                current.push(item);
            }
            EventKind::User { .. } => {
                current.push(item);
            }
            EventKind::Assistant(_) | EventKind::CapabilityResult { .. } => {
                if !current.is_empty() {
                    current_has_response = true;
                    current.push(item);
                }
            }
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }

    if groups.len() > 1 {
        let drop_count = (groups.len() / 2).max(1).min(groups.len() - 1);
        ctx.items = groups.into_iter().skip(drop_count).flatten().collect();
        align_context_items(&mut ctx.items);
        return true;
    }

    let Some(single_group) = groups.pop() else {
        return false;
    };
    trim_single_group_steps(ctx, single_group)
}

fn trim_single_group_steps(ctx: &mut Context, single_group: Vec<EventKind>) -> bool {
    let split_idx = single_group
        .iter()
        .position(|item| !matches!(item, EventKind::User { .. }))
        .unwrap_or(single_group.len());

    let mut user_prefix = single_group;
    let tail = user_prefix.split_off(split_idx);
    let mut units: Vec<Vec<EventKind>> = Vec::new();
    let mut iter = tail.into_iter().peekable();

    while let Some(item) = iter.next() {
        match item {
            EventKind::Assistant(turn) if !turn.calls.is_empty() => {
                let mut unit = vec![EventKind::Assistant(turn)];
                while let Some(EventKind::CapabilityResult { .. }) = iter.peek() {
                    if let Some(res) = iter.next() {
                        unit.push(res);
                    }
                }
                units.push(unit);
            }
            other => units.push(vec![other]),
        }
    }

    if units.len() <= 1 {
        user_prefix.extend(units.into_iter().flatten());
        ctx.items = user_prefix;
        return false;
    }

    let drop_count = (units.len() / 2).max(1).min(units.len() - 1);
    user_prefix.extend(units.into_iter().skip(drop_count).flatten());
    ctx.items = user_prefix;
    align_context_items(&mut ctx.items);
    true
}

/// Returns `true` when `used_tokens` has reached or exceeded the soft compaction watermark
/// percentage of `max_context_tokens` (`watermark_pct == 0` disables proactive compaction).
#[inline]
pub(crate) fn exceeds_compaction_watermark(
    used_tokens: u64,
    max_context_tokens: usize,
    watermark_pct: u8,
) -> bool {
    if watermark_pct == 0 || max_context_tokens == 0 {
        return false;
    }
    let threshold = (max_context_tokens as u64).saturating_mul(u64::from(watermark_pct)) / 100;
    threshold > 0 && used_tokens >= threshold
}

/// Wraps a non-empty rolling compaction summary into its canonical `Zone 1` / `Zone B1` user item.
pub(crate) fn archived_summary_event(summary: &str) -> Option<EventKind> {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(EventKind::User {
        parts: vec![Part::text(format!(
            "<archived_history_summary>\n{trimmed}\n</archived_history_summary>"
        ))],
    })
}

/// Computes a generous archive transcript byte ceiling derived from the session model's
/// `max_context_tokens` window so compaction stays comfortably inside the same model's window.
#[inline]
pub(crate) fn archive_transcript_budget(max_context_tokens: usize) -> usize {
    max_context_tokens.saturating_mul(2).max(16 * 1024)
}

const MAX_ARCHIVE_PART_PREVIEW_BYTES: usize = 2048;
const MAX_ARCHIVE_CALL_ARGS_BYTES: usize = 2048;
const MAX_ARCHIVE_DATA_PREVIEW_BYTES: usize = 512;

/// Renders an archived slice of [`Event`]s (plus an optional `previous_summary` and optional
/// caller `instructions`) into a bounded Markdown transcript shared by both Foreground and `Bot`
/// compactors.
pub(crate) fn format_archive_transcript(
    previous_summary: Option<&str>,
    events: &[Event],
    max_total_bytes: usize,
    instructions: Option<&str>,
) -> String {
    let mut prefix = String::new();
    if let Some(prev) = previous_summary.filter(|s| !s.is_empty()) {
        let _ = writeln!(prefix, "<previous_summary>\n{prev}\n</previous_summary>\n");
    }

    let mut body = String::new();
    for event in events {
        match &event.kind {
            EventKind::User { parts } => {
                let _ = writeln!(
                    body,
                    "[User #{}] {}",
                    event.id,
                    summarize_parts_preview(parts)
                );
            }
            EventKind::Assistant(turn) => {
                let interrupted_tag = if event.interrupted {
                    " interrupted"
                } else {
                    ""
                };
                let text_preview = summarize_parts_preview(&turn.parts);
                if text_preview.is_empty() {
                    let _ = writeln!(body, "[Assistant #{}{interrupted_tag}]", event.id);
                } else {
                    let _ = writeln!(
                        body,
                        "[Assistant #{}{interrupted_tag}] {text_preview}",
                        event.id
                    );
                }
                for call in &turn.calls {
                    let raw_args = serde_json::to_string(&call.args).unwrap_or_default();
                    let bounded_args = crate::text::truncate_utf8(
                        &raw_args,
                        MAX_ARCHIVE_CALL_ARGS_BYTES,
                        "...[truncated]",
                    );
                    let _ = writeln!(
                        body,
                        "  -> call({}) {}({bounded_args})",
                        call.call_id, call.name
                    );
                }
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let interrupted_tag = if event.interrupted {
                    " interrupted"
                } else {
                    ""
                };
                let _ = writeln!(
                    body,
                    "[Result #{} call={call_id} err={is_error}{interrupted_tag}] {}",
                    event.id,
                    summarize_parts_preview(parts)
                );
            }
        }
    }

    let mut suffix = String::new();
    if let Some(focus) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = write!(
            suffix,
            "\n\n<caller_focus_instructions>\n{focus}\n</caller_focus_instructions>"
        );
    }

    let budget = max_total_bytes.max(16 * 1024);
    let overhead = prefix.len().saturating_add(suffix.len()).saturating_add(64);
    let body_budget = budget.saturating_sub(overhead).max(4 * 1024);
    let bounded_body = bound_transcript_body(&body, body_budget);

    format!("{prefix}<events_to_archive>\n{bounded_body}</events_to_archive>{suffix}")
}

fn bound_transcript_body(body: &str, max_bytes: usize) -> String {
    const MARKER: &str = "\n[...omitted to fit compaction budget...]\n";
    crate::text::excerpt_head_tail(body, max_bytes, MARKER)
}

fn summarize_parts_preview(parts: &[Part]) -> String {
    let mut text_body = String::new();
    let mut meta_parts = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                if !text.is_empty() {
                    push_spaced(&mut text_body, text);
                }
            }
            Part::Blob { id, mime, name } => {
                let descriptor = match name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    Some(name) => format!("[blob {id} {mime} name={name}]"),
                    None => format!("[blob {id} {mime}]"),
                };
                meta_parts.push(descriptor);
            }
            Part::Data { kind, payload } => {
                let raw = serde_json::to_string(payload).unwrap_or_default();
                let preview = crate::text::truncate_utf8(
                    &raw,
                    MAX_ARCHIVE_DATA_PREVIEW_BYTES,
                    "...[truncated]",
                );
                meta_parts.push(format!("[data {kind}: {preview}]"));
            }
        }
    }
    let meta_joined = meta_parts.join(" ");
    let text_budget = if meta_joined.is_empty() {
        MAX_ARCHIVE_PART_PREVIEW_BYTES
    } else {
        MAX_ARCHIVE_PART_PREVIEW_BYTES
            .saturating_sub(meta_joined.len().saturating_add(1))
            .max(512)
    };
    let mut out = crate::text::truncate_utf8(&text_body, text_budget, "...[truncated]");
    if !meta_joined.is_empty() {
        push_spaced(&mut out, &meta_joined);
    }
    out
}

fn push_spaced(out: &mut String, segment: &str) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(segment);
}

/// Flattens text parts into a single double-newline-delimited string for static prompt inspection.
#[must_use]
pub(crate) fn flatten_parts_text(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        if let Part::Text { text } = part {
            if !out.is_empty() && !text.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(text);
        }
    }
    out
}

/// Conservatively estimates input token footprint for a slice of multimodal [`Part`]s.
#[must_use]
pub(crate) fn estimate_parts_tokens(parts: &[Part]) -> u64 {
    parts.iter().map(estimate_part_tokens).sum()
}

fn estimate_part_tokens(part: &Part) -> u64 {
    match part {
        Part::Text { text } => estimate_utf8_tokens(text.len()),
        Part::Data { kind, payload } => {
            let json_len = serde_json::to_string(payload).map_or(0, |s| s.len());
            estimate_utf8_tokens(kind.len().saturating_add(json_len))
        }
        Part::Blob { mime, .. } => {
            if mime.starts_with("image/") {
                256
            } else if mime.starts_with("audio/") || mime.starts_with("video/") {
                512
            } else {
                64
            }
        }
    }
}

/// Conservatively estimates input token footprint for a single [`EventKind`].
#[must_use]
pub(crate) fn estimate_event_kind_tokens(kind: &EventKind) -> u64 {
    const MESSAGE_OVERHEAD: u64 = 4;
    match kind {
        EventKind::User { parts } => MESSAGE_OVERHEAD.saturating_add(estimate_parts_tokens(parts)),
        EventKind::Assistant(turn) => {
            let calls_tokens: u64 = turn
                .calls
                .iter()
                .map(|c| {
                    let args_len = serde_json::to_string(&c.args).map_or(0, |s| s.len());
                    8_u64
                        .saturating_add(estimate_utf8_tokens(c.name.len().saturating_add(args_len)))
                })
                .sum();
            MESSAGE_OVERHEAD
                .saturating_add(estimate_parts_tokens(&turn.parts))
                .saturating_add(calls_tokens)
        }
        EventKind::CapabilityResult { call_id, parts, .. } => MESSAGE_OVERHEAD
            .saturating_add(estimate_utf8_tokens(call_id.len()))
            .saturating_add(estimate_parts_tokens(parts)),
    }
}

/// Conservatively estimates total context input tokens for `(system, summary, uncompacted_events)`.
#[must_use]
pub(crate) fn estimate_context_tokens(
    system: &[Part],
    summary: Option<&str>,
    events: &[Event],
) -> u64 {
    let system_tokens = estimate_parts_tokens(system);
    let summary_tokens = summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(0, |s| 12_u64.saturating_add(estimate_utf8_tokens(s.len())));
    let events_tokens: u64 = events
        .iter()
        .map(|ev| estimate_event_kind_tokens(&ev.kind))
        .sum();
    system_tokens
        .saturating_add(summary_tokens)
        .saturating_add(events_tokens)
}

/// Computes bounded context window occupancy percentage (`0..=100`), or `None` when unknown.
#[must_use]
pub(crate) fn compute_usage_pct(estimated: u64, max_context_tokens: Option<usize>) -> Option<u8> {
    let max = max_context_tokens.filter(|&m| m > 0)? as u64;
    let pct = estimated.saturating_mul(100) / max;
    Some(u8::try_from(pct.min(100)).unwrap_or(100))
}

#[inline]
const fn estimate_utf8_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}
