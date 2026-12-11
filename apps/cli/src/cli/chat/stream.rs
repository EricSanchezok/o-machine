// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, zero-I/O token-by-token streaming state machine ([`StreamRenderer`]) translating
//! incoming [`DataServerFrame`] frames into instant [`StreamOutput::Token`] slices and
//! complete [`StreamOutput::Block`] lines.

use std::collections::HashSet;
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

/// Pure state machine converting [`DataServerFrame`] events into real-time token chunks and blocks.
#[derive(Debug)]
pub struct StreamRenderer {
    mode: ColorMode,
    show_thinking: bool,
    active_turn_id: Option<u64>,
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
            active_turn_id: None,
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
        self.active_turn_id = None;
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

    fn handle_stream_frame(&mut self, turn_id: u64, frame: StreamFrame) -> Vec<StreamOutput> {
        let mut out = Vec::new();
        if self.active_turn_id != Some(turn_id) {
            self.finish_open_line(&mut out);
            self.active_turn_id = Some(turn_id);
        }

        match frame {
            StreamFrame::TrajectoryBound { .. } => {}
            StreamFrame::TrajectoryCoalesced { into_turn_id } => {
                self.finish_open_line(&mut out);
                out.push(StreamOutput::Block(muted(
                    &format!("  ↷ coalesced into turn #{into_turn_id}"),
                    self.mode,
                )));
            }
            StreamFrame::TrajectoryRebased {
                base_version,
                retry,
            } => {
                self.finish_open_line(&mut out);
                out.push(StreamOutput::Block(muted(
                    &format!("  ↺ rebased onto v{base_version} (retry {retry})"),
                    self.mode,
                )));
            }
            StreamFrame::Reasoning { text } | StreamFrame::Text { text } => {
                if self.show_thinking {
                    self.emit_gutter_delta(&text, &mut out);
                }
            }
            StreamFrame::CapabilityCall { name, args, .. } => {
                self.finish_open_line(&mut out);
                // Foreground's explicit `send` tool delivers a clean `DataServerFrame::Event`
                // directly, so suppress noisy raw `send(...)` tool-call telemetry.
                if name != "send" {
                    let arg_preview = truncate_single_line(&args.to_string(), 72);
                    out.push(StreamOutput::Block(muted(
                        &format!("  ⚙ {name}({arg_preview})"),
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
                        &format!("{name}: {detail}"),
                        self.mode,
                    )));
                } else if staged {
                    out.push(StreamOutput::Block(muted(
                        &format!("  ◷ {name} (staged)"),
                        self.mode,
                    )));
                } else {
                    out.push(StreamOutput::Block(muted(
                        &format!("  ✓ {name}"),
                        self.mode,
                    )));
                }
            }
            StreamFrame::Error { code, message, .. } => {
                self.finish_open_line(&mut out);
                out.push(StreamOutput::Block(error_badge(
                    &format!("{code}: {message}"),
                    self.mode,
                )));
            }
            StreamFrame::End { .. } => {
                self.finish_open_line(&mut out);
                self.active_turn_id = None;
            }
        }
        out
    }

    fn emit_gutter_delta(&mut self, delta: &str, out: &mut Vec<StreamOutput>) {
        for segment in delta.split_inclusive('\n') {
            let has_newline = segment.ends_with('\n');
            let body = segment.trim_end_matches(['\r', '\n']);

            if !body.is_empty() {
                if self.at_line_start {
                    out.push(StreamOutput::Token(muted(
                        &format!("  │ {body}"),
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
