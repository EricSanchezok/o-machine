// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! O-Machine Tape Formatter, `Event::created_at` UTC anchoring, anti-echo filter, and bounded
//! `<= 8_000`-char event chunker for Warm Path memory extraction.

use std::collections::HashSet;
use std::hash::BuildHasher;

use proto::capability::{CapabilityCall, KERNEL_CAPABILITY_SEND, KERNEL_CAPABILITY_TALK};
use proto::event::{AssistantTurn, Event, EventKind, Part, Source};
use proto::{BotId, SourceId, Value};

use crate::contract::MEMORY_CAPABILITY_GROUP;
use crate::recall::is_trivial_ack;
use crate::util::{format_utc_datetime, truncate_chars_ellipsis};

/// Default maximum rendered character budget per extraction chunk (`<= 12,000` chars).
pub const DEFAULT_MAX_CHUNK_CHARS: usize = 12_000;
/// Maximum preceding tape events included strictly as read-only coreference context.
pub const PRIOR_CONTEXT_EVENTS: usize = 3;

const FG_TOOL_RESULT_MAX_CHARS: usize = 300;
const BOT_TOOL_RESULT_MAX_CHARS: usize = 240;
const TOOL_ERROR_MAX_CHARS: usize = 400;
const FG_MONOLOGUE_MAX_CHARS: usize = 400;
const BOT_MONOLOGUE_MAX_CHARS: usize = 1_200;
const INTER_CHUNK_OVERLAP_LINES: usize = 2;

/// Tape formatting specialization matching O-Machine's Foreground vs specialist Bot timelines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapeRenderMode {
    /// Singleton Foreground consciousness tape (`send` = external speech, `talk` = inter-agent).
    Foreground,
    /// Specialist Bot isolated timeline anchored by `BotRecord` metadata.
    Bot {
        /// Owning specialist Bot identifier.
        bot_id: BotId,
        /// Short human-readable Bot name.
        name: String,
        /// Bot responsibility summary.
        role: String,
        /// Optional static anchor prompt attached to the Bot.
        anchor_text: Option<String>,
        /// Latest terminal/idle status note when available.
        status_note: Option<String>,
    },
}

/// One rendered tape event line together with anti-echo / substantiveness metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedEventLine {
    /// Timestamped plain-text tape representation.
    pub text: String,
    /// `true` when this event carries durable signal beyond trivial acknowledgements or tool noise.
    pub substantive: bool,
    /// First non-bot external channel `SourceId` observed on this event, if any.
    pub channel_id: Option<SourceId>,
}

/// One bounded extraction chunk ready for `utility_model` structured ingestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedTapeChunk {
    /// First new `Event::id` covered by this chunk (inclusive).
    pub start_event_id: u64,
    /// Last new `Event::id` covered by this chunk (inclusive).
    pub end_event_id: u64,
    /// Earliest `Event::created_at` (Unix ms) among new events in this chunk.
    pub started_at_ms: i64,
    /// Latest `Event::created_at` (Unix ms) among new events in this chunk.
    pub ended_at_ms: i64,
    /// First external non-bot channel `SourceId` encountered in this chunk.
    pub channel_id: Option<SourceId>,
    /// Full rendered transcript including optional Bot header & `[PRIOR CONTEXT - DO NOT RE-EXTRACT]`.
    pub rendered_text: String,
    /// `false` when all events in this span were trivial acks or stripped memory echo calls (`0` LLM tokens).
    pub has_substantive_content: bool,
}

/// Returns `true` when a capability name belongs to the memory extension and must be stripped from
/// Warm Path extraction transcripts to eliminate self-echo loops.
///
/// Matches:
/// - `<own_group_prefix>__*` (exact runtime group computed via `namespace_remote_group`),
/// - `memory__*` (unnamespaced group), or
/// - `*_memory__*` (canonical `ext_memory_memory__*` or custom-source `<src>_memory__*`).
#[must_use]
pub fn is_memory_capability_name(name: &str, own_group_prefix: Option<&str>) -> bool {
    let Some((group, tool)) = name.split_once("__") else {
        return false;
    };
    if tool.is_empty() {
        return false;
    }
    if own_group_prefix.is_some_and(|own| group == own) {
        return true;
    }
    if group == MEMORY_CAPABILITY_GROUP {
        return true;
    }
    group
        .strip_suffix(MEMORY_CAPABILITY_GROUP)
        .is_some_and(|prefix| prefix.ends_with('_'))
}

/// Removes all `<recalled_memory ...>...</recalled_memory>` XML blocks (including unclosed trailing
/// tags) so injected `Zone 3A` memories can never be re-ingested into a feedback loop.
#[must_use]
pub fn strip_recalled_memory_blocks(text: &str) -> String {
    const OPEN_TAG: &str = "<recalled_memory";
    const CLOSE_TAG: &str = "</recalled_memory>";

    let mut remaining = text;
    let mut out = String::with_capacity(text.len());
    while let Some(start_idx) = remaining.find(OPEN_TAG) {
        out.push_str(&remaining[..start_idx]);
        let after_open = &remaining[start_idx + OPEN_TAG.len()..];
        if let Some(end_rel) = after_open.find(CLOSE_TAG) {
            remaining = &after_open[end_rel + CLOSE_TAG.len()..];
        } else {
            // Unclosed tag: drop trailing recalled block completely.
            remaining = "";
            break;
        }
    }
    out.push_str(remaining);
    collapse_blank_lines(out.trim())
}

/// Renders a single tape [`Event`] into a timestamped extraction line while recording stripped
/// memory capability `call_id`s in `memory_call_ids` so their paired `CapabilityResult` events are
/// also dropped.
pub fn format_event_line<S: BuildHasher>(
    event: &Event,
    mode: &TapeRenderMode,
    memory_call_ids: &mut HashSet<String, S>,
    own_group_prefix: Option<&str>,
) -> Option<RenderedEventLine> {
    let ts = format_utc_datetime(event.created_at);
    match &event.kind {
        EventKind::User { parts } => format_user_event(&ts, event.source.as_ref(), parts),
        EventKind::Assistant(turn) => {
            format_assistant_event(&ts, turn, mode, memory_call_ids, own_group_prefix)
        }
        EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } => format_capability_result_event(&ts, call_id, parts, *is_error, mode, memory_call_ids),
    }
}

/// Formats and splits `events` into bounded extraction chunks (`<= max_chunk_chars`), prepending
/// read-only `[PRIOR CONTEXT - DO NOT RE-EXTRACT]` lines and Bot profile metadata when applicable.
#[must_use]
pub fn chunk_events_for_extraction(
    prior_context: &[Event],
    events: &[Event],
    mode: &TapeRenderMode,
    own_group_prefix: Option<&str>,
    max_chunk_chars: usize,
) -> Vec<FormattedTapeChunk> {
    if events.is_empty() {
        return Vec::new();
    }

    let mut memory_call_ids = HashSet::new();
    let mut initial_prior_lines = Vec::new();
    for ev in prior_context.iter().rev().take(PRIOR_CONTEXT_EVENTS).rev() {
        if let Some(rendered) = format_event_line(ev, mode, &mut memory_call_ids, own_group_prefix)
        {
            initial_prior_lines.push(rendered.text);
        }
    }

    let rendered_events: Vec<(&Event, Option<RenderedEventLine>)> = events
        .iter()
        .map(|ev| {
            let line = format_event_line(ev, mode, &mut memory_call_ids, own_group_prefix);
            (ev, line)
        })
        .collect();

    let bot_header = format_bot_header(mode);
    let mut chunks = Vec::new();
    let mut cursor = 0usize;
    let mut carry_prior = initial_prior_lines;

    while cursor < rendered_events.len() {
        let prefix = build_chunk_prefix(bot_header.as_deref(), &carry_prior, max_chunk_chars);
        let prefix_chars = prefix.chars().count();
        let body_budget = max_chunk_chars.saturating_sub(prefix_chars);

        let mut chunk_lines: Vec<String> = Vec::new();
        let mut used_chars = 0usize;
        let mut has_substantive = false;
        let mut channel_id: Option<SourceId> = None;
        let chunk_start = cursor;

        while cursor < rendered_events.len() {
            let (_, rendered_opt) = &rendered_events[cursor];
            if let Some(rendered) = rendered_opt {
                let sep_len = usize::from(!chunk_lines.is_empty());
                let line_chars = rendered.text.chars().count();
                if !chunk_lines.is_empty() && used_chars + sep_len + line_chars > body_budget {
                    break;
                }
                let final_line = if used_chars + sep_len + line_chars > body_budget {
                    let avail = body_budget.saturating_sub(used_chars + sep_len);
                    truncate_chars_ellipsis(&rendered.text, avail)
                } else {
                    rendered.text.clone()
                };
                used_chars += sep_len + final_line.chars().count();
                chunk_lines.push(final_line);
                has_substantive |= rendered.substantive;
                if channel_id.is_none() {
                    channel_id.clone_from(&rendered.channel_id);
                }
            }
            cursor += 1;
        }

        // Safety: always advance at least one event even if `body_budget == 0`.
        if cursor == chunk_start {
            cursor += 1;
        }

        let first_ev = rendered_events[chunk_start].0;
        let last_ev = rendered_events[cursor - 1].0;
        let body = chunk_lines.join("\n");
        let rendered_text = if body.is_empty() {
            truncate_chars_ellipsis(prefix.trim_end(), max_chunk_chars)
        } else {
            format!("{prefix}{body}")
        };

        // Carry up to 2 trailing rendered lines into the next chunk's read-only prior context.
        let keep = chunk_lines.len().min(INTER_CHUNK_OVERLAP_LINES);
        carry_prior = chunk_lines[chunk_lines.len() - keep..].to_vec();

        chunks.push(FormattedTapeChunk {
            start_event_id: first_ev.id,
            end_event_id: last_ev.id,
            started_at_ms: first_ev.created_at,
            ended_at_ms: last_ev.created_at,
            channel_id,
            rendered_text,
            has_substantive_content: has_substantive,
        });
    }

    chunks
}

fn format_user_event(
    ts: &str,
    source: Option<&Source>,
    parts: &[Part],
) -> Option<RenderedEventLine> {
    let raw = render_parts_text(parts);
    let clean = strip_recalled_memory_blocks(&raw);
    if clean.is_empty() {
        return None;
    }

    let channel_id = source.and_then(external_channel_id);
    let tag_prefix = match source {
        Some(src) if is_bot_source(src) => {
            if clean.starts_with("[from:") {
                String::new()
            } else {
                format!("[from: {}] ", src.id)
            }
        }
        Some(src) => {
            if clean.starts_with("[source:") || clean.starts_with("[from:") {
                String::new()
            } else {
                format!("[source: {}] ", src.id)
            }
        }
        None => String::new(),
    };

    let body_for_ack = strip_leading_bracket_tags(&clean);
    let substantive = !body_for_ack.is_empty() && !is_trivial_ack(body_for_ack);
    Some(RenderedEventLine {
        text: format!("[{ts}] User {tag_prefix}: {clean}"),
        substantive,
        channel_id,
    })
}

fn format_assistant_event<S: BuildHasher>(
    ts: &str,
    turn: &AssistantTurn,
    mode: &TapeRenderMode,
    memory_call_ids: &mut HashSet<String, S>,
    own_group_prefix: Option<&str>,
) -> Option<RenderedEventLine> {
    let mut segments = Vec::new();
    let mut substantive = false;
    let mut channel_id: Option<SourceId> = None;
    let mut has_explicit_speech_call = false;

    for call in &turn.calls {
        if is_memory_capability_name(&call.name, own_group_prefix) {
            memory_call_ids.insert(call.call_id.clone());
            continue;
        }
        if call.name == KERNEL_CAPABILITY_SEND {
            let (target_label, maybe_chan) = extract_send_target(call);
            if channel_id.is_none() {
                channel_id = maybe_chan;
            }
            let text = strip_recalled_memory_blocks(&extract_call_parts_text(call));
            if !text.is_empty() {
                has_explicit_speech_call = true;
                if !is_trivial_ack(&text) {
                    substantive = true;
                }
                if let Some(target) = target_label {
                    segments.push(format!("[{ts}] Assistant -> [target: {target}]: {text}"));
                } else {
                    segments.push(format!("[{ts}] Assistant: {text}"));
                }
            }
        } else if call.name == KERNEL_CAPABILITY_TALK {
            let recipient = call
                .args
                .get("to")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let text = strip_recalled_memory_blocks(&extract_call_parts_text(call));
            if !text.is_empty() {
                has_explicit_speech_call = true;
                if !is_trivial_ack(&text) {
                    substantive = true;
                }
                segments.push(format!("[{ts}] Assistant -> [to: {recipient}]: {text}"));
            }
        } else {
            segments.push(format!("[{ts}] [Tool call: {}]", call.name));
        }
    }

    let raw_parts = render_parts_text(&turn.parts);
    let clean_parts = strip_recalled_memory_blocks(&raw_parts);
    if !clean_parts.is_empty() {
        match mode {
            TapeRenderMode::Bot { .. } => {
                let text = truncate_chars_ellipsis(&clean_parts, BOT_MONOLOGUE_MAX_CHARS);
                if !is_trivial_ack(&clean_parts) {
                    substantive = true;
                }
                segments.push(format!("[{ts}] Assistant: {text}"));
            }
            TapeRenderMode::Foreground => {
                let text = truncate_chars_ellipsis(&clean_parts, FG_MONOLOGUE_MAX_CHARS);
                if !has_explicit_speech_call && !is_trivial_ack(&clean_parts) {
                    substantive = true;
                }
                segments.push(format!("[{ts}] Assistant (note): {text}"));
            }
        }
    }

    if segments.is_empty() {
        return None;
    }

    Some(RenderedEventLine {
        text: segments.join("\n"),
        substantive,
        channel_id,
    })
}

fn format_capability_result_event<S: BuildHasher>(
    ts: &str,
    call_id: &str,
    parts: &[Part],
    is_error: bool,
    mode: &TapeRenderMode,
    memory_call_ids: &HashSet<String, S>,
) -> Option<RenderedEventLine> {
    if memory_call_ids.contains(call_id) {
        return None;
    }
    let clean = strip_recalled_memory_blocks(&render_parts_text(parts));
    if clean.is_empty() {
        return None;
    }
    let (label, max_chars, substantive) = if is_error {
        ("[Tool error]", TOOL_ERROR_MAX_CHARS, true)
    } else {
        let cap = match mode {
            TapeRenderMode::Foreground => FG_TOOL_RESULT_MAX_CHARS,
            TapeRenderMode::Bot { .. } => BOT_TOOL_RESULT_MAX_CHARS,
        };
        ("[Tool result]", cap, false)
    };
    let clipped = truncate_chars_ellipsis(&clean, max_chars);
    Some(RenderedEventLine {
        text: format!("[{ts}] {label}: {clipped}"),
        substantive,
        channel_id: None,
    })
}

fn format_bot_header(mode: &TapeRenderMode) -> Option<String> {
    let TapeRenderMode::Bot {
        bot_id,
        name,
        role,
        anchor_text,
        status_note,
    } = mode
    else {
        return None;
    };

    let mut lines = vec![
        "[BOT PROFILE]".to_owned(),
        format!("id: {bot_id}"),
        format!("name: {name}"),
        format!("role: {role}"),
    ];
    if let Some(anchor) = anchor_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("anchor: {}", truncate_chars_ellipsis(anchor, 400)));
    }
    if let Some(note) = status_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "status_note: {}",
            truncate_chars_ellipsis(note, 240)
        ));
    }
    Some(lines.join("\n"))
}

fn build_chunk_prefix(
    bot_header: Option<&str>,
    prior_lines: &[String],
    max_chunk_chars: usize,
) -> String {
    let mut prefix = String::new();
    if let Some(header) = bot_header {
        let cap = max_chunk_chars / 3;
        prefix.push_str(&truncate_chars_ellipsis(header, cap.max(64)));
        prefix.push_str("\n\n");
    }
    if !prior_lines.is_empty() {
        let prior_cap = max_chunk_chars / 3;
        let joined = prior_lines.join("\n");
        let clipped = truncate_chars_ellipsis(&joined, prior_cap.max(48));
        prefix.push_str("[PRIOR CONTEXT - DO NOT RE-EXTRACT]\n");
        prefix.push_str(&clipped);
        prefix.push_str("\n\n");
    }
    prefix.push_str("[NEW EVENTS - EXTRACT FROM BELOW]\n");
    prefix
}

fn render_parts_text(parts: &[Part]) -> String {
    let mut segments = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    segments.push(trimmed.to_owned());
                }
            }
            Part::Blob { mime, name, .. } => {
                let label = name.as_deref().unwrap_or(mime.as_str());
                segments.push(format!("[attachment: {label}]"));
            }
            Part::Data { kind, .. } => {
                segments.push(format!("[data: {kind}]"));
            }
        }
    }
    segments.join("\n")
}

fn extract_call_parts_text(call: &CapabilityCall) -> String {
    let Some(parts_val) = call.args.get("parts") else {
        return call
            .args
            .get("text")
            .and_then(Value::as_str)
            .map_or_default(str::trim)
            .to_owned();
    };
    if let Ok(parts) = serde_json::from_value::<Vec<Part>>(parts_val.clone()) {
        return render_parts_text(&parts);
    }
    if let Some(arr) = parts_val.as_array() {
        let mut texts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    texts.push(trimmed.to_owned());
                }
            } else if let Some(s) = item.get("text").and_then(Value::as_str) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    texts.push(trimmed.to_owned());
                }
            }
        }
        return texts.join("\n");
    }
    String::new()
}

fn extract_send_target(call: &CapabilityCall) -> (Option<String>, Option<SourceId>) {
    let Some(target) = call.args.get("target") else {
        return (None, None);
    };
    let raw_id = target
        .as_str()
        .or_else(|| target.get("id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(raw) = raw_id else {
        return (None, None);
    };
    let source_id = if raw.starts_with("bot:") {
        None
    } else {
        SourceId::new(raw).ok()
    };
    (Some(raw.to_owned()), source_id)
}

fn is_bot_source(src: &Source) -> bool {
    src.kind == "bot" || src.id.as_str().starts_with("bot:")
}

fn external_channel_id(src: &Source) -> Option<SourceId> {
    if is_bot_source(src) || src.kind == "kernel" || src.kind == "cron" {
        None
    } else {
        Some(src.id.clone())
    }
}

fn strip_leading_bracket_tags(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            s = &rest[end + 1..];
            continue;
        }
        return trimmed;
    }
}

fn collapse_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_blank = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !prev_blank && !out.is_empty() {
                out.push('\n');
                prev_blank = true;
            }
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(trimmed);
            prev_blank = false;
        }
    }
    out
}
