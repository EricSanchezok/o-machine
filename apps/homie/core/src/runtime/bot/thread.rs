// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic `Timeline::Bot(id)` event folding, sender attribution stripping,
//! live `Signal::Stream` trace reconciliation, and bounded tool argument/output formatters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use proto::BlobId;
use proto::Value;
use proto::event::{Event, EventKind, Part, Source, StreamFrame};

use crate::contract::{
    BotDetail, BotExecutionTrace, BotSenderKind, BotThreadMessage, BotThreadSnapshot, BotToolCall,
    BotToolStatus, ChatMessageRole, ChatPart,
};
use crate::runtime::chat::now_epoch_ms;

const PRESIGN_REFRESH_MARGIN_MS: i64 = 30_000;
const MAX_ARGS_SUMMARY_CHARS: usize = 72;
const MAX_OUTPUT_SUMMARY_CHARS: usize = 80;
const MAX_ARGS_JSON_CHARS: usize = 4_096;
const MAX_OUTPUT_TEXT_CHARS: usize = 6_144;
const MAX_THINKING_CHARS: usize = 16_384;
const MAX_LIVE_TEXT_CHARS: usize = 65_536;

const PRIORITY_ARG_KEYS: &[&str] = &[
    "command", "cmd", "path", "file", "query", "q", "name", "to", "bot_id", "title", "content",
    "text", "url", "action", "op", "id",
];

#[derive(Debug, Clone)]
struct CachedPresign {
    url: String,
    expires_at_ms: i64,
}

/// In-memory projection of the single currently opened specialist `Bot` thread.
#[derive(Debug)]
pub(crate) struct BotThreadState {
    detail: BotDetail,
    committed: BTreeMap<u64, Event>,
    presign_cache: HashMap<String, CachedPresign>,
    optimistic_user: Option<BotThreadMessage>,
    live_turn_id: Option<u64>,
    live_trace: Option<BotExecutionTrace>,
    live_step_started: HashMap<String, Instant>,
    live_text: String,
    has_more_history: bool,
}

impl BotThreadState {
    pub(crate) fn new(detail: BotDetail) -> Self {
        Self {
            detail,
            committed: BTreeMap::new(),
            presign_cache: HashMap::new(),
            optimistic_user: None,
            live_turn_id: None,
            live_trace: None,
            live_step_started: HashMap::new(),
            live_text: String::new(),
            has_more_history: false,
        }
    }

    #[inline]
    pub(crate) fn bot_id(&self) -> &str {
        &self.detail.id
    }

    pub(crate) fn replace_detail(&mut self, detail: BotDetail) {
        let now_inactive = !matches!(detail.status, crate::contract::BotRunState::Running);
        self.detail = detail;
        if now_inactive {
            self.clear_stale_running_steps();
        }
    }

    pub(crate) fn update_live_summary(
        &mut self,
        name: Option<&str>,
        role: Option<&str>,
        status: crate::contract::BotRunState,
        status_note: Option<&str>,
        updated_at_ms: i64,
    ) {
        if let Some(n) = name {
            n.clone_into(&mut self.detail.name);
        }
        if let Some(r) = role {
            r.clone_into(&mut self.detail.role);
        }
        self.detail.status = status;
        if let Some(note) = status_note {
            self.detail.status_note = Some(note.to_owned());
        }
        self.detail.updated_at_ms = self.detail.updated_at_ms.max(updated_at_ms);
        if status != crate::contract::BotRunState::Running {
            self.clear_stale_running_steps();
        }
    }

    pub(crate) fn record_optimistic_user(&mut self, id: String, parts: Vec<ChatPart>) {
        self.optimistic_user = Some(BotThreadMessage {
            id,
            event_id: None,
            role: ChatMessageRole::User,
            sender: BotSenderKind::Operator,
            sender_label: None,
            parts,
            trace: None,
            timestamp_ms: now_epoch_ms(),
        });
    }

    pub(crate) fn clear_optimistic_user(&mut self) {
        self.optimistic_user = None;
    }

    pub(crate) fn record_presigned_url(&mut self, blob_id: &str, url: &str, expires_at_ms: i64) {
        self.presign_cache.insert(
            blob_id.to_owned(),
            CachedPresign {
                url: url.to_owned(),
                expires_at_ms,
            },
        );
    }

    /// Ingests persisted `Timeline::Bot` events (history page or live `EventAppended`) and returns
    /// any uncached or soon-expiring `BlobId`s requiring `blob.presign` hydration.
    pub(crate) fn ingest_events(
        &mut self,
        events: &[Event],
        has_more: Option<bool>,
    ) -> Vec<BlobId> {
        let mut saw_user = false;
        let mut committed_call_ids = HashSet::new();
        let mut saw_visible_assistant = false;

        for ev in events {
            match &ev.kind {
                EventKind::User { .. } => saw_user = true,
                EventKind::Assistant(turn) => {
                    for call in &turn.calls {
                        committed_call_ids.insert(call.call_id.clone());
                    }
                    if turn.parts.iter().any(is_visible_part) {
                        saw_visible_assistant = true;
                    }
                }
                EventKind::CapabilityResult { call_id, .. } => {
                    committed_call_ids.insert(call_id.clone());
                }
            }
            self.committed.insert(ev.id, ev.clone());
        }

        if let Some(more) = has_more {
            self.has_more_history = more;
        }
        if saw_user {
            self.optimistic_user = None;
        }
        if !committed_call_ids.is_empty()
            && let Some(ref mut trace) = self.live_trace
        {
            trace
                .steps
                .retain(|step| !committed_call_ids.contains(&step.call_id));
            trace.active_capability = trace
                .steps
                .iter()
                .rev()
                .find(|s| s.status == BotToolStatus::Running)
                .map(|s| s.name.clone());
            if trace.steps.is_empty()
                && trace.thinking_text.is_empty()
                && trace.last_error.is_none()
            {
                self.live_trace = None;
            }
        }
        if saw_visible_assistant {
            self.live_text.clear();
        }

        self.collect_uncached_blobs(events)
    }

    /// Applies one live `Signal::Stream` frame for this Bot and returns `true` when visible state changed.
    pub(crate) fn apply_stream_frame(&mut self, turn_id: u64, frame: &StreamFrame) -> bool {
        if turn_id > 0 && self.live_turn_id != Some(turn_id) {
            self.live_turn_id = Some(turn_id);
            self.live_trace = Some(BotExecutionTrace {
                turn_id: Some(turn_id),
                ..BotExecutionTrace::default()
            });
            self.live_step_started.clear();
            self.live_text.clear();
        }

        match frame {
            StreamFrame::Reasoning { text } => {
                if text.is_empty() {
                    return false;
                }
                let trace = self.ensure_live_trace(turn_id);
                append_bounded(&mut trace.thinking_text, text, MAX_THINKING_CHARS);
                true
            }
            StreamFrame::Text { text } => {
                if text.is_empty() {
                    return false;
                }
                append_bounded(&mut self.live_text, text, MAX_LIVE_TEXT_CHARS);
                true
            }
            StreamFrame::CapabilityCall {
                call_id,
                name,
                args,
            } => {
                self.record_live_capability_call(turn_id, call_id, name, args);
                true
            }
            StreamFrame::CapabilityResult {
                call_id,
                parts,
                is_error,
                staged,
                ..
            } => {
                self.record_live_capability_result(turn_id, call_id, parts, *is_error, *staged);
                true
            }
            StreamFrame::Error { message, .. } => {
                let trace = self.ensure_live_trace(turn_id);
                trace.last_error = Some(message.clone());
                true
            }
            StreamFrame::End { .. } => {
                let had_live = self.live_trace.is_some() || !self.live_text.is_empty();
                self.live_turn_id = None;
                self.live_trace = None;
                self.live_step_started.clear();
                self.live_text.clear();
                had_live
            }
            StreamFrame::TrajectoryBound { .. }
            | StreamFrame::TrajectoryCoalesced { .. }
            | StreamFrame::TrajectoryRebased { .. } => false,
        }
    }

    pub(crate) fn snapshot(&self) -> BotThreadSnapshot {
        let now_ms = now_epoch_ms();
        let events: Vec<Event> = self.committed.values().cloned().collect();
        let mut messages = project_bot_timeline(&events, |blob_id| {
            self.presign_cache
                .get(blob_id)
                .filter(|c| c.expires_at_ms > now_ms)
                .map(|c| c.url.clone())
        });
        if let Some(ref pending) = self.optimistic_user {
            messages.push(pending.clone());
        }
        BotThreadSnapshot {
            detail: self.detail.clone(),
            messages,
            live_trace: self.live_trace.clone(),
            live_text: self.live_text.clone(),
            has_more_history: self.has_more_history,
            oldest_event_id: self.committed.keys().next().copied(),
        }
    }

    pub(crate) fn committed_events(&self) -> Vec<Event> {
        self.committed.values().cloned().collect()
    }

    fn ensure_live_trace(&mut self, turn_id: u64) -> &mut BotExecutionTrace {
        self.live_trace.get_or_insert_with(|| BotExecutionTrace {
            turn_id: (turn_id > 0).then_some(turn_id),
            ..BotExecutionTrace::default()
        })
    }

    fn record_live_capability_call(
        &mut self,
        turn_id: u64,
        call_id: &str,
        name: &str,
        args: &Value,
    ) {
        self.live_step_started
            .insert(call_id.to_owned(), Instant::now());
        let trace = self.ensure_live_trace(turn_id);
        trace.active_capability = Some(name.to_owned());
        let step = BotToolCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            args_summary: summarize_tool_args(args),
            args_json: format_tool_args_json(args),
            status: BotToolStatus::Running,
            output_summary: None,
            output_text: None,
            duration_ms: None,
        };
        if let Some(existing) = trace.steps.iter_mut().find(|s| s.call_id == call_id) {
            *existing = step;
        } else {
            trace.steps.push(step);
        }
    }

    fn record_live_capability_result(
        &mut self,
        turn_id: u64,
        call_id: &str,
        parts: &[Part],
        is_error: bool,
        staged: bool,
    ) {
        let duration_ms = self
            .live_step_started
            .remove(call_id)
            .map(|t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX));
        let trace = self.ensure_live_trace(turn_id);
        let (output_summary, output_text) = format_tool_output(parts);
        let status = if is_error {
            BotToolStatus::Error
        } else if staged {
            BotToolStatus::Staged
        } else {
            BotToolStatus::Ok
        };
        if let Some(step) = trace.steps.iter_mut().find(|s| s.call_id == call_id) {
            step.status = status;
            step.output_summary = output_summary;
            step.output_text = output_text;
            step.duration_ms = duration_ms;
        }
        trace.active_capability = trace
            .steps
            .iter()
            .rev()
            .find(|s| s.status == BotToolStatus::Running)
            .map(|s| s.name.clone());
    }

    fn clear_stale_running_steps(&mut self) {
        self.live_turn_id = None;
        self.live_step_started.clear();
        if let Some(ref mut trace) = self.live_trace {
            if trace.last_error.is_none() {
                self.live_trace = None;
            } else {
                trace.active_capability = None;
            }
        }
        self.live_text.clear();
    }

    fn collect_uncached_blobs(&self, events: &[Event]) -> Vec<BlobId> {
        let cutoff = now_epoch_ms().saturating_add(PRESIGN_REFRESH_MARGIN_MS);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for ev in events {
            let parts: &[Part] = match &ev.kind {
                EventKind::User { parts } => parts,
                EventKind::Assistant(turn) => &turn.parts,
                EventKind::CapabilityResult { .. } => continue,
            };
            for part in parts {
                if let Part::Blob { id, .. } = part {
                    let cached_fresh = self
                        .presign_cache
                        .get(id.as_str())
                        .is_some_and(|c| c.expires_at_ms > cutoff);
                    if !cached_fresh && seen.insert(id.as_str().to_owned()) {
                        out.push(id.clone());
                    }
                }
            }
        }
        out
    }
}

#[derive(Default)]
struct PendingAssistantRun {
    first_event_id: Option<u64>,
    last_timestamp_ms: i64,
    thinking_chunks: Vec<String>,
    steps: Vec<BotToolCall>,
}

impl PendingAssistantRun {
    fn is_empty(&self) -> bool {
        self.thinking_chunks.is_empty() && self.steps.is_empty()
    }

    fn take_trace(&mut self) -> Option<BotExecutionTrace> {
        if self.is_empty() {
            return None;
        }
        let thinking_text = self.thinking_chunks.join("\n\n");
        let steps = std::mem::take(&mut self.steps);
        self.thinking_chunks.clear();
        self.first_event_id = None;
        Some(BotExecutionTrace {
            turn_id: None,
            thinking_text,
            steps,
            active_capability: None,
            last_error: None,
        })
    }

    fn flush_orphan_trace(&mut self, out: &mut Vec<BotThreadMessage>) {
        if self.is_empty() {
            return;
        }
        let event_id = self.first_event_id;
        let ts = self.last_timestamp_ms;
        let trace = self.take_trace();
        if trace.is_some() {
            out.push(BotThreadMessage {
                id: format!("ev-trace-{}", event_id.unwrap_or(0)),
                event_id,
                role: ChatMessageRole::Assistant,
                sender: BotSenderKind::Operator,
                sender_label: None,
                parts: Vec::new(),
                trace,
                timestamp_ms: ts,
            });
        }
    }
}

/// Pure chronological projection folding raw `Timeline::Bot(id)` events (`User`, `Assistant`,
/// `CapabilityResult`) into UI-ready messages with clean attribution and grouped tool traces.
pub fn project_bot_timeline(
    events: &[Event],
    presign_lookup: impl Fn(&str) -> Option<String>,
) -> Vec<BotThreadMessage> {
    let mut out = Vec::with_capacity(events.len());
    let mut pending = PendingAssistantRun::default();

    for ev in events {
        match &ev.kind {
            EventKind::User { parts } => {
                pending.flush_orphan_trace(&mut out);
                let (sender, sender_label) = classify_bot_sender(ev.source.as_ref(), parts);
                let cleaned_parts = strip_bot_attribution(parts);
                let ui_parts = project_parts(&cleaned_parts, &presign_lookup);
                if ui_parts.is_empty() {
                    continue;
                }
                out.push(BotThreadMessage {
                    id: format!("ev-{}", ev.id),
                    event_id: Some(ev.id),
                    role: ChatMessageRole::User,
                    sender,
                    sender_label,
                    parts: ui_parts,
                    trace: None,
                    timestamp_ms: ev.created_at,
                });
            }
            EventKind::Assistant(turn) => {
                if pending.first_event_id.is_none() {
                    pending.first_event_id = Some(ev.id);
                }
                pending.last_timestamp_ms = ev.created_at;

                for block in &turn.reasoning {
                    if let Some(text) = block.text.as_deref().map(str::trim)
                        && !text.is_empty()
                    {
                        pending.thinking_chunks.push(text.to_owned());
                    }
                }

                let ui_parts = project_parts(&turn.parts, &presign_lookup);
                if !ui_parts.is_empty() && !turn.calls.is_empty() {
                    // Interleaved narration emitted before tool execution: emit narration cleanly,
                    // then record this step's calls so they fold chronologically below it.
                    let trace = pending.take_trace();
                    out.push(BotThreadMessage {
                        id: format!("ev-{}", ev.id),
                        event_id: Some(ev.id),
                        role: ChatMessageRole::Assistant,
                        sender: BotSenderKind::Operator,
                        sender_label: None,
                        parts: ui_parts,
                        trace,
                        timestamp_ms: ev.created_at,
                    });
                    pending.first_event_id = Some(ev.id);
                    pending.last_timestamp_ms = ev.created_at;
                    push_calls(&mut pending.steps, &turn.calls);
                } else {
                    push_calls(&mut pending.steps, &turn.calls);
                    if !ui_parts.is_empty() {
                        let trace = pending.take_trace();
                        out.push(BotThreadMessage {
                            id: format!("ev-{}", ev.id),
                            event_id: Some(ev.id),
                            role: ChatMessageRole::Assistant,
                            sender: BotSenderKind::Operator,
                            sender_label: None,
                            parts: ui_parts,
                            trace,
                            timestamp_ms: ev.created_at,
                        });
                    }
                }
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let (output_summary, output_text) = format_tool_output(parts);
                let status = if *is_error {
                    BotToolStatus::Error
                } else {
                    BotToolStatus::Ok
                };
                if let Some(step) = pending
                    .steps
                    .iter_mut()
                    .rev()
                    .find(|s| s.call_id == *call_id)
                {
                    step.status = status;
                    step.output_summary = output_summary;
                    step.output_text = output_text;
                }
            }
        }
    }

    pending.flush_orphan_trace(&mut out);
    out
}

fn push_calls(steps: &mut Vec<BotToolCall>, calls: &[proto::capability::CapabilityCall]) {
    for call in calls {
        steps.push(BotToolCall {
            call_id: call.call_id.clone(),
            name: call.name.clone(),
            args_summary: summarize_tool_args(&call.args),
            args_json: format_tool_args_json(&call.args),
            status: BotToolStatus::Running,
            output_summary: None,
            output_text: None,
            duration_ms: None,
        });
    }
}

fn is_visible_part(part: &Part) -> bool {
    match part {
        Part::Text { text } => !text.trim().is_empty(),
        Part::Blob { .. } => true,
        Part::Data { .. } => false,
    }
}

fn project_parts(
    parts: &[Part],
    presign_lookup: &impl Fn(&str) -> Option<String>,
) -> Vec<ChatPart> {
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            Part::Text { text } => {
                if !text.trim().is_empty() {
                    out.push(ChatPart::Text { text: text.clone() });
                }
            }
            Part::Blob { id, mime, name } => {
                out.push(ChatPart::Attachment {
                    blob_id: id.as_str().to_owned(),
                    mime: mime.clone(),
                    name: name.clone(),
                    presigned_url: presign_lookup(id.as_str()),
                });
            }
            Part::Data { .. } => {}
        }
    }
    out
}

fn classify_bot_sender(source: Option<&Source>, parts: &[Part]) -> (BotSenderKind, Option<String>) {
    if let Some(src) = source {
        match src.kind.as_str() {
            "foreground" => return (BotSenderKind::Foreground, None),
            "bot" => {
                let name = src
                    .meta
                    .get("bot_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(src.id.as_str().to_owned()));
                return (BotSenderKind::Bot, name);
            }
            "extension" | "cron" | "kernel" => {
                return (BotSenderKind::System, Some(src.id.as_str().to_owned()));
            }
            _ => return (BotSenderKind::Operator, None),
        }
    }
    if let Some(Part::Text { text }) = parts.first() {
        let trimmed = text.trim_start();
        if trimmed.starts_with("[from: foreground]") {
            return (BotSenderKind::Foreground, None);
        }
        if let Some(rest) = trimmed.strip_prefix("[from: bot:") {
            let label = rest.split(']').next().and_then(|inside| {
                inside
                    .split_once('(')
                    .map(|(_, right)| right.trim_end_matches(')').trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .or_else(|| Some(inside.trim().to_owned()))
            });
            return (BotSenderKind::Bot, label);
        }
    }
    (BotSenderKind::Operator, None)
}

/// Strips kernel-prepended `[from: ...]` / `[source: ...]` routing attribution headers from
/// `Timeline::Bot` user message parts while preserving the underlying message body intact.
pub fn strip_bot_attribution(parts: &[Part]) -> Vec<Part> {
    let mut out = parts.to_vec();
    let Some(first) = out.first_mut() else {
        return out;
    };
    let Part::Text { text } = first else {
        return out;
    };
    let trimmed = text.trim_start();
    if !(trimmed.starts_with("[from: ") || trimmed.starts_with("[source: ")) {
        return out;
    }
    let Some(close_idx) = trimmed.find(']') else {
        return out;
    };
    let after = trimmed[close_idx + 1..].trim_start_matches(['\n', '\r', ' ']);
    if after.is_empty() {
        out.remove(0);
    } else {
        *text = after.to_owned();
    }
    out
}

fn append_bounded(buf: &mut String, delta: &str, max_chars: usize) {
    buf.push_str(delta);
    let count = buf.chars().count();
    if count > max_chars {
        let skip = count - max_chars;
        if let Some((byte_idx, _)) = buf.char_indices().nth(skip) {
            buf.drain(..byte_idx);
        }
    }
}

/// Extracts a concise single-line preview of the primary argument(s) from a Bot tool-call JSON object.
pub fn summarize_tool_args(args: &Value) -> String {
    let Some(obj) = args.as_object() else {
        return scalar_arg_value(args).unwrap_or_default();
    };
    if obj.is_empty() {
        return String::new();
    }
    for key in PRIORITY_ARG_KEYS {
        if let Some(val) = obj.get(*key)
            && let Some(preview) = scalar_arg_value(val)
        {
            return preview;
        }
    }
    for (key, val) in obj {
        if let Some(preview) = scalar_arg_value(val) {
            return truncate_chars(&format!("{key}: {preview}"), MAX_ARGS_SUMMARY_CHARS);
        }
    }
    truncate_chars(&args.to_string(), MAX_ARGS_SUMMARY_CHARS)
}

/// Formats bounded pretty-printed JSON arguments for expandable Bot tool-trace inspection.
pub fn format_tool_args_json(args: &Value) -> String {
    let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    truncate_chars(&pretty, MAX_ARGS_JSON_CHARS)
}

/// Formats a Bot capability result into `(single_line_summary, bounded_full_output)`.
pub fn format_tool_output(parts: &[Part]) -> (Option<String>, Option<String>) {
    let mut chunks = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } if !text.trim().is_empty() => chunks.push(text.trim().to_owned()),
            Part::Data { kind, payload } => {
                let pretty =
                    serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string());
                chunks.push(format!("{kind}\n{pretty}"));
            }
            Part::Blob { name, mime, id } => {
                let label = name.as_deref().unwrap_or(id.as_str());
                chunks.push(format!("[{mime}] {label}"));
            }
            Part::Text { .. } => {}
        }
    }
    if chunks.is_empty() {
        return (None, None);
    }
    let full = truncate_chars(&chunks.join("\n\n"), MAX_OUTPUT_TEXT_CHARS);
    let summary = single_line_preview(&full, MAX_OUTPUT_SUMMARY_CHARS);
    (
        (!summary.is_empty()).then_some(summary),
        (!full.is_empty()).then_some(full),
    )
}

fn scalar_arg_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| single_line_preview(trimmed, MAX_ARGS_SUMMARY_CHARS))
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&compact, max_chars)
}
