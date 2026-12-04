// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! O(1)-RAM streaming output spool (`OutputSpool`) with ANSI stripping, `\r` progress folding,
//! UTF-8 boundary-safe head/tail previews, incremental cursor reads for `proc`, and optional
//! bounded on-disk log spilling outside user workdirs.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;

/// Configuration governing memory and disk budgets of one [`OutputSpool`].
#[derive(Debug, Clone)]
pub struct SpoolConfig {
    /// Maximum bytes retained in the in-memory tail/incremental ring (`>= 4 KiB`).
    pub ram_ring_bytes: usize,
    /// Maximum bytes retained in the in-memory head preview buffer (`>= 1 KiB`).
    pub head_preview_bytes: usize,
    /// Optional on-disk log file path inside the node's private spool directory.
    pub spool_path: Option<PathBuf>,
    /// Maximum bytes written to `spool_path` (`0` = unlimited; pipes keep draining past this cap).
    pub max_spool_file_bytes: u64,
}

/// Snapshot returned by [`OutputSpool::snapshot_inline`] for synchronous `exec` completions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineOutputSnapshot {
    /// UTF-8 output text bounded to the caller's inline budget.
    pub text: String,
    /// Total logical bytes captured by the spool.
    pub total_bytes: u64,
    /// Number of middle bytes omitted from `text` due to the inline budget.
    pub truncated_bytes: u64,
    /// Number of bytes omitted from the on-disk spool file after hitting `max_spool_file_bytes`.
    pub dropped_spool_bytes: u64,
}

/// Incremental slice returned by [`OutputSpool::read_incremental`] for `proc(id)` polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncrementalOutputSlice {
    /// Fresh UTF-8 output emitted since the previous cursor position.
    pub text: String,
    /// Bytes skipped because the bounded RAM ring wrapped before the caller polled.
    pub skipped_bytes: u64,
    /// `true` when additional buffered bytes remain unread after `text`.
    pub has_more: bool,
    /// Total logical bytes captured so far.
    pub total_bytes: u64,
    /// Number of bytes omitted from the on-disk spool file.
    pub dropped_spool_bytes: u64,
}

struct SpoolInner {
    head: Vec<u8>,
    head_cap: usize,
    tail: VecDeque<u8>,
    tail_cap: usize,
    /// Logical byte offset of `tail[0]`.
    tail_start_offset: u64,
    /// Total logical bytes appended into the spool.
    total_bytes: u64,
    /// Current logical read cursor used by incremental `proc(id)` polling.
    read_cursor: u64,
    /// Bytes dropped from the on-disk spool after hitting `max_spool_file_bytes`.
    dropped_spool_bytes: u64,
    /// Monotonic timestamp of the most recent non-empty output chunk (or creation time).
    last_output_at: Instant,
    /// Pending carriage-return line buffer for folding spinner/progress-bar overwrites.
    pending_cr_line: Vec<u8>,
    /// Whether the most recent byte seen was `\r` (waiting to distinguish `\r\n` vs bare `\r`).
    saw_cr: bool,
}

/// Thread-safe, strictly O(1)-RAM streaming output collector shared between pipe reader tasks and
/// `exec` / `proc` callers.
pub struct OutputSpool {
    inner: Mutex<SpoolInner>,
    notify: Arc<Notify>,
    spool_path: Option<PathBuf>,
    max_spool_file_bytes: u64,
}

impl std::fmt::Debug for OutputSpool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputSpool")
            .field("spool_path", &self.spool_path)
            .field("max_spool_file_bytes", &self.max_spool_file_bytes)
            .finish_non_exhaustive()
    }
}

impl OutputSpool {
    /// Creates a fresh [`OutputSpool`] bounded by `config`.
    #[must_use]
    pub fn new(config: SpoolConfig) -> Self {
        let tail_cap = config.ram_ring_bytes.max(4 * 1024);
        let head_cap = config.head_preview_bytes.max(1024).min(tail_cap);
        Self {
            inner: Mutex::new(SpoolInner {
                head: Vec::with_capacity(head_cap.min(8 * 1024)),
                head_cap,
                tail: VecDeque::with_capacity(tail_cap.min(16 * 1024)),
                tail_cap,
                tail_start_offset: 0,
                total_bytes: 0,
                read_cursor: 0,
                dropped_spool_bytes: 0,
                last_output_at: Instant::now(),
                pending_cr_line: Vec::new(),
                saw_cr: false,
            }),
            notify: Arc::new(Notify::new()),
            spool_path: config.spool_path,
            max_spool_file_bytes: config.max_spool_file_bytes,
        }
    }

    /// Returns a [`Notify`] handle signaled whenever fresh output is appended.
    #[inline]
    #[must_use]
    pub fn notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }

    /// Returns the optional private on-disk spool log file path.
    #[inline]
    #[must_use]
    pub fn spool_path(&self) -> Option<&PathBuf> {
        self.spool_path.as_ref()
    }

    /// Returns milliseconds elapsed since the most recent non-empty output chunk.
    #[must_use]
    pub fn silent_for_ms(&self) -> u64 {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        u64::try_from(guard.last_output_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Returns `(total_output_bytes, dropped_spool_bytes)` counters.
    #[must_use]
    pub fn byte_counters(&self) -> (u64, u64) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.total_bytes, guard.dropped_spool_bytes)
    }

    /// Sanitizes (`\r` progress-bar folding followed by `strip-ansi-escapes`) and appends `raw`
    /// bytes into the bounded in-memory buffers, returning the cleaned bytes to mirror to disk.
    pub fn push_raw(&self, raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() {
            return Vec::new();
        }
        // Fold bare `\r` progress overwrites BEFORE `strip_ansi_escapes::strip`, because
        // `strip-ansi-escapes` removes `\r` control bytes directly.
        let folded = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            fold_cr_chunk(&mut guard, raw)
        };
        if folded.is_empty() {
            return Vec::new();
        }
        let cleaned = strip_ansi_escapes::strip(&folded);
        if !cleaned.is_empty() {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            append_cleaned_locked(&mut guard, &cleaned);
            drop(guard);
            self.notify.notify_waiters();
        }
        cleaned
    }

    /// Flushes any trailing line buffered for `\r` progress folding when a stream reaches EOF.
    pub fn flush_pending(&self) -> Vec<u8> {
        let pending = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.saw_cr = false;
            std::mem::take(&mut guard.pending_cr_line)
        };
        if pending.is_empty() {
            return Vec::new();
        }
        let cleaned = strip_ansi_escapes::strip(&pending);
        if !cleaned.is_empty() {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            append_cleaned_locked(&mut guard, &cleaned);
            drop(guard);
            self.notify.notify_waiters();
        }
        cleaned
    }

    /// Records bytes dropped from the on-disk spool after hitting `max_spool_file_bytes`.
    pub fn record_dropped_spool_bytes(&self, count: u64) {
        if count == 0 {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.dropped_spool_bytes = guard.dropped_spool_bytes.saturating_add(count);
    }

    /// Advances the incremental read cursor to the current end of output (called when `exec`
    /// hands off `output_so_far` to a background transition so the next `proc(id)` returns only
    /// subsequent output).
    pub fn mark_cursor_at_end(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.read_cursor = guard.total_bytes;
    }

    /// Produces a UTF-8-safe head+tail preview bounded to `max_inline_bytes`.
    #[must_use]
    pub fn snapshot_inline(&self, max_inline_bytes: usize) -> InlineOutputSnapshot {
        let budget = max_inline_bytes.max(128);
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let total = guard.total_bytes;
        let dropped = guard.dropped_spool_bytes;
        let total_usize = usize::try_from(total).unwrap_or(usize::MAX);

        if guard.tail_start_offset == 0 && total_usize <= budget {
            let all = copy_deque_range(&guard.tail, 0, guard.tail.len());
            return InlineOutputSnapshot {
                text: lossy_utf8_prefix(&all, budget),
                total_bytes: total,
                truncated_bytes: 0,
                dropped_spool_bytes: dropped,
            };
        }

        let head_budget = (budget / 3).min(guard.head.len());
        let head_text = lossy_utf8_prefix(&guard.head, head_budget);
        let head_used = head_text.len();

        let reserve_marker = 64_usize;
        let tail_budget = budget.saturating_sub(head_used + reserve_marker);
        let tail_start = guard.tail.len().saturating_sub(tail_budget);
        let tail_raw = copy_deque_range(&guard.tail, tail_start, guard.tail.len());
        let tail_text = lossy_utf8_suffix(&tail_raw, tail_budget);

        let shown = u64::try_from(head_text.len().saturating_add(tail_text.len())).unwrap_or(total);
        let omitted = total.saturating_sub(shown);
        let text = if omitted == 0 {
            format!("{head_text}{tail_text}")
        } else {
            format!("{head_text}\n... [truncated {omitted} bytes] ...\n{tail_text}")
        };

        InlineOutputSnapshot {
            text,
            total_bytes: total,
            truncated_bytes: omitted,
            dropped_spool_bytes: dropped,
        }
    }

    /// Reads fresh output emitted after the internal `read_cursor` up to `max_bytes`, advancing
    /// the cursor on a clean UTF-8 boundary.
    #[must_use]
    pub fn read_incremental(&self, max_bytes: usize) -> IncrementalOutputSlice {
        let budget = max_bytes.max(128);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let skipped = if guard.read_cursor < guard.tail_start_offset {
            let gap = guard.tail_start_offset - guard.read_cursor;
            guard.read_cursor = guard.tail_start_offset;
            gap
        } else {
            0
        };

        let rel_start = usize::try_from(guard.read_cursor.saturating_sub(guard.tail_start_offset))
            .unwrap_or(guard.tail.len())
            .min(guard.tail.len());

        if rel_start >= guard.tail.len() {
            return IncrementalOutputSlice {
                text: String::new(),
                skipped_bytes: skipped,
                has_more: false,
                total_bytes: guard.total_bytes,
                dropped_spool_bytes: guard.dropped_spool_bytes,
            };
        }

        // Read a small extra lookahead (+4 bytes) so we don't split a trailing multi-byte UTF-8 char.
        let available = guard.tail.len() - rel_start;
        let take_raw = available.min(budget.saturating_add(4));
        let raw_slice = copy_deque_range(&guard.tail, rel_start, rel_start + take_raw);
        let (text, consumed) = decode_utf8_bounded(&raw_slice, budget.min(available));
        guard.read_cursor = guard
            .read_cursor
            .saturating_add(u64::try_from(consumed).unwrap_or(0));

        let has_more = guard.read_cursor < guard.total_bytes;
        IncrementalOutputSlice {
            text,
            skipped_bytes: skipped,
            has_more,
            total_bytes: guard.total_bytes,
            dropped_spool_bytes: guard.dropped_spool_bytes,
        }
    }

    /// Continuously drains an async pipe (`stdout` or `stderr`) into this spool and optional
    /// bounded disk file until EOF, never blocking the child even after hitting disk caps.
    pub async fn drain_stream<R>(
        self: Arc<Self>,
        mut reader: R,
        mut disk_file: Option<Arc<tokio::sync::Mutex<DiskSpoolWriter>>>,
    ) where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let mut buf = [0_u8; 8 * 1024];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let cleaned = self.push_raw(&buf[..n]);
                    if !cleaned.is_empty()
                        && let Some(ref writer) = disk_file
                    {
                        let dropped = writer.lock().await.write_bounded(&cleaned).await;
                        if dropped > 0 {
                            self.record_dropped_spool_bytes(dropped);
                        }
                    }
                }
            }
        }
        let trailing = self.flush_pending();
        if !trailing.is_empty()
            && let Some(ref mut writer) = disk_file
        {
            let dropped = writer.lock().await.write_bounded(&trailing).await;
            if dropped > 0 {
                self.record_dropped_spool_bytes(dropped);
            }
        }
    }
}

/// Shared bounded async file writer backing a process's private on-disk log spool.
pub struct DiskSpoolWriter {
    file: Option<File>,
    written: u64,
    cap: u64,
}

impl std::fmt::Debug for DiskSpoolWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskSpoolWriter")
            .field("written", &self.written)
            .field("cap", &self.cap)
            .finish_non_exhaustive()
    }
}

impl DiskSpoolWriter {
    /// Creates a bounded disk spool file inside `path` (`cap = 0` means unlimited).
    pub async fn create(path: &std::path::Path, cap: u64) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = File::create(path).await?;
        Ok(Self {
            file: Some(file),
            written: 0,
            cap,
        })
    }

    /// Writes `bytes` up to `cap`, dropping excess bytes without failing or halting pipe draining.
    /// Returns the number of dropped bytes.
    pub async fn write_bounded(&mut self, bytes: &[u8]) -> u64 {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let Some(file) = self.file.as_mut() else {
            return len;
        };

        if self.cap == 0 {
            if file.write_all(bytes).await.is_err() {
                self.file = None;
                return len;
            }
            self.written = self.written.saturating_add(len);
            return 0;
        }

        let remaining = self.cap.saturating_sub(self.written);
        if remaining == 0 {
            self.file = None;
            return len;
        }

        let to_write = usize::try_from(remaining.min(len)).unwrap_or(bytes.len());
        if file.write_all(&bytes[..to_write]).await.is_err() {
            self.file = None;
            return len;
        }
        self.written = self
            .written
            .saturating_add(u64::try_from(to_write).unwrap_or(0));
        if self.written >= self.cap {
            let _ = file.flush().await;
            self.file = None;
        }
        len.saturating_sub(u64::try_from(to_write).unwrap_or(0))
    }
}

/// Folds bare `\r` progress overwrites while converting `\r\n` cleanly to `\n`.
/// Caps pending line memory at `8 KiB` so pathological CR-only streams stay strictly bounded.
const MAX_PENDING_CR_LINE_BYTES: usize = 8 * 1024;

fn fold_cr_chunk(inner: &mut SpoolInner, chunk: &[u8]) -> Vec<u8> {
    let mut emitted = Vec::with_capacity(chunk.len());
    for &b in chunk {
        if inner.saw_cr {
            inner.saw_cr = false;
            if b == b'\n' {
                emitted.extend_from_slice(&inner.pending_cr_line);
                emitted.push(b'\n');
                inner.pending_cr_line.clear();
                continue;
            }
            // Bare `\r` followed by more data on the same line: overwrite previous segment.
            inner.pending_cr_line.clear();
        }

        match b {
            b'\r' => {
                inner.saw_cr = true;
            }
            b'\n' => {
                emitted.extend_from_slice(&inner.pending_cr_line);
                emitted.push(b'\n');
                inner.pending_cr_line.clear();
            }
            other => {
                inner.pending_cr_line.push(other);
                if inner.pending_cr_line.len() >= MAX_PENDING_CR_LINE_BYTES {
                    emitted.extend_from_slice(&inner.pending_cr_line);
                    inner.pending_cr_line.clear();
                }
            }
        }
    }
    emitted
}

fn append_cleaned_locked(inner: &mut SpoolInner, bytes: &[u8]) {
    inner.last_output_at = Instant::now();
    inner.total_bytes = inner
        .total_bytes
        .saturating_add(u64::try_from(bytes.len()).unwrap_or(0));

    if inner.head.len() < inner.head_cap {
        let take = (inner.head_cap - inner.head.len()).min(bytes.len());
        inner.head.extend_from_slice(&bytes[..take]);
    }

    if bytes.len() >= inner.tail_cap {
        let skip = bytes.len() - inner.tail_cap;
        inner.tail.clear();
        inner.tail.extend(&bytes[skip..]);
        inner.tail_start_offset = inner
            .total_bytes
            .saturating_sub(u64::try_from(inner.tail.len()).unwrap_or(0));
    } else {
        let overflow = inner
            .tail
            .len()
            .saturating_add(bytes.len())
            .saturating_sub(inner.tail_cap);
        if overflow > 0 {
            inner.tail.drain(..overflow);
            inner.tail_start_offset = inner
                .tail_start_offset
                .saturating_add(u64::try_from(overflow).unwrap_or(0));
        }
        inner.tail.extend(bytes);
    }
}

fn copy_deque_range(deque: &VecDeque<u8>, start: usize, end: usize) -> Vec<u8> {
    let clamped_start = start.min(deque.len());
    let clamped_end = end.min(deque.len()).max(clamped_start);
    let mut out = Vec::with_capacity(clamped_end - clamped_start);
    let (a, b) = deque.as_slices();
    if clamped_start < a.len() {
        let a_end = clamped_end.min(a.len());
        out.extend_from_slice(&a[clamped_start..a_end]);
    }
    if clamped_end > a.len() {
        let b_start = clamped_start.saturating_sub(a.len());
        let b_end = clamped_end - a.len();
        out.extend_from_slice(&b[b_start..b_end]);
    }
    out
}

fn lossy_utf8_prefix(bytes: &[u8], max_bytes: usize) -> String {
    let (text, _) = decode_utf8_bounded(bytes, max_bytes);
    text
}

fn lossy_utf8_suffix(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let start = bytes.len().saturating_sub(max_bytes);
    let mut slice = &bytes[start..];
    // Skip leading UTF-8 continuation bytes so the suffix starts on a valid codepoint boundary.
    while let Some(&first) = slice.first() {
        if (first & 0b1100_0000) == 0b1000_0000 {
            slice = &slice[1..];
        } else {
            break;
        }
    }
    String::from_utf8_lossy(slice).into_owned()
}

fn decode_utf8_bounded(bytes: &[u8], max_bytes: usize) -> (String, usize) {
    if bytes.is_empty() || max_bytes == 0 {
        return (String::new(), 0);
    }
    let limit = bytes.len().min(max_bytes);
    let candidate = &bytes[..limit];
    match std::str::from_utf8(candidate) {
        Ok(valid) => (valid.to_owned(), valid.len()),
        Err(err) => {
            if err.error_len().is_none() && err.valid_up_to() > 0 {
                // Truncated multi-byte UTF-8 sequence at `limit`; stop cleanly before it.
                let prefix = &candidate[..err.valid_up_to()];
                let text = String::from_utf8_lossy(prefix).into_owned();
                (text, err.valid_up_to())
            } else {
                let text = String::from_utf8_lossy(candidate).into_owned();
                (text, limit)
            }
        }
    }
}
