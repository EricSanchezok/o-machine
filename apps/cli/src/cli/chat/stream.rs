// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, zero-I/O token-by-token streaming state machine ([`StreamRenderer`]) translating
//! incoming [`DataServerFrame`] frames into instant [`StreamOutput::Token`] slices and
//! complete [`StreamOutput::Block`] lines.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;

use host::theme::{ColorMode, accent, error_badge, muted};
use proto::event::{Event, EventKind, StreamFrame};
use proto::wire::DataServerFrame;

use crate::cli::ui::{format_parts_text, truncate_single_line};

/// Rendered output piece produced by [`StreamRenderer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamOutput {
    /// Incremental token slice written immediately (`write! + flush()`) without waiting for `\n`.
    Token(String),
    /// Complete logical line or card block (rendered on its own line).
    Block(String),
}

/// Writes rendered [`StreamOutput`] items directly to `writer` and flushes immediately so
/// token-by-token reasoning and monologue slices appear on screen with zero buffering delay.
pub fn write_stream_outputs(writer: &mut impl Write, outputs: &[StreamOutput]) {
    if outputs.is_empty() {
        return;
    }
    for item in outputs {
        match item {
            StreamOutput::Token(chunk) => {
                let _ = write!(writer, "{chunk}");
            }
            StreamOutput::Block(block) => {
                let _ = writeln!(writer, "{block}");
            }
        }
    }
    let _ = writer.flush();
}

const MAX_TRACKED_STREAM_HISTORY: usize = 512;
const MAX_COALESCE_CHAIN_HOPS: usize = 32;

/// Pure client-side tracker correlating one submitted channel message across asynchronous
/// `DataServerFrame::Ack`, `StreamFrame::TrajectoryBound` (in either order),
/// `StreamFrame::TrajectoryCoalesced` chains, `StreamFrame::TrajectoryRebased`,
/// `StreamFrame::Error`, and `StreamFrame::End`.
#[derive(Debug, Default)]
pub struct TrajectoryTracker {
    pending_key: Option<String>,
    ack_event_id: Option<u64>,
    bound_turn_id: Option<u64>,
    settled: bool,
    error: Option<String>,
    event_to_turn: HashMap<u64, u64>,
    coalesced_into: HashMap<u64, u64>,
    ended_turns: HashSet<u64>,
    turn_errors: HashMap<u64, String>,
}

impl TrajectoryTracker {
    /// Creates an idle [`TrajectoryTracker`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts tracking a newly submitted channel message identified by `idempotency_key`.
    pub fn track_submission(&mut self, idempotency_key: impl Into<String>) {
        self.pending_key = Some(idempotency_key.into());
        self.ack_event_id = None;
        self.bound_turn_id = None;
        self.settled = false;
        self.error = None;
        self.trim_history_if_needed();
    }

    /// Clears active submission state (used on disconnect or forced local cancel).
    pub fn reset_submission(&mut self) {
        self.pending_key = None;
        self.ack_event_id = None;
        self.bound_turn_id = None;
        self.settled = false;
        self.error = None;
    }

    /// Updates tracker state from one incoming [`DataServerFrame`].
    pub fn observe(&mut self, frame: &DataServerFrame) {
        match frame {
            DataServerFrame::Ack {
                idempotency_key,
                event_id,
            } => {
                if self.pending_key.as_deref() == Some(idempotency_key.as_str()) {
                    self.ack_event_id = Some(*event_id);
                    self.resolve_binding_and_settlement();
                }
            }
            DataServerFrame::Stream { turn_id, frame } => match frame {
                StreamFrame::TrajectoryBound { triggers, .. } if *turn_id > 0 => {
                    for trigger in triggers {
                        if let Some(ev_id) = trigger.channel_event_id {
                            self.event_to_turn.insert(ev_id, *turn_id);
                        }
                    }
                    self.resolve_binding_and_settlement();
                }
                StreamFrame::TrajectoryCoalesced { into_turn_id }
                    if *turn_id > 0 && *into_turn_id > 0 =>
                {
                    self.coalesced_into.insert(*turn_id, *into_turn_id);
                    self.resolve_binding_and_settlement();
                }
                StreamFrame::Error { code, message, .. } => {
                    let formatted = format!("{code}: {message}");
                    if *turn_id == 0 {
                        if self.pending_key.is_some() && self.ack_event_id.is_none() {
                            self.error = Some(formatted);
                            self.settled = true;
                        }
                    } else {
                        self.turn_errors.insert(*turn_id, formatted);
                        self.resolve_binding_and_settlement();
                    }
                }
                StreamFrame::End { .. } if *turn_id > 0 => {
                    self.ended_turns.insert(*turn_id);
                    self.resolve_binding_and_settlement();
                }
                _ => {}
            },
            DataServerFrame::Event { .. } | DataServerFrame::Sync { .. } => {}
        }
    }

    /// Returns the server-acknowledged channel event ID for the current submission, if received.
    #[inline]
    #[must_use]
    pub const fn ack_event_id(&self) -> Option<u64> {
        self.ack_event_id
    }

    /// Returns the active (post-coalescing) Foreground `turn_id` bound to the current submission.
    #[inline]
    #[must_use]
    pub const fn bound_turn_id(&self) -> Option<u64> {
        self.bound_turn_id
    }

    /// Returns `true` when `turn_id` is the trajectory currently owning this submission.
    #[inline]
    #[must_use]
    pub const fn is_tracked_turn(&self, turn_id: u64) -> bool {
        turn_id > 0 && matches!(self.bound_turn_id, Some(bound) if bound == turn_id)
    }

    /// Returns `true` once the current submission's final bound trajectory has ended (or its
    /// submission was rejected before `Ack`).
    #[inline]
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.settled
    }

    /// Returns the recorded error string for the tracked submission/turn, if any.
    #[inline]
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn resolve_chain(&self, mut turn_id: u64) -> u64 {
        for _ in 0..MAX_COALESCE_CHAIN_HOPS {
            let Some(&next) = self.coalesced_into.get(&turn_id) else {
                break;
            };
            if next == turn_id {
                break;
            }
            turn_id = next;
        }
        turn_id
    }

    fn resolve_binding_and_settlement(&mut self) {
        if self.bound_turn_id.is_none()
            && let Some(ev_id) = self.ack_event_id
            && let Some(&initial_turn) = self.event_to_turn.get(&ev_id)
        {
            self.bound_turn_id = Some(self.resolve_chain(initial_turn));
        }

        if let Some(current) = self.bound_turn_id {
            let resolved = self.resolve_chain(current);
            self.bound_turn_id = Some(resolved);
            if self.error.is_none()
                && let Some(err) = self.turn_errors.get(&resolved)
            {
                self.error = Some(err.clone());
            }
            if self.ended_turns.contains(&resolved) && !self.coalesced_into.contains_key(&resolved)
            {
                self.settled = true;
            }
        }
    }

    fn trim_history_if_needed(&mut self) {
        if self.event_to_turn.len() > MAX_TRACKED_STREAM_HISTORY {
            self.event_to_turn.clear();
        }
        if self.coalesced_into.len() > MAX_TRACKED_STREAM_HISTORY {
            self.coalesced_into.clear();
        }
        if self.ended_turns.len() > MAX_TRACKED_STREAM_HISTORY {
            self.ended_turns.clear();
        }
        if self.turn_errors.len() > MAX_TRACKED_STREAM_HISTORY {
            self.turn_errors.clear();
        }
    }
}

/// Pure state machine converting [`DataServerFrame`] events into real-time token chunks and blocks.
#[derive(Debug)]
pub struct StreamRenderer {
    mode: ColorMode,
    show_thinking: bool,
    active_turns: BTreeSet<u64>,
    last_stream_turn_id: Option<u64>,
    at_line_start: bool,
    own_user_event_ids: HashSet<u64>,
    last_rendered_event_id: u64,
}

impl StreamRenderer {
    /// Creates a new [`StreamRenderer`] with initial thinking visibility and color mode.
    #[must_use]
    pub fn new(mode: ColorMode, show_thinking: bool) -> Self {
        Self {
            mode,
            show_thinking,
            active_turns: BTreeSet::new(),
            last_stream_turn_id: None,
            at_line_start: true,
            own_user_event_ids: HashSet::new(),
            last_rendered_event_id: 0,
        }
    }

    /// Returns whether live reasoning/monologue telemetry is currently enabled.
    #[inline]
    #[must_use]
    pub const fn show_thinking(&self) -> bool {
        self.show_thinking
    }

    /// Enables or disables live reasoning/monologue telemetry display, closing any open line.
    pub fn set_show_thinking(&mut self, enabled: bool) -> Vec<StreamOutput> {
        self.show_thinking = enabled;
        let mut out = Vec::new();
        if !enabled {
            self.finish_open_line(&mut out);
        }
        out
    }

    /// Ensures any mid-line streamed gutter closes cleanly with `\n` (used on cancel/disconnect).
    pub fn finish_turn(&mut self) -> Vec<StreamOutput> {
        let mut out = Vec::new();
        self.finish_open_line(&mut out);
        self.active_turns.clear();
        self.last_stream_turn_id = None;
        out
    }

    /// Consumes one [`DataServerFrame`] and returns immediate token chunks and blocks to render.
    pub fn handle_frame(&mut self, frame: DataServerFrame) -> Vec<StreamOutput> {
        match frame {
            DataServerFrame::Ack { event_id, .. } => {
                self.own_user_event_ids.insert(event_id);
                Vec::new()
            }
            DataServerFrame::Sync { events, .. } => self.render_synced_events(events),
            DataServerFrame::Event { event } => self.render_live_event(&event),
            DataServerFrame::Stream { turn_id, frame } => self.handle_stream_frame(turn_id, frame),
        }
    }

    fn turn_prefix(&self, turn_id: u64) -> String {
        if turn_id > 0 && self.active_turns.len() >= 2 {
            format!("[#{turn_id}] ")
        } else {
            String::new()
        }
    }

    fn handle_stream_frame(&mut self, turn_id: u64, frame: StreamFrame) -> Vec<StreamOutput> {
        let mut out = Vec::new();
        if turn_id > 0 && !matches!(frame, StreamFrame::End { .. }) {
            self.active_turns.insert(turn_id);
        }
        if self.last_stream_turn_id != Some(turn_id) {
            self.finish_open_line(&mut out);
            self.last_stream_turn_id = (turn_id > 0).then_some(turn_id);
        }
        let prefix = self.turn_prefix(turn_id);

        match frame {
            StreamFrame::TrajectoryBound { .. } => {}
            StreamFrame::TrajectoryCoalesced { into_turn_id } => {
                self.finish_open_line(&mut out);
                out.push(StreamOutput::Block(muted(
                    &format!("  ↷ {prefix}coalesced into turn #{into_turn_id}"),
                    self.mode,
                )));
            }
            StreamFrame::TrajectoryRebased {
                base_version,
                retry,
            } => {
                self.finish_open_line(&mut out);
                out.push(StreamOutput::Block(muted(
                    &format!("  ↺ {prefix}rebased onto v{base_version} (retry {retry})"),
                    self.mode,
                )));
            }
            StreamFrame::Reasoning { text } | StreamFrame::Text { text } => {
                if self.show_thinking {
                    self.emit_gutter_delta(&prefix, &text, &mut out);
                }
            }
            StreamFrame::CapabilityCall { name, args, .. } => {
                self.finish_open_line(&mut out);
                // Foreground's explicit `send` tool delivers a clean `DataServerFrame::Event`
                // directly, so suppress noisy raw `send(...)` tool-call telemetry.
                if name != "send" {
                    let arg_preview = truncate_single_line(&args.to_string(), 72);
                    out.push(StreamOutput::Block(muted(
                        &format!("  ⚙ {prefix}{name}({arg_preview})"),
                        self.mode,
                    )));
                }
            }
            StreamFrame::CapabilityResult {
                name,
                parts,
                is_error,
                staged,
                ..
            } => {
                self.finish_open_line(&mut out);
                if name == "send" && !is_error {
                    return out;
                }
                if is_error {
                    let detail = truncate_single_line(&format_parts_text(&parts), 100);
                    out.push(StreamOutput::Block(error_badge(
                        &format!("{prefix}{name}: {detail}"),
                        self.mode,
                    )));
                } else if staged {
                    out.push(StreamOutput::Block(muted(
                        &format!("  ◷ {prefix}{name} (staged)"),
                        self.mode,
                    )));
                } else {
                    out.push(StreamOutput::Block(muted(
                        &format!("  ✓ {prefix}{name}"),
                        self.mode,
                    )));
                }
            }
            StreamFrame::Error { code, message, .. } => {
                self.finish_open_line(&mut out);
                out.push(StreamOutput::Block(error_badge(
                    &format!("{prefix}{code}: {message}"),
                    self.mode,
                )));
            }
            StreamFrame::End { .. } => {
                self.finish_open_line(&mut out);
                self.active_turns.remove(&turn_id);
                if self.last_stream_turn_id == Some(turn_id) {
                    self.last_stream_turn_id = None;
                }
            }
        }
        out
    }

    fn emit_gutter_delta(&mut self, prefix: &str, delta: &str, out: &mut Vec<StreamOutput>) {
        for segment in delta.split_inclusive('\n') {
            let has_newline = segment.ends_with('\n');
            let body = segment.trim_end_matches(['\r', '\n']);

            if !body.is_empty() {
                if self.at_line_start {
                    out.push(StreamOutput::Token(muted(
                        &format!("  │ {prefix}{body}"),
                        self.mode,
                    )));
                    self.at_line_start = false;
                } else {
                    out.push(StreamOutput::Token(muted(body, self.mode)));
                }
            }

            if has_newline && !self.at_line_start {
                out.push(StreamOutput::Token("\n".to_owned()));
                self.at_line_start = true;
            }
        }
    }

    fn render_live_event(&mut self, event: &Event) -> Vec<StreamOutput> {
        let mut out = Vec::new();
        self.finish_open_line(&mut out);

        if self.own_user_event_ids.contains(&event.id) {
            if self.own_user_event_ids.len() > 256 {
                let floor = self.last_rendered_event_id;
                self.own_user_event_ids.retain(|id| *id > floor);
            }
            return out;
        }
        if event.id <= self.last_rendered_event_id {
            return out;
        }
        self.last_rendered_event_id = event.id;
        render_channel_event(event, self.mode, &mut out);
        out
    }

    fn render_synced_events(&mut self, events: Vec<Event>) -> Vec<StreamOutput> {
        let mut out = Vec::new();
        self.finish_open_line(&mut out);
        for event in events {
            if self.own_user_event_ids.remove(&event.id) {
                self.last_rendered_event_id = self.last_rendered_event_id.max(event.id);
                continue;
            }
            if event.id <= self.last_rendered_event_id {
                continue;
            }
            self.last_rendered_event_id = event.id;
            render_channel_event(&event, self.mode, &mut out);
        }
        let floor = self.last_rendered_event_id;
        self.own_user_event_ids.retain(|id| *id > floor);
        out
    }

    fn finish_open_line(&mut self, out: &mut Vec<StreamOutput>) {
        if !self.at_line_start {
            out.push(StreamOutput::Token("\n".to_owned()));
            self.at_line_start = true;
        }
    }
}

fn render_channel_event(event: &Event, mode: ColorMode, out: &mut Vec<StreamOutput>) {
    let reply_suffix = event
        .reply_to
        .map_or_else(String::new, |id| format!(" ↩ #{id}"));
    match &event.kind {
        EventKind::User { parts } => {
            let text = format_parts_text(parts);
            if !text.is_empty() {
                out.push(StreamOutput::Block(muted(
                    &format!("› #{}{reply_suffix} {text}", event.id),
                    mode,
                )));
            }
        }
        EventKind::Assistant(turn) => {
            let text = format_parts_text(&turn.parts);
            if !text.is_empty() {
                let meta = format!("#{}{reply_suffix}", event.id);
                out.push(StreamOutput::Block(format!(
                    "\n{} {}\n{text}\n",
                    accent("◆ O-Machine", mode),
                    muted(&meta, mode)
                )));
            }
        }
        EventKind::CapabilityResult { .. } => {}
    }
}
