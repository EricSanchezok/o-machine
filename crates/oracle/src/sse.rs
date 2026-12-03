// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Incremental byte-framed Server-Sent Events (SSE) decoder tolerant of arbitrary TCP chunk splits,
//! multi-byte UTF-8 boundaries, `\r\n` vs `\n` line endings, comment frames, and multi-line `data:`.

/// Single decoded Server-Sent Event frame emitted by [`SseDecoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// Optional `event:` field value (`None` implies the default `"message"` event).
    pub event: Option<String>,
    /// Joined `data:` payload lines (separated by `'\n'`).
    pub data: String,
}

/// Incremental WHATWG Server-Sent Events decoder operating on raw byte chunks.
// Source: WHATWG HTML Living Standard — Server-Sent Events (Section 9.2.6 Event stream interpretation)
// https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation
// Derived: byte-level line buffering before UTF-8 decoding prevents multi-byte character splits across chunks.
#[derive(Debug, Default)]
pub struct SseDecoder {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseDecoder {
    /// Creates an empty [`SseDecoder`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds an arbitrary byte chunk into the decoder, invoking `on_event` for each completed frame.
    pub fn push<F>(&mut self, chunk: &[u8], mut on_event: F)
    where
        F: FnMut(SseEvent),
    {
        for &byte in chunk {
            if byte == b'\n' {
                self.process_buffered_line(&mut on_event);
            } else {
                self.line_buf.push(byte);
            }
        }
    }

    /// Flushes any trailing line and uncommitted event upon clean stream EOF.
    pub fn finish<F>(&mut self, mut on_event: F)
    where
        F: FnMut(SseEvent),
    {
        if !self.line_buf.is_empty() {
            self.process_buffered_line(&mut on_event);
        }
        self.dispatch_if_non_empty(&mut on_event);
    }

    fn process_buffered_line<F>(&mut self, on_event: &mut F)
    where
        F: FnMut(SseEvent),
    {
        if self.line_buf.last() == Some(&b'\r') {
            self.line_buf.pop();
        }
        if self.line_buf.is_empty() {
            self.dispatch_if_non_empty(on_event);
            return;
        }

        let raw = std::mem::take(&mut self.line_buf);
        let line = String::from_utf8_lossy(&raw);
        let line = line.strip_prefix('\u{feff}').unwrap_or(&line);
        if line.starts_with(':') {
            return;
        }

        let (field, value) = match line.split_once(':') {
            Some((k, v)) => (k, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };

        match field {
            "event" => {
                self.event_name = if value.is_empty() {
                    None
                } else {
                    Some(value.to_owned())
                };
            }
            "data" => self.data_lines.push(value.to_owned()),
            _ => {}
        }
    }

    fn dispatch_if_non_empty<F>(&mut self, on_event: &mut F)
    where
        F: FnMut(SseEvent),
    {
        if self.data_lines.is_empty() {
            self.event_name = None;
            return;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = self.event_name.take();
        on_event(SseEvent { event, data });
    }
}
