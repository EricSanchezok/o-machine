// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! O(1)-RAM streaming output spool ([`OutputSpool`]) with per-stream lock-free `\r` progress
//! folding ([`CrFolder`]), ANSI stripping, interactive prompt idle-flushing, UTF-8 boundary-safe
//! head/tail previews, incremental cursor reads for `proc`, and optional bounded on-disk log
//! spilling outside user workdirs.

use std::collections::VecDeque;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;

use crate::contract::MAX_CLIENT_READ_BYTES;

/// Maximum pending bytes buffered inside [`CrFolder`] before forcing emission on pathological
/// CR-only / newline-free streams (`8 KiB`).
const MAX_PENDING_CR_LINE_BYTES: usize = 8 * 1024;

/// Idle duration after which a newline-free pending line (such as an interactive REPL prompt
/// `">>> "` or `"Password: "`) flushes automatically into [`OutputSpool`] and wakes `wait_ms`
/// callers, while rapid `\r` progress bars stay collapsed.
pub const CR_IDLE_FLUSH_MS: u64 = 50;

/// Per-stream lock-free `\r` progress-bar folder owned independently by each `stdout` / `stderr`
/// reader task so concurrent streams never clobber one another's partial lines.
#[derive(Debug, Default, Clone)]
pub struct CrFolder {
    pending: Vec<u8>,
    saw_cr: bool,
}

impl CrFolder {
    /// Creates an empty [`CrFolder`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            saw_cr: false,
        }
    }

    /// Returns `true` when partial line bytes are waiting for `\n`, overwrite, or idle flush.
    #[inline]
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Feeds raw stream bytes, collapsing bare `\r` progress overwrites and normalizing `\r\n`
    /// to `\n`. Returns completed bytes ready for ANSI stripping and spool append.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut emitted = Vec::with_capacity(chunk.len());
        for &b in chunk {
            if self.saw_cr {
                self.saw_cr = false;
                if b == b'\n' {
                    emitted.extend_from_slice(&self.pending);
                    emitted.push(b'\n');
                    self.pending.clear();
                    continue;
                }
                // Bare `\r` followed by more data on the same line: overwrite previous segment.
                self.pending.clear();
            }

            match b {
                b'\r' => {
                    self.saw_cr = true;
                }
                b'\n' => {
                    emitted.extend_from_slice(&self.pending);
                    emitted.push(b'\n');
                    self.pending.clear();
                }
                other => {
                    self.pending.push(other);
                    if self.pending.len() >= MAX_PENDING_CR_LINE_BYTES {
                        emitted.extend_from_slice(&self.pending);
                        self.pending.clear();
                    }
                }
            }
        }
        emitted
    }

    /// Drains any pending partial line bytes (called on EOF or after [`CR_IDLE_FLUSH_MS`] silence).
    pub fn flush(&mut self) -> Vec<u8> {
        self.saw_cr = false;
        std::mem::take(&mut self.pending)
    }
}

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
    pub dropped_bytes: u64,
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
    pub dropped_bytes: u64,
}

/// Non-destructive log slice returned by [`OutputSpool::read_tail_readonly`] and
/// [`OutputSpool::read_from_offset_readonly`] for Control Plane client/CLI inspection without
/// touching the owning Bot's incremental `read_cursor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadonlyLogSlice {
    /// UTF-8 log slice aligned to clean codepoint boundaries.
    pub text: String,
    /// Logical byte offset of the first byte in `text`.
    pub start_offset: u64,
    /// Logical byte offset immediately after `text`.
    pub next_offset: u64,
    /// Total logical bytes captured by this spool so far.
    pub total_bytes: u64,
    /// Number of bytes omitted from the on-disk spool file after hitting `max_spool_file_bytes`.
    pub dropped_bytes: u64,
    /// Bytes skipped because the requested offset fell behind both disk spool and RAM ring.
    pub skipped_bytes: u64,
    /// `true` when additional buffered bytes exist beyond `next_offset`.
    pub has_more: bool,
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
    dropped_bytes: u64,
    /// Monotonic timestamp of the most recent non-empty output chunk (or creation time).
    last_output_at: Instant,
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
                dropped_bytes: 0,
                last_output_at: Instant::now(),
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

    /// Returns `true` when buffered output exists past the current incremental `read_cursor`.
    #[must_use]
    pub fn has_unread(&self) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.read_cursor < guard.total_bytes
    }

    /// Returns total logical output bytes captured so far.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.total_bytes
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

    /// Returns `(total_output_bytes, dropped_bytes)` counters.
    #[must_use]
    pub fn byte_counters(&self) -> (u64, u64) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.total_bytes, guard.dropped_bytes)
    }

    /// Strips ANSI escape sequences from `folded` (already CR-folded by a per-stream [`CrFolder`]),
    /// appends the cleaned bytes into the bounded in-memory buffers under a single lock, notifies
    /// waiters, and returns the cleaned bytes to mirror to disk.
    pub fn push_folded(&self, folded: &[u8]) -> Vec<u8> {
        if folded.is_empty() {
            return Vec::new();
        }
        let cleaned = strip_ansi_escapes::strip(folded);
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
    pub fn record_dropped_bytes(&self, count: u64) {
        if count == 0 {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.dropped_bytes = guard.dropped_bytes.saturating_add(count);
    }

    /// Produces a UTF-8-safe head+tail preview bounded to `max_inline_bytes`.
    #[must_use]
    pub fn snapshot_inline(&self, max_inline_bytes: usize) -> InlineOutputSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snapshot_inline_locked(&guard, max_inline_bytes)
    }

    /// Atomically produces a bounded head+tail preview and advances the incremental `read_cursor`
    /// to the exact end of the snapshotted output under a single lock, preventing bytes written
    /// concurrently during foreground-to-background handoff from being silently skipped.
    #[must_use]
    pub fn snapshot_inline_and_advance_cursor(
        &self,
        max_inline_bytes: usize,
    ) -> InlineOutputSnapshot {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snap = snapshot_inline_locked(&guard, max_inline_bytes);
        guard.read_cursor = guard.total_bytes;
        snap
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
                dropped_bytes: guard.dropped_bytes,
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
            dropped_bytes: guard.dropped_bytes,
        }
    }

    /// Reads the trailing `tail_bytes` of captured output without touching `read_cursor`.
    ///
    /// Serves directly from the in-memory ring whenever it covers the requested window, and falls
    /// back to the private on-disk spool file (when present and uncapped) for larger windows.
    #[must_use]
    pub fn read_tail_readonly(&self, tail_bytes: usize) -> ReadonlyLogSlice {
        let budget = tail_bytes.min(MAX_CLIENT_READ_BYTES);
        let (total_bytes, tail_start_offset, dropped_bytes, ram_snapshot) = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if budget == 0 || guard.total_bytes == 0 {
                return ReadonlyLogSlice {
                    text: String::new(),
                    start_offset: guard.total_bytes,
                    next_offset: guard.total_bytes,
                    total_bytes: guard.total_bytes,
                    dropped_bytes: guard.dropped_bytes,
                    skipped_bytes: 0,
                    has_more: false,
                };
            }
            let desired_start = guard
                .total_bytes
                .saturating_sub(u64::try_from(budget).unwrap_or(u64::MAX));
            if desired_start >= guard.tail_start_offset {
                let rel_start =
                    usize::try_from(desired_start.saturating_sub(guard.tail_start_offset))
                        .unwrap_or(0)
                        .min(guard.tail.len());
                let raw = copy_deque_range(&guard.tail, rel_start, guard.tail.len());
                let (text, leading_skip) = decode_utf8_tail(&raw, desired_start > 0);
                let start_offset =
                    desired_start.saturating_add(u64::try_from(leading_skip).unwrap_or(0));
                return ReadonlyLogSlice {
                    text,
                    start_offset,
                    next_offset: guard.total_bytes,
                    total_bytes: guard.total_bytes,
                    dropped_bytes: guard.dropped_bytes,
                    skipped_bytes: 0,
                    has_more: false,
                };
            }
            let ram = copy_deque_range(&guard.tail, 0, guard.tail.len());
            (
                guard.total_bytes,
                guard.tail_start_offset,
                guard.dropped_bytes,
                ram,
            )
        };

        let desired_start = total_bytes.saturating_sub(u64::try_from(budget).unwrap_or(u64::MAX));
        if dropped_bytes == 0
            && let Some(path) = self.spool_path.as_deref()
            && let Ok(prefix) = read_disk_range(path, desired_start, tail_start_offset)
            && !prefix.is_empty()
        {
            let mut combined = prefix;
            combined.extend_from_slice(&ram_snapshot);
            let actual_window_start =
                total_bytes.saturating_sub(u64::try_from(combined.len()).unwrap_or(u64::MAX));
            let (text, leading_skip) = decode_utf8_tail(&combined, actual_window_start > 0);
            let start_offset =
                actual_window_start.saturating_add(u64::try_from(leading_skip).unwrap_or(0));
            return ReadonlyLogSlice {
                text,
                start_offset,
                next_offset: total_bytes,
                total_bytes,
                dropped_bytes,
                skipped_bytes: 0,
                has_more: false,
            };
        }

        let (text, leading_skip) = decode_utf8_tail(&ram_snapshot, tail_start_offset > 0);
        let start_offset =
            tail_start_offset.saturating_add(u64::try_from(leading_skip).unwrap_or(0));
        ReadonlyLogSlice {
            text,
            start_offset,
            next_offset: total_bytes,
            total_bytes,
            dropped_bytes,
            skipped_bytes: 0,
            has_more: false,
        }
    }

    /// Reads up to `max_bytes` starting at logical `offset` without mutating `read_cursor`.
    ///
    /// Serves directly from RAM when `offset >= tail_start_offset`, falls back to the private
    /// on-disk spool file for older offsets, and reports `skipped_bytes` if bytes prior to the
    /// RAM ring were unavailable on disk.
    #[must_use]
    pub fn read_from_offset_readonly(&self, offset: u64, max_bytes: usize) -> ReadonlyLogSlice {
        let budget = max_bytes.clamp(128, MAX_CLIENT_READ_BYTES);
        let (total_bytes, dropped_bytes) = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if offset >= guard.total_bytes {
                return ReadonlyLogSlice {
                    text: String::new(),
                    start_offset: guard.total_bytes,
                    next_offset: guard.total_bytes,
                    total_bytes: guard.total_bytes,
                    dropped_bytes: guard.dropped_bytes,
                    skipped_bytes: 0,
                    has_more: false,
                };
            }
            if offset >= guard.tail_start_offset {
                let rel_start = usize::try_from(offset.saturating_sub(guard.tail_start_offset))
                    .unwrap_or(guard.tail.len())
                    .min(guard.tail.len());
                let available = guard.tail.len() - rel_start;
                let take_raw = available.min(budget.saturating_add(4));
                let raw = copy_deque_range(&guard.tail, rel_start, rel_start + take_raw);
                let (text, consumed) = decode_utf8_bounded(&raw, budget.min(available));
                let next_offset = offset.saturating_add(u64::try_from(consumed).unwrap_or(0));
                return ReadonlyLogSlice {
                    text,
                    start_offset: offset,
                    next_offset,
                    total_bytes: guard.total_bytes,
                    dropped_bytes: guard.dropped_bytes,
                    skipped_bytes: 0,
                    has_more: next_offset < guard.total_bytes,
                };
            }
            (guard.total_bytes, guard.dropped_bytes)
        };

        if let Some(path) = self.spool_path.as_deref()
            && let Ok(raw) = read_disk_chunk(path, offset, budget.saturating_add(4))
            && !raw.is_empty()
        {
            let (text, consumed) = decode_utf8_bounded(&raw, budget.min(raw.len()));
            let next_offset = offset.saturating_add(u64::try_from(consumed).unwrap_or(0));
            return ReadonlyLogSlice {
                text,
                start_offset: offset,
                next_offset,
                total_bytes,
                dropped_bytes,
                skipped_bytes: 0,
                has_more: next_offset < total_bytes,
            };
        }

        // Disk spool missing or capped prior to `offset`: clamp cleanly to the live RAM ring.
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let effective_start = guard.tail_start_offset;
        let skipped_bytes = effective_start.saturating_sub(offset);
        let available = guard.tail.len();
        let take_raw = available.min(budget.saturating_add(4));
        let raw = copy_deque_range(&guard.tail, 0, take_raw);
        let (text, consumed) = decode_utf8_bounded(&raw, budget.min(available));
        let next_offset = effective_start.saturating_add(u64::try_from(consumed).unwrap_or(0));
        ReadonlyLogSlice {
            text,
            start_offset: effective_start,
            next_offset,
            total_bytes: guard.total_bytes,
            dropped_bytes: guard.dropped_bytes,
            skipped_bytes,
            has_more: next_offset < guard.total_bytes,
        }
    }

    /// Continuously drains an async pipe (`stdout` or `stderr`) through a stream-local
    /// [`CrFolder`] into this spool and optional bounded disk file until EOF, flushing newline-free
    /// interactive prompts after [`CR_IDLE_FLUSH_MS`] silence and never blocking the child past
    /// disk spool caps.
    pub async fn drain_stream<R>(
        self: Arc<Self>,
        mut reader: R,
        disk_file: Option<Arc<tokio::sync::Mutex<DiskSpoolWriter>>>,
    ) where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let mut buf = [0_u8; 8 * 1024];
        let mut cr = CrFolder::new();
        let idle_dur = Duration::from_millis(CR_IDLE_FLUSH_MS);

        loop {
            let read_res = if cr.has_pending() {
                tokio::select! {
                    biased;
                    res = reader.read(&mut buf) => Some(res),
                    () = tokio::time::sleep(idle_dur) => None,
                }
            } else {
                Some(reader.read(&mut buf).await)
            };

            match read_res {
                Some(Ok(0) | Err(_)) => break,
                Some(Ok(n)) => {
                    let folded = cr.push(&buf[..n]);
                    self.emit_folded(&folded, disk_file.as_ref()).await;
                }
                None => {
                    // Stream paused with a newline-free prompt (e.g. `>>> `): flush immediately.
                    let flushed = cr.flush();
                    self.emit_folded(&flushed, disk_file.as_ref()).await;
                }
            }
        }

        let trailing = cr.flush();
        self.emit_folded(&trailing, disk_file.as_ref()).await;
    }

    async fn emit_folded(
        &self,
        folded: &[u8],
        disk_file: Option<&Arc<tokio::sync::Mutex<DiskSpoolWriter>>>,
    ) {
        if folded.is_empty() {
            return;
        }
        let cleaned = self.push_folded(folded);
        if !cleaned.is_empty()
            && let Some(writer) = disk_file
        {
            let dropped = writer.lock().await.write_bounded(&cleaned).await;
            if dropped > 0 {
                self.record_dropped_bytes(dropped);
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

fn snapshot_inline_locked(guard: &SpoolInner, max_inline_bytes: usize) -> InlineOutputSnapshot {
    let budget = max_inline_bytes.max(128);
    let total = guard.total_bytes;
    let dropped = guard.dropped_bytes;
    let total_usize = usize::try_from(total).unwrap_or(usize::MAX);

    if guard.tail_start_offset == 0 && total_usize <= budget {
        let all = copy_deque_range(&guard.tail, 0, guard.tail.len());
        return InlineOutputSnapshot {
            text: lossy_utf8_prefix(&all, budget),
            total_bytes: total,
            truncated_bytes: 0,
            dropped_bytes: dropped,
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
        dropped_bytes: dropped,
    }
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

fn decode_utf8_tail(bytes: &[u8], may_split_leading: bool) -> (String, usize) {
    if bytes.is_empty() {
        return (String::new(), 0);
    }
    let mut skip = 0_usize;
    if may_split_leading {
        while skip < bytes.len() && (bytes[skip] & 0b1100_0000) == 0b1000_0000 {
            skip += 1;
        }
    }
    let slice = &bytes[skip..];
    (String::from_utf8_lossy(slice).into_owned(), skip)
}

fn read_disk_range(
    path: &std::path::Path,
    start: u64,
    end_exclusive: u64,
) -> std::io::Result<Vec<u8>> {
    if end_exclusive <= start {
        return Ok(Vec::new());
    }
    let want = usize::try_from(end_exclusive - start)
        .unwrap_or(MAX_CLIENT_READ_BYTES)
        .min(MAX_CLIENT_READ_BYTES);
    read_disk_chunk(path, start, want)
}

fn read_disk_chunk(
    path: &std::path::Path,
    offset: u64,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    let file_len = file.metadata()?.len();
    if offset >= file_len {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(offset))?;
    let to_read = usize::try_from(file_len.saturating_sub(offset))
        .unwrap_or(max_bytes)
        .min(max_bytes);
    let mut buf = vec![0_u8; to_read];
    let mut filled = 0_usize;
    while filled < to_read {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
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
