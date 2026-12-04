// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, zero-I/O streaming state machine ([`StreamRenderer`]) translating incoming
//! [`DataServerFrame`] frames into clean line-oriented blocks safe for `rustyline`'s
//! `ExternalPrinter` above the active `› ` prompt.

use std::collections::HashSet;

use host::theme::{ColorMode, accent, error_badge, muted};
use proto::event::{Event, EventKind};
use proto::wire::{DataServerFrame, StreamFrame};

use crate::cli::ui::{format_parts_text, truncate_single_line};

/// Pure state machine converting [`DataServerFrame`] events into rendered terminal lines.
#[derive(Debug)]
pub struct StreamRenderer {
    mode: ColorMode,
    show_thinking: bool,
    active_turn_id: Option<u64>,
    reasoning_buf: String,
    monologue_buf: String,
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
            reasoning_buf: String::new(),
            monologue_buf: String::new(),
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

    /// Enables or disables live reasoning/monologue telemetry display (returning any flushed text).
    pub fn set_show_thinking(&mut self, enabled: bool) -> Vec<String> {
        self.show_thinking = enabled;
        if enabled {
            Vec::new()
        } else {
            self.reasoning_buf.clear();
            self.monologue_buf.clear();
            Vec::new()
        }
    }

    /// Returns `true` while a Foreground turn stream is currently open.
    #[inline]
    #[must_use]
    pub const fn is_turn_active(&self) -> bool {
        self.active_turn_id.is_some()
    }

    /// Consumes one [`DataServerFrame`] and returns complete lines ready to emit cleanly.
    pub fn handle_frame(&mut self, frame: DataServerFrame) -> Vec<String> {
        match frame {
            DataServerFrame::Ack { event_id, .. } => {
                self.own_user_event_ids.insert(event_id);
                self.last_rendered_event_id = self.last_rendered_event_id.max(event_id);
                Vec::new()
            }
            DataServerFrame::Sync { events, .. } => self.render_synced_events(events),
            DataServerFrame::Event { event } => self.render_live_event(&event),
            DataServerFrame::Stream { turn_id, frame } => self.handle_stream_frame(turn_id, frame),
        }
    }

    fn handle_stream_frame(&mut self, turn_id: u64, frame: StreamFrame) -> Vec<String> {
        let mut out = Vec::new();
        if self.active_turn_id != Some(turn_id) {
            self.flush_buffers(&mut out);
            self.active_turn_id = Some(turn_id);
        }

        match frame {
            StreamFrame::Reasoning { text } => {
                if self.show_thinking {
                    self.flush_monologue(&mut out);
                    push_gutter_lines(&mut self.reasoning_buf, &text, self.mode, &mut out);
                }
            }
            StreamFrame::Text { text } => {
                if self.show_thinking {
                    self.flush_reasoning(&mut out);
                    push_gutter_lines(&mut self.monologue_buf, &text, self.mode, &mut out);
                }
            }
            StreamFrame::CapabilityCall { name, args, .. } => {
                self.flush_buffers(&mut out);
                // Foreground's explicit `send` tool delivers a clean `DataServerFrame::Event`
                // directly, so suppress noisy raw `send(...)` tool-call telemetry.
                if name != "send" {
                    let arg_preview = truncate_single_line(&args.to_string(), 72);
                    out.push(muted(&format!("  ⚙ {name}({arg_preview})"), self.mode));
                }
            }
            StreamFrame::CapabilityResult {
                name,
                parts,
                is_error,
                ..
            } => {
                self.flush_buffers(&mut out);
                if name == "send" && !is_error {
                    return out;
                }
                if is_error {
                    let detail = truncate_single_line(&format_parts_text(&parts), 100);
                    out.push(error_badge(&format!("{name}: {detail}"), self.mode));
                } else {
                    out.push(muted(&format!("  ✓ {name}"), self.mode));
                }
            }
            StreamFrame::Error { code, message, .. } => {
                self.flush_buffers(&mut out);
                out.push(error_badge(&format!("{code}: {message}"), self.mode));
            }
            StreamFrame::End { .. } => {
                self.flush_buffers(&mut out);
                self.active_turn_id = None;
            }
        }
        out
    }

    fn render_live_event(&mut self, event: &Event) -> Vec<String> {
        let mut out = Vec::new();
        self.flush_buffers(&mut out);

        if self.own_user_event_ids.remove(&event.id) {
            self.last_rendered_event_id = self.last_rendered_event_id.max(event.id);
            return out;
        }
        if event.id <= self.last_rendered_event_id {
            return out;
        }
        self.last_rendered_event_id = event.id;
        render_channel_event(event, self.mode, &mut out);
        out
    }

    fn render_synced_events(&mut self, events: Vec<Event>) -> Vec<String> {
        let mut out = Vec::new();
        self.flush_buffers(&mut out);
        for event in events {
            if event.id <= self.last_rendered_event_id {
                continue;
            }
            self.last_rendered_event_id = event.id;
            render_channel_event(&event, self.mode, &mut out);
        }
        out
    }

    fn flush_buffers(&mut self, out: &mut Vec<String>) {
        self.flush_reasoning(out);
        self.flush_monologue(out);
    }

    fn flush_reasoning(&mut self, out: &mut Vec<String>) {
        let tail = self.reasoning_buf.trim_end_matches('\r');
        if !tail.trim().is_empty() {
            out.push(muted(&format!("  │ {tail}"), self.mode));
        }
        self.reasoning_buf.clear();
    }

    fn flush_monologue(&mut self, out: &mut Vec<String>) {
        let tail = self.monologue_buf.trim_end_matches('\r');
        if !tail.trim().is_empty() {
            out.push(muted(&format!("  │ {tail}"), self.mode));
        }
        self.monologue_buf.clear();
    }
}

fn push_gutter_lines(buf: &mut String, delta: &str, mode: ColorMode, out: &mut Vec<String>) {
    buf.push_str(delta);
    while let Some(newline_pos) = buf.find('\n') {
        let line: String = buf.drain(..=newline_pos).collect();
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if !trimmed.trim().is_empty() {
            out.push(muted(&format!("  │ {trimmed}"), mode));
        }
    }
}

fn render_channel_event(event: &Event, mode: ColorMode, out: &mut Vec<String>) {
    match &event.kind {
        EventKind::User { parts } => {
            let text = format_parts_text(parts);
            if !text.is_empty() {
                out.push(muted(&format!("› {text}"), mode));
            }
        }
        EventKind::Assistant(turn) => {
            let text = format_parts_text(&turn.parts);
            if !text.is_empty() {
                out.push(format!("\n{}\n{text}\n", accent("◆ O-Machine", mode)));
            }
        }
        EventKind::CapabilityResult { .. } => {}
    }
}
