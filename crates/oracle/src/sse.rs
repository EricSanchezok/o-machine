// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Incremental byte-framed Server-Sent Events (SSE) decoder tolerant of arbitrary TCP chunk splits,
//! multi-byte UTF-8 boundaries, `\r\n` vs `\n` line endings, comment frames, and multi-line `data:`,
//! guarded by explicit per-line and per-event memory bounds.

use std::fmt;

/// Default maximum bytes buffered for a single unterminated SSE line (4 MiB).
pub const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum cumulative `data:` bytes buffered inside a single SSE event (16 MiB).
pub const MAX_SSE_EVENT_BYTES: usize = 16 * 1024 * 1024;

/// Single decoded Server-Sent Event frame emitted by [`SseDecoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// Optional `event:` field value (`None` implies the default `"message"` event).
    pub event: Option<String>,
    /// Joined `data:` payload lines (separated by `'\n'`).
    pub data: String,
}

/// Memory-safety bound error returned when an upstream stream exceeds SSE frame limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseDecodeError {
    /// A single line exceeded `max_line_bytes` without a newline delimiter.
    LineTooLarge {
        /// Configured single-line byte ceiling.
        limit_bytes: usize,
    },
    /// Cumulative `data:` lines inside one event exceeded `max_event_bytes` without a blank separator.
    EventTooLarge {
        /// Configured single-event byte ceiling.
        limit_bytes: usize,
    },
}

impl fmt::Display for SseDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineTooLarge { limit_bytes } => {
                write!(f, "SSE line exceeded {limit_bytes}-byte safety limit")
            }
            Self::EventTooLarge { limit_bytes } => {
                write!(
                    f,
                    "SSE event payload exceeded {limit_bytes}-byte safety limit"
                )
            }
        }
    }
}

impl std::error::Error for SseDecodeError {}

/// Incremental WHATWG Server-Sent Events decoder operating on raw byte chunks.
// Source: WHATWG HTML Living Standard — Server-Sent Events (Section 9.2.6 Event stream interpretation)
// https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation
// Derived: byte-level line buffering before UTF-8 decoding prevents multi-byte character splits across chunks.
#[derive(Debug)]
pub struct SseDecoder {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    event_bytes: usize,
    max_line_bytes: usize,
    max_event_bytes: usize,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::with_limits(MAX_SSE_LINE_BYTES, MAX_SSE_EVENT_BYTES)
    }
}

impl SseDecoder {
    /// Creates an empty [`SseDecoder`] with default memory safety limits (`4 MiB` line / `16 MiB` event).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an [`SseDecoder`] enforcing explicit per-line and per-event byte ceilings.
    #[must_use]
    pub fn with_limits(max_line_bytes: usize, max_event_bytes: usize) -> Self {
        Self {
            line_buf: Vec::new(),
            event_name: None,
            data_lines: Vec::new(),
            event_bytes: 0,
            max_line_bytes: max_line_bytes.max(1),
            max_event_bytes: max_event_bytes.max(1),
        }
    }

    /// Feeds an arbitrary byte chunk into the decoder, invoking `on_event` for each completed frame.
    pub fn push<F>(&mut self, chunk: &[u8], mut on_event: F) -> Result<(), SseDecodeError>
    where
        F: FnMut(SseEvent),
    {
        for &byte in chunk {
            if byte == b'\n' {
                self.process_buffered_line(&mut on_event)?;
            } else {
                if self.line_buf.len() >= self.max_line_bytes {
                    self.line_buf.clear();
                    return Err(SseDecodeError::LineTooLarge {
                        limit_bytes: self.max_line_bytes,
                    });
                }
                self.line_buf.push(byte);
            }
        }
        Ok(())
    }

    /// Flushes any trailing line and uncommitted event upon clean stream EOF.
    pub fn finish<F>(&mut self, mut on_event: F) -> Result<(), SseDecodeError>
    where
        F: FnMut(SseEvent),
    {
        if !self.line_buf.is_empty() {
            self.process_buffered_line(&mut on_event)?;
        }
        self.dispatch_if_non_empty(&mut on_event);
        Ok(())
    }

    fn process_buffered_line<F>(&mut self, on_event: &mut F) -> Result<(), SseDecodeError>
    where
        F: FnMut(SseEvent),
    {
        if self.line_buf.last() == Some(&b'\r') {
            self.line_buf.pop();
        }
        if self.line_buf.is_empty() {
            self.dispatch_if_non_empty(on_event);
            return Ok(());
        }

        let raw = std::mem::take(&mut self.line_buf);
        let line = String::from_utf8_lossy(&raw);
        let line = line.strip_prefix('\u{feff}').unwrap_or(&line);
        if line.starts_with(':') {
            return Ok(());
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
            "data" => {
                let added = value
                    .len()
                    .saturating_add(usize::from(!self.data_lines.is_empty()));
                let next_total = self.event_bytes.saturating_add(added);
                if next_total > self.max_event_bytes {
                    self.data_lines.clear();
                    self.event_bytes = 0;
                    self.event_name = None;
                    return Err(SseDecodeError::EventTooLarge {
                        limit_bytes: self.max_event_bytes,
                    });
                }
                self.event_bytes = next_total;
                self.data_lines.push(value.to_owned());
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch_if_non_empty<F>(&mut self, on_event: &mut F)
    where
        F: FnMut(SseEvent),
    {
        if self.data_lines.is_empty() {
            self.event_name = None;
            self.event_bytes = 0;
            return;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        self.event_bytes = 0;
        let event = self.event_name.take();
        on_event(SseEvent { event, data });
    }
}
