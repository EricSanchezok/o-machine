// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic `Timeline::Bot(id)` chronological process-block projection, sender
//! attribution stripping, live `Signal::Stream` reconciliation with seamless orphan merging,
//! and bounded tool argument/output formatters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use proto::BlobId;
use proto::Value;
use proto::event::{Event, EventKind, Part, StreamFrame};

use crate::contract::{
    BotDetail, BotProcessBlock, BotProcessItem, BotRunState, BotSummary, BotThreadMessage,
    BotThreadSnapshot, BotToolCall, BotToolStatus, ChatMessageRole, ChatPart,
};
use crate::runtime::chat::{classify_message_origin, now_epoch_ms, page_reaches_oldest};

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
pub struct BotThreadState {
    detail: BotDetail,
    self_source_id: String,
    committed: BTreeMap<u64, Event>,
    projected_committed: Vec<BotThreadMessage>,
    presign_cache: HashMap<String, CachedPresign>,
    optimistic_user: Option<BotThreadMessage>,
    live_turn_id: Option<u64>,
    live_turn_started_at_ms: Option<i64>,
    live_process: Option<BotProcessBlock>,
    live_step_started: HashMap<String, Instant>,
    live_reasoning_started: Option<Instant>,
    live_reasoning_seq: u64,
    live_text: String,
    has_more_history: bool,
    /// Highest committed event ID observed while this Bot was NOT `Running`, preventing a
    /// previous completed turn's trailing tool-only orphan from merging into a newly woken turn.
    idle_watermark_event_id: Option<u64>,
}

impl BotThreadState {
    /// Creates a fresh open thread projection from a fetched [`BotDetail`].
    pub fn new(detail: BotDetail, self_source_id: String) -> Self {
        let initial_started =
            (detail.status == BotRunState::Running).then_some(detail.updated_at_ms);
        Self {
            detail,
            self_source_id,
            committed: BTreeMap::new(),
            projected_committed: Vec::new(),
            presign_cache: HashMap::new(),
            optimistic_user: None,
            live_turn_id: None,
            live_turn_started_at_ms: initial_started,
            live_process: None,
            live_step_started: HashMap::new(),
            live_reasoning_started: None,
            live_reasoning_seq: 0,
            live_text: String::new(),
            has_more_history: false,
            idle_watermark_event_id: None,
        }
    }

    #[inline]
    pub(crate) fn bot_id(&self) -> &str {
        &self.detail.id
    }

    pub(crate) fn replace_detail(&mut self, detail: BotDetail) {
        let now_running = detail.status == BotRunState::Running;
        if now_running && self.live_turn_started_at_ms.is_none() {
            self.live_turn_started_at_ms = Some(now_epoch_ms());
        }
        self.detail = detail;
        if !now_running {
            self.clear_stale_live_state();
        }
    }

    pub(crate) fn status(&self) -> BotRunState {
        self.detail.status
    }

    /// Applies full live summary metadata (`name`, `role`, `model`, `reasoning_effort`, `project`,
    /// `status`, `status_note`, `updated_at_ms`) from `Signal::BotUpdated`.
    pub fn apply_bot_summary(&mut self, summary: &BotSummary) {
        self.detail.model.clone_from(&summary.model);
        self.detail.reasoning_effort = summary.reasoning_effort;
        self.detail.project.clone_from(&summary.project);
        self.update_live_summary(
            Some(&summary.name),
            summary.role.as_deref(),
            summary.status,
            summary.status_note.as_deref(),
            summary.updated_at_ms,
        );
    }

    /// Applies live status / summary updates from `Signal::BotStatusChanged` or `Signal::BotUpdated`.
    pub fn update_live_summary(
        &mut self,
        name: Option<&str>,
        role: Option<&str>,
        status: BotRunState,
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
        if status == BotRunState::Running {
            if self.live_turn_started_at_ms.is_none() {
                self.live_turn_started_at_ms = Some(now_epoch_ms());
            }
        } else {
            self.clear_stale_live_state();
        }
    }

    /// Records an optimistic outgoing user message before `EventAppended` confirms persistence.
    pub fn record_optimistic_user(&mut self, id: String, parts: Vec<ChatPart>) {
        let ts = now_epoch_ms();
        self.live_turn_started_at_ms = Some(ts);
        self.optimistic_user = Some(BotThreadMessage {
            id,
            event_id: None,
            role: ChatMessageRole::User,
            origin: None,
            parts,
            process: None,
            timestamp_ms: ts,
        });
    }

    pub(crate) fn clear_optimistic_user(&mut self) {
        self.optimistic_user = None;
        if self.detail.status != BotRunState::Running && self.live_process.is_none() {
            self.live_turn_started_at_ms = None;
        }
    }

    pub(in crate::runtime) fn clear_attachment_urls(&mut self) {
        self.presign_cache.clear();
        for message in self
            .projected_committed
            .iter_mut()
            .chain(self.optimistic_user.iter_mut())
        {
            crate::runtime::blob::clear_attachment_urls(&mut message.parts);
        }
    }

    pub(crate) fn cached_presigned_url(&self, blob_id: &str) -> Option<(String, i64)> {
        let now_ms = now_epoch_ms();
        self.presign_cache
            .get(blob_id)
            .filter(|entry| entry.expires_at_ms - now_ms > PRESIGN_REFRESH_MARGIN_MS)
            .map(|entry| (entry.url.clone(), entry.expires_at_ms))
    }

    pub(crate) fn record_presigned_url(&mut self, blob_id: &str, url: &str, expires_at_ms: i64) {
        let now_ms = now_epoch_ms();
        self.presign_cache
            .retain(|_, entry| entry.expires_at_ms > now_ms);
        self.presign_cache.insert(
            blob_id.to_owned(),
            CachedPresign {
                url: url.to_owned(),
                expires_at_ms,
            },
        );
        self.rebuild_projected_committed();
    }

    fn rebuild_projected_committed(&mut self) {
        let now_ms = now_epoch_ms();
        let events: Vec<Event> = self.committed.values().cloned().collect();
        self.projected_committed =
            project_bot_timeline(&events, Some(self.self_source_id.as_str()), |blob_id| {
                self.presign_cache
                    .get(blob_id)
                    .filter(|c| c.expires_at_ms > now_ms)
                    .map(|c| c.url.clone())
            });
    }

    /// After an absence longer than the catch-up window, keep an explicit path
    /// to load older events instead of splicing two disconnected pages together.
    pub(super) fn refresh_recent_events(
        &mut self,
        events: &[Event],
        has_more: bool,
    ) -> Vec<BlobId> {
        if has_more
            && let (Some(first), Some(last)) = (events.first(), self.committed.keys().next_back())
            && first.id > *last
        {
            self.committed.clear();
        }
        self.ingest_events(events, Some(has_more))
    }

    /// Ingests a historical, initial-open, or reconnect `events_before` page of `Timeline::Bot`
    /// events without allowing historical assistant timestamps to overwrite the live turn clock.
    pub fn ingest_events(&mut self, events: &[Event], has_more: Option<bool>) -> Vec<BlobId> {
        if let Some(more) = has_more
            && page_reaches_oldest(events, self.committed.keys().next().copied())
        {
            self.has_more_history = more;
        }
        let prev_max_id = self.committed.keys().next_back().copied();
        let mut tail_saw_user = false;
        let mut tail_saw_assistant = false;
        let mut tail_saw_visible_assistant = false;
        let mut tail_saw_terminal_assistant = false;
        let mut tail_committed_call_ids = HashSet::new();

        for ev in events {
            let is_tail = prev_max_id.is_none_or(|max_id| ev.id > max_id);
            if is_tail {
                match &ev.kind {
                    EventKind::User { .. } => tail_saw_user = true,
                    EventKind::Assistant(turn) => {
                        tail_saw_assistant = true;
                        if turn.parts.iter().any(is_visible_part) {
                            tail_saw_visible_assistant = true;
                        }
                        if turn.calls.is_empty() {
                            tail_saw_terminal_assistant = true;
                        }
                        for call in &turn.calls {
                            tail_committed_call_ids.insert(call.call_id.clone());
                        }
                    }
                    EventKind::CapabilityResult { call_id, .. } => {
                        tail_committed_call_ids.insert(call_id.clone());
                    }
                }
            }
            self.committed.insert(ev.id, ev.clone());
        }

        if tail_saw_user {
            self.optimistic_user = None;
        }

        let latest_is_terminal_assistant = self.latest_event_is_terminal_assistant();
        let initial_terminal_assistant = prev_max_id.is_none() && latest_is_terminal_assistant;
        let prune_reasoning =
            (prev_max_id.is_some() && tail_saw_assistant) || initial_terminal_assistant;
        if prune_reasoning || !tail_committed_call_ids.is_empty() {
            self.prune_committed_live_items(prune_reasoning, &tail_committed_call_ids);
        }

        if self.detail.status != BotRunState::Running {
            self.idle_watermark_event_id = self.committed.keys().next_back().copied();
            self.live_turn_started_at_ms = None;
        } else if prev_max_id.is_none() || tail_saw_user || tail_saw_assistant {
            if (prev_max_id.is_some()
                && (tail_saw_visible_assistant || tail_saw_terminal_assistant))
                || initial_terminal_assistant
            {
                self.live_text.clear();
                self.live_reasoning_started = None;
            }
            if let Some(anchor) = self.active_turn_clock_anchor_ms() {
                self.live_turn_started_at_ms = Some(anchor);
                if let Some(ref mut block) = self.live_process {
                    block.started_at_ms = Some(anchor);
                }
            } else if initial_terminal_assistant
                || (tail_saw_assistant && latest_is_terminal_assistant)
            {
                self.live_turn_started_at_ms = None;
                if self
                    .live_process
                    .as_ref()
                    .is_some_and(|block| block.last_error.is_none())
                {
                    self.live_process = None;
                }
            }
        }

        self.rebuild_projected_committed();
        self.collect_uncached_blobs(events)
    }

    /// Ingests one live `Signal::EventAppended` for this Bot, resetting or advancing the active
    /// work-block clock strictly from the newly committed causal boundary.
    pub fn ingest_live_event(&mut self, event: &Event) -> Vec<BlobId> {
        let prev_max_id = self.committed.keys().next_back().copied();
        let is_new_tail = prev_max_id.is_none_or(|max_id| event.id > max_id);
        self.committed.insert(event.id, event.clone());

        if is_new_tail {
            let is_user = matches!(event.kind, EventKind::User { .. });

            match &event.kind {
                EventKind::User { .. } => {
                    self.optimistic_user = None;
                    self.live_turn_started_at_ms = Some(event.created_at);
                    if let Some(ref mut block) = self.live_process {
                        block.started_at_ms = Some(event.created_at);
                    }
                }
                EventKind::Assistant(turn) => {
                    let committed_call_ids: HashSet<String> =
                        turn.calls.iter().map(|c| c.call_id.clone()).collect();
                    self.prune_committed_live_items(true, &committed_call_ids);
                    let has_visible = turn.parts.iter().any(is_visible_part);
                    if has_visible || turn.calls.is_empty() {
                        self.live_text.clear();
                        self.live_reasoning_started = None;
                    }
                    if turn.calls.is_empty() {
                        // Terminal assistant turn (visible or silent): never carry its timestamp
                        // into a future turn.
                        self.live_turn_started_at_ms = None;
                        if self
                            .live_process
                            .as_ref()
                            .is_some_and(|block| block.last_error.is_none())
                        {
                            self.live_process = None;
                        }
                    } else if has_visible {
                        // Intermediate narrative beat with continuing tool calls: advance the
                        // next work block's clock anchor cleanly to this beat.
                        self.live_turn_started_at_ms = Some(event.created_at);
                        if let Some(ref mut block) = self.live_process {
                            block.started_at_ms = Some(event.created_at);
                        }
                    }
                }
                EventKind::CapabilityResult { call_id, .. } => {
                    let committed_call_ids = HashSet::from([call_id.clone()]);
                    self.prune_committed_live_items(false, &committed_call_ids);
                }
            }

            if !is_user
                && self.detail.status != BotRunState::Running
                && self.live_turn_started_at_ms.is_none()
                && self.live_process.is_none()
            {
                self.idle_watermark_event_id = self.committed.keys().next_back().copied();
                self.live_turn_started_at_ms = None;
            }
        }

        self.rebuild_projected_committed();
        self.collect_uncached_blobs(std::slice::from_ref(event))
    }

    /// Applies one live `Signal::Stream` frame for this Bot and returns `true` when visible state changed.
    pub fn apply_stream_frame(&mut self, turn_id: u64, frame: &StreamFrame) -> bool {
        if turn_id > 0
            && self.live_turn_id != Some(turn_id)
            && !matches!(frame, StreamFrame::End { .. })
        {
            let now_ms = now_epoch_ms();
            self.live_turn_id = Some(turn_id);
            let started_at_ms = self.live_turn_started_at_ms.unwrap_or(now_ms);
            self.live_turn_started_at_ms = Some(started_at_ms);
            self.live_process = Some(BotProcessBlock {
                turn_id: Some(turn_id),
                started_at_ms: Some(started_at_ms),
                ..BotProcessBlock::default()
            });
            self.live_step_started.clear();
            self.live_reasoning_started = None;
            self.live_text.clear();
        }

        match frame {
            StreamFrame::Reasoning { text } => {
                if text.is_empty() {
                    return false;
                }
                self.append_live_reasoning(turn_id, text);
                true
            }
            StreamFrame::Text { text } => {
                if text.is_empty() {
                    return false;
                }
                self.finalize_live_reasoning_duration();
                append_bounded(&mut self.live_text, text, MAX_LIVE_TEXT_CHARS);
                true
            }
            StreamFrame::CapabilityCall {
                call_id,
                name,
                args,
            } => {
                self.finalize_live_reasoning_duration();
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
                self.finalize_live_reasoning_duration();
                let block = self.ensure_live_process(turn_id);
                block.last_error = Some(message.clone());
                true
            }
            StreamFrame::End { .. } => {
                let had_live = self.live_process.is_some() || !self.live_text.is_empty();
                self.live_turn_id = None;
                self.live_turn_started_at_ms = None;
                self.live_process = None;
                self.live_step_started.clear();
                self.live_reasoning_started = None;
                self.live_text.clear();
                had_live
            }
            StreamFrame::TrajectoryBound { .. }
            | StreamFrame::TrajectoryCoalesced { .. }
            | StreamFrame::TrajectoryRebased { .. } => false,
        }
    }

    /// Projects the current UI snapshot for this opened Bot thread.
    pub fn snapshot(&self) -> BotThreadSnapshot {
        let mut messages = self.projected_committed.clone();
        if let Some(ref pending) = self.optimistic_user {
            messages.push(pending.clone());
        }

        let is_active = self.detail.status == BotRunState::Running
            || self.live_process.is_some()
            || !self.live_text.is_empty();
        let latest_is_terminal = self.latest_event_is_terminal_assistant();
        let can_merge_orphan = !latest_is_terminal
            && self.idle_watermark_event_id.is_none_or(|wm| {
                messages
                    .last()
                    .and_then(|msg| msg.event_id)
                    .is_some_and(|id| id > wm)
            });
        let mut live_process = if is_active {
            if can_merge_orphan {
                merge_orphan_process_into_live(&mut messages, self.live_process.clone())
            } else {
                self.live_process.clone()
            }
        } else {
            None
        };

        if self.detail.status == BotRunState::Running
            && live_process.is_none()
            && self.live_text.is_empty()
            && !latest_is_terminal
        {
            live_process = Some(BotProcessBlock {
                turn_id: self.live_turn_id,
                started_at_ms: self
                    .live_turn_started_at_ms
                    .or(Some(self.detail.updated_at_ms)),
                ..BotProcessBlock::default()
            });
        }

        BotThreadSnapshot {
            detail: self.detail.clone(),
            messages,
            live_process,
            live_text: self.live_text.clone(),
            has_more_history: self.has_more_history,
            oldest_event_id: self.committed.keys().next().copied(),
        }
    }

    /// Returns `true` when the latest committed timeline event is already a final (no-call)
    /// assistant reply and no newer optimistic user message is pending — avoiding a phantom
    /// "思考中" placeholder during the brief window between `EventAppended` and `BotStatusChanged(Idle)`.
    fn latest_event_is_terminal_assistant(&self) -> bool {
        self.optimistic_user.is_none()
            && self.committed.values().next_back().is_some_and(
                |ev| matches!(&ev.kind, EventKind::Assistant(turn) if turn.calls.is_empty()),
            )
    }

    /// Derives the start timestamp of the currently active work block strictly from the active
    /// turn's committed tail (never crossing back before the latest `User` event, a terminal
    /// no-call `Assistant` reply, or `idle_watermark_event_id`).
    fn active_turn_clock_anchor_ms(&self) -> Option<i64> {
        let watermark = self.idle_watermark_event_id;
        let tail: Vec<&Event> = self
            .committed
            .values()
            .filter(|ev| watermark.is_none_or(|wm| ev.id > wm))
            .collect();
        let last = *tail.last()?;
        if matches!(&last.kind, EventKind::Assistant(turn) if turn.calls.is_empty()) {
            return None;
        }

        let start_idx = tail
            .iter()
            .rposition(|ev| matches!(ev.kind, EventKind::User { .. }))
            .unwrap_or(0);
        let turn_slice = &tail[start_idx..];

        for ev in turn_slice.iter().rev() {
            if let EventKind::Assistant(turn) = &ev.kind {
                if turn.calls.is_empty() {
                    return None;
                }
                if turn.parts.iter().any(is_visible_part) {
                    return Some(ev.created_at);
                }
            }
        }
        turn_slice.first().map(|ev| ev.created_at)
    }

    pub(crate) fn committed_events(&self) -> Vec<Event> {
        self.committed.values().cloned().collect()
    }

    fn ensure_live_process(&mut self, turn_id: u64) -> &mut BotProcessBlock {
        let fallback_start = self.live_turn_started_at_ms.unwrap_or_else(now_epoch_ms);
        self.live_process.get_or_insert_with(|| BotProcessBlock {
            turn_id: (turn_id > 0).then_some(turn_id),
            started_at_ms: Some(fallback_start),
            ..BotProcessBlock::default()
        })
    }

    fn append_live_reasoning(&mut self, turn_id: u64, delta: &str) {
        let should_append = matches!(
            self.live_process
                .as_ref()
                .and_then(|block| block.items.last()),
            Some(BotProcessItem::Reasoning { .. })
        );
        if should_append {
            if let Some(BotProcessItem::Reasoning { text, .. }) = self
                .live_process
                .as_mut()
                .and_then(|block| block.items.last_mut())
            {
                append_bounded(text, delta, MAX_THINKING_CHARS);
            }
            return;
        }

        self.live_reasoning_seq = self.live_reasoning_seq.saturating_add(1);
        let id = format!("live-r-{}", self.live_reasoning_seq);
        self.live_reasoning_started = Some(Instant::now());
        let block = self.ensure_live_process(turn_id);
        let mut buf = String::new();
        append_bounded(&mut buf, delta, MAX_THINKING_CHARS);
        block.items.push(BotProcessItem::Reasoning {
            id,
            text: buf,
            duration_ms: None,
        });
    }

    fn finalize_live_reasoning_duration(&mut self) {
        let Some(started) = self.live_reasoning_started.take() else {
            return;
        };
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Some(BotProcessItem::Reasoning { duration_ms, .. }) = self
            .live_process
            .as_mut()
            .and_then(|block| block.items.last_mut())
            && duration_ms.is_none()
        {
            *duration_ms = Some(elapsed_ms);
        }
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
        let block = self.ensure_live_process(turn_id);
        block.active_capability = Some(name.to_owned());
        let call = BotToolCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            args_summary: summarize_tool_args(args),
            args_json: format_tool_args_json(args),
            status: BotToolStatus::Running,
            output_summary: None,
            output_text: None,
            duration_ms: None,
        };
        if let Some(existing) = find_tool_call_mut(&mut block.items, call_id) {
            *existing = call;
        } else {
            block.items.push(BotProcessItem::ToolCall { call });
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
        let block = self.ensure_live_process(turn_id);
        let (output_summary, output_text) = format_tool_output(parts);
        let status = if is_error {
            BotToolStatus::Error
        } else if staged {
            BotToolStatus::Staged
        } else {
            BotToolStatus::Ok
        };
        if let Some(call) = find_tool_call_mut(&mut block.items, call_id) {
            call.status = status;
            call.output_summary = output_summary;
            call.output_text = output_text;
            call.duration_ms = duration_ms;
        }
        block.active_capability = active_running_tool_name(&block.items);
    }

    fn prune_committed_live_items(
        &mut self,
        saw_assistant: bool,
        committed_call_ids: &HashSet<String>,
    ) {
        let Some(ref mut block) = self.live_process else {
            return;
        };
        block.items.retain(|item| match item {
            BotProcessItem::Reasoning { .. } => !saw_assistant,
            BotProcessItem::ToolCall { call } => !committed_call_ids.contains(&call.call_id),
        });
        block.active_capability = active_running_tool_name(&block.items);
        if block.items.is_empty() && block.last_error.is_none() {
            self.live_process = None;
        }
    }

    fn clear_stale_live_state(&mut self) {
        self.live_turn_id = None;
        self.live_turn_started_at_ms = None;
        self.live_step_started.clear();
        self.live_reasoning_started = None;
        self.idle_watermark_event_id = self.committed.keys().next_back().copied();
        if let Some(ref mut block) = self.live_process {
            if block.last_error.is_none() {
                self.live_process = None;
            } else {
                block.active_capability = None;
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

/// Pops a trailing committed process-only orphan message (from earlier steps in the same active
/// tool loop) and prepends it cleanly onto the active `live_process` block so the UI renders
/// strictly one continuous live work block with an unbroken elapsed clock and zero duplicate calls.
pub fn merge_orphan_process_into_live(
    messages: &mut Vec<BotThreadMessage>,
    live_process: Option<BotProcessBlock>,
) -> Option<BotProcessBlock> {
    let has_trailing_orphan = messages.last().is_some_and(|msg| {
        msg.role == ChatMessageRole::Assistant && msg.parts.is_empty() && msg.process.is_some()
    });
    if !has_trailing_orphan {
        return live_process;
    }

    let orphan = messages.pop().and_then(|msg| msg.process)?;
    let Some(mut live) = live_process else {
        let active_capability = active_running_tool_name(&orphan.items);
        return Some(BotProcessBlock {
            turn_id: None,
            items: orphan.items,
            started_at_ms: orphan.started_at_ms,
            duration_ms: None,
            active_capability,
            last_error: orphan.last_error,
        });
    };

    let mut seen_calls: HashSet<String> = orphan
        .items
        .iter()
        .filter_map(|item| match item {
            BotProcessItem::ToolCall { call } => Some(call.call_id.clone()),
            BotProcessItem::Reasoning { .. } => None,
        })
        .collect();

    let mut merged_items = orphan.items;
    for item in live.items.drain(..) {
        match &item {
            BotProcessItem::ToolCall { call } => {
                if seen_calls.insert(call.call_id.clone()) {
                    merged_items.push(item);
                }
            }
            BotProcessItem::Reasoning { .. } => merged_items.push(item),
        }
    }

    let started_at_ms = match (orphan.started_at_ms, live.started_at_ms) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let active_capability = live
        .active_capability
        .or_else(|| active_running_tool_name(&merged_items));

    Some(BotProcessBlock {
        turn_id: live.turn_id,
        items: merged_items,
        started_at_ms,
        duration_ms: None,
        active_capability,
        last_error: live.last_error.or(orphan.last_error),
    })
}

#[derive(Default)]
struct PendingProcessBlock {
    first_event_id: Option<u64>,
    started_at_ms: Option<i64>,
    last_timestamp_ms: i64,
    items: Vec<BotProcessItem>,
    call_started_at: HashMap<String, i64>,
}

impl PendingProcessBlock {
    const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn ensure_started(&mut self, event_id: u64, anchor_ts_ms: Option<i64>, fallback_ts_ms: i64) {
        if self.first_event_id.is_none() {
            self.first_event_id = Some(event_id);
        }
        if self.started_at_ms.is_none() {
            self.started_at_ms = anchor_ts_ms.or(Some(fallback_ts_ms));
        }
        self.last_timestamp_ms = fallback_ts_ms;
    }

    fn push_reasoning(
        &mut self,
        event_id: u64,
        blocks: &[proto::event::ReasoningBlock],
        anchor_ts_ms: Option<i64>,
        event_ts_ms: i64,
    ) {
        let non_empty: Vec<&str> = blocks
            .iter()
            .filter_map(|b| b.text.as_deref().map(str::trim))
            .filter(|s| !s.is_empty())
            .collect();
        if non_empty.is_empty() {
            return;
        }
        self.ensure_started(event_id, anchor_ts_ms, event_ts_ms);
        let duration_ms = (non_empty.len() == 1)
            .then(|| positive_diff_ms(anchor_ts_ms, event_ts_ms))
            .flatten();
        for (idx, text) in non_empty.into_iter().enumerate() {
            self.items.push(BotProcessItem::Reasoning {
                id: format!("r-{event_id}-{idx}"),
                text: truncate_chars(text, MAX_THINKING_CHARS),
                duration_ms,
            });
        }
    }

    fn push_calls(
        &mut self,
        event_id: u64,
        calls: &[proto::capability::CapabilityCall],
        event_ts_ms: i64,
    ) {
        if calls.is_empty() {
            return;
        }
        self.ensure_started(event_id, Some(event_ts_ms), event_ts_ms);
        for call in calls {
            self.call_started_at
                .insert(call.call_id.clone(), event_ts_ms);
            self.items.push(BotProcessItem::ToolCall {
                call: BotToolCall {
                    call_id: call.call_id.clone(),
                    name: call.name.clone(),
                    args_summary: summarize_tool_args(&call.args),
                    args_json: format_tool_args_json(&call.args),
                    status: BotToolStatus::Running,
                    output_summary: None,
                    output_text: None,
                    duration_ms: None,
                },
            });
        }
    }

    fn apply_result(&mut self, call_id: &str, parts: &[Part], is_error: bool, event_ts_ms: i64) {
        let (output_summary, output_text) = format_tool_output(parts);
        let status = if is_error {
            BotToolStatus::Error
        } else {
            BotToolStatus::Ok
        };
        let duration_ms = self
            .call_started_at
            .remove(call_id)
            .and_then(|start| positive_diff_ms(Some(start), event_ts_ms));
        if let Some(call) = find_tool_call_mut(&mut self.items, call_id) {
            call.status = status;
            call.output_summary = output_summary;
            call.output_text = output_text;
            call.duration_ms = duration_ms;
            self.last_timestamp_ms = event_ts_ms;
        }
    }

    fn take_block(&mut self, end_ts_ms: i64) -> Option<BotProcessBlock> {
        if self.is_empty() {
            return None;
        }
        let started_at_ms = self.started_at_ms.take();
        let duration_ms = positive_diff_ms(started_at_ms, end_ts_ms);
        let items = std::mem::take(&mut self.items);
        self.first_event_id = None;
        self.call_started_at.clear();
        Some(BotProcessBlock {
            turn_id: None,
            items,
            started_at_ms,
            duration_ms,
            active_capability: None,
            last_error: None,
        })
    }

    fn flush_orphan(&mut self, out: &mut Vec<BotThreadMessage>) {
        if self.is_empty() {
            return;
        }
        let event_id = self.first_event_id;
        let ts = self.last_timestamp_ms;
        if let Some(process) = self.take_block(ts) {
            out.push(BotThreadMessage {
                id: format!("ev-process-{}", event_id.unwrap_or(0)),
                event_id,
                role: ChatMessageRole::Assistant,
                origin: None,
                parts: Vec::new(),
                process: Some(process),
                timestamp_ms: ts,
            });
        }
    }
}

/// Pure chronological projection folding raw `Timeline::Bot(id)` events (`User`, `Assistant`,
/// `CapabilityResult`) into uncollapsed narrative text beats separated by unified chronological
/// [`BotProcessBlock`]s (`reasoning` + `tool_call` in strict causal order with wall-clock durations).
pub fn project_bot_timeline(
    events: &[Event],
    self_source_id: Option<&str>,
    presign_lookup: impl Fn(&str) -> Option<String>,
) -> Vec<BotThreadMessage> {
    let mut out = Vec::with_capacity(events.len());
    let mut pending = PendingProcessBlock::default();
    let mut prev_event_ts_ms: Option<i64> = None;

    for ev in events {
        match &ev.kind {
            EventKind::User { parts } => {
                pending.flush_orphan(&mut out);
                let origin = classify_message_origin(self_source_id, ev.source.as_ref(), parts);
                let cleaned_parts = strip_bot_attribution(parts);
                let ui_parts = project_parts(&cleaned_parts, &presign_lookup);
                prev_event_ts_ms = Some(ev.created_at);
                if ui_parts.is_empty() {
                    continue;
                }
                out.push(BotThreadMessage {
                    id: format!("ev-{}", ev.id),
                    event_id: Some(ev.id),
                    role: ChatMessageRole::User,
                    origin,
                    parts: ui_parts,
                    process: None,
                    timestamp_ms: ev.created_at,
                });
            }
            EventKind::Assistant(turn) => {
                // Within one AssistantTurn, causal order is strictly: reasoning -> visible parts -> calls.
                pending.push_reasoning(ev.id, &turn.reasoning, prev_event_ts_ms, ev.created_at);

                let ui_parts = project_parts(&turn.parts, &presign_lookup);
                if !ui_parts.is_empty() {
                    let process = pending.take_block(ev.created_at);
                    out.push(BotThreadMessage {
                        id: format!("ev-{}", ev.id),
                        event_id: Some(ev.id),
                        role: ChatMessageRole::Assistant,
                        origin: None,
                        parts: ui_parts,
                        process,
                        timestamp_ms: ev.created_at,
                    });
                }

                pending.push_calls(ev.id, &turn.calls, ev.created_at);
                prev_event_ts_ms = if turn.calls.is_empty() {
                    None
                } else {
                    Some(ev.created_at)
                };
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                pending.apply_result(call_id, parts, *is_error, ev.created_at);
                prev_event_ts_ms = Some(ev.created_at);
            }
        }
    }

    pending.flush_orphan(&mut out);
    out
}

fn find_tool_call_mut<'a>(
    items: &'a mut [BotProcessItem],
    call_id: &str,
) -> Option<&'a mut BotToolCall> {
    items.iter_mut().rev().find_map(|item| match item {
        BotProcessItem::ToolCall { call } if call.call_id == call_id => Some(call),
        _ => None,
    })
}

fn active_running_tool_name(items: &[BotProcessItem]) -> Option<String> {
    items.iter().rev().find_map(|item| match item {
        BotProcessItem::ToolCall { call } if call.status == BotToolStatus::Running => {
            Some(call.name.clone())
        }
        _ => None,
    })
}

fn positive_diff_ms(start_ms: Option<i64>, end_ms: i64) -> Option<u64> {
    let start = start_ms?;
    let diff = end_ms.checked_sub(start)?;
    (diff > 0).then(|| u64::try_from(diff).ok()).flatten()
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
            Part::Data { .. } => {
                if let Some(document_id) = om_ext_ui::contract::document_id(part) {
                    out.push(ChatPart::Presentation {
                        document_id: document_id.to_string(),
                    });
                }
            }
        }
    }
    out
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

/// Formats bounded pretty-printed JSON arguments for expandable Bot tool-step inspection.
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
