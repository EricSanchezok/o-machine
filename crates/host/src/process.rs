// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared async child-process supervision primitives (`process` feature):
//! non-UTF-8-safe, OOM-proof bounded pipe draining, AWS-derived jittered exponential backoff,
//! and cross-platform OS termination signals (`SIGINT` / `SIGTERM`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::RngExt as _;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tokio::task::JoinHandle;
use tracing::debug;

/// Maximum UTF-8 bytes retained per drained line before discarding the remainder of the line.
pub const DEFAULT_MAX_DRAIN_LINE_BYTES: usize = 512;

/// Spawns a background task that drains `reader` (`stderr` or `stdout`) continuously until EOF,
/// never stalling on non-UTF-8 bytes and never allocating unbounded memory on lines without `\n`.
///
/// When `ring` is `Some`, each sanitized line (capped to `max_line_bytes` bytes) is appended into
/// the bounded ring buffer of `ring_capacity` lines. Every line is logged at `debug!` with
/// structured `(target_label, stream, line)` fields so child `INFO` logs are never misclassified
/// as host warnings.
pub fn spawn_bounded_pipe_drain<R>(
    target_label: String,
    stream: &'static str,
    reader: R,
    ring: Option<(Arc<Mutex<VecDeque<String>>>, usize)>,
    max_line_bytes: usize,
) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let cap_bytes = max_line_bytes.max(64);
    tokio::spawn(async move {
        let mut reader = BufReader::with_capacity(8 * 1024, reader);
        let mut line_buf: Vec<u8> = Vec::with_capacity(cap_bytes.min(1024));
        let mut truncated = false;

        loop {
            let chunk = match reader.fill_buf().await {
                Ok([]) => {
                    if !line_buf.is_empty() {
                        emit_line(&target_label, stream, &line_buf, truncated, ring.as_ref());
                    }
                    break;
                }
                Ok(buf) => buf,
                Err(_) => break,
            };

            let mut consumed = 0_usize;
            while consumed < chunk.len() {
                let slice = &chunk[consumed..];
                if let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') {
                    append_bounded(&mut line_buf, &slice[..nl_pos], cap_bytes, &mut truncated);
                    emit_line(&target_label, stream, &line_buf, truncated, ring.as_ref());
                    line_buf.clear();
                    truncated = false;
                    consumed += nl_pos + 1;
                } else {
                    append_bounded(&mut line_buf, slice, cap_bytes, &mut truncated);
                    consumed = chunk.len();
                }
            }
            reader.consume(consumed);
        }
    })
}

fn append_bounded(dst: &mut Vec<u8>, src: &[u8], cap_bytes: usize, truncated: &mut bool) {
    if dst.len() < cap_bytes {
        let take = (cap_bytes - dst.len()).min(src.len());
        dst.extend_from_slice(&src[..take]);
        if take < src.len() {
            *truncated = true;
        }
    } else if !src.is_empty() {
        *truncated = true;
    }
}

fn emit_line(
    target_label: &str,
    stream: &'static str,
    raw: &[u8],
    truncated: bool,
    ring: Option<&(Arc<Mutex<VecDeque<String>>>, usize)>,
) {
    let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
    let mut text = String::from_utf8_lossy(trimmed).into_owned();
    if truncated {
        text.push_str("...[truncated]");
    }
    if text.trim().is_empty() {
        return;
    }
    debug!(target = %target_label, stream = stream, line = %text, "child process output");
    if let Some((buf, max_lines)) = ring
        && *max_lines > 0
        && let Ok(mut guard) = buf.lock()
    {
        while guard.len() >= *max_lines {
            guard.pop_front();
        }
        guard.push_back(text);
    }
}

/// Computes bounded jittered exponential backoff in `[ceiling/2, ceiling]` (milliseconds)
/// for repeated crash/reconnect attempts.
// Source: AWS Architecture Blog, "Exponential Backoff And Jitter" —
// https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
// Derived: Equal Jitter (`ceiling/2..=ceiling`) prevents synchronized reconnect thundering herds
// while guaranteeing a non-trivial cool-down floor after rapid child crashes.
#[must_use]
pub fn compute_jittered_backoff(failures: u32, base_ms: u64, max_ms: u64) -> Duration {
    let shift = failures.saturating_sub(1).min(10);
    let ceiling = base_ms
        .saturating_mul(1_u64 << shift)
        .min(max_ms.max(base_ms));
    let low = (ceiling / 2).max(250).min(ceiling);
    let ms = if low >= ceiling {
        ceiling
    } else {
        rand::rng().random_range(low..=ceiling)
    };
    Duration::from_millis(ms)
}

/// Waits until the OS delivers a graceful termination signal (`SIGINT` or Unix `SIGTERM`).
pub async fn wait_os_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
