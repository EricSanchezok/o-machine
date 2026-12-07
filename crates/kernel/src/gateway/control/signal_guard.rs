// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runtime guardrails for Channel 2 (`signal.emit`):
//! - [`SignalCausalTracker`]: 16,384-entry bounded causal ring with boot-unique `sig_<boot8>_<seq>` IDs
//!   and `signal_max_hops` enforcement;
//! - [`SignalEmitLimiter`]: deterministic `Clock`-backed per-`SourceId` sliding 60-second rate limiter
//!   computing exact `retry_after_secs` and pruning idle entries automatically;
//! - [`json_serialized_len_bounded`]: zero-allocation JSON byte-length guard short-circuiting past limits.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use proto::{SourceId, Value};

use crate::error::{KernelError, Result};

const MAX_TRACKED_SIGNALS: usize = 16_384;
const MINUTE_WINDOW_MS: i64 = 60_000;
const IDLE_PRUNE_THRESHOLD: usize = 256;

#[derive(Clone)]
struct TrackedSignal {
    hop: u8,
    correlation_id: String,
}

#[derive(Default)]
struct CausalTrackerState {
    order: VecDeque<String>,
    entries: HashMap<String, TrackedSignal>,
}

/// Bounded in-memory causal chain tracker assigning boot-unique `sig_<boot8>_<seq>` IDs,
/// propagating `correlation_id`, and enforcing hot-reloadable `signal_max_hops` across both
/// direct `Signal -> Signal` and cross-channel `Signal -> Control -> Signal` reaction chains.
pub(crate) struct SignalCausalTracker {
    boot_prefix: String,
    seq: AtomicU64,
    state: Mutex<CausalTrackerState>,
}

impl Default for SignalCausalTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SignalCausalTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tracked = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len();
        f.debug_struct("SignalCausalTracker")
            .field("boot_prefix", &self.boot_prefix)
            .field("seq", &self.seq.load(Ordering::Relaxed))
            .field("tracked_signals", &tracked)
            .finish()
    }
}

impl SignalCausalTracker {
    /// Creates a fresh [`SignalCausalTracker`] seeded with a random 32-bit boot salt so signal IDs
    /// never collide across server restarts.
    pub(crate) fn new() -> Self {
        let salt: u32 = rand::random();
        Self {
            boot_prefix: format!("sig_{salt:08x}_"),
            seq: AtomicU64::new(0),
            state: Mutex::new(CausalTrackerState::default()),
        }
    }

    /// Allocates a new `sig_<boot8>_<seq>` ID, resolves optional `parent_signal_id` against
    /// `max_hops`, records the new entry in the bounded ring, and returns
    /// `(id, hop, parent_id, correlation_id)`.
    pub(crate) fn allocate_and_record(
        &self,
        parent_signal_id: Option<&str>,
        max_hops: u8,
    ) -> Result<(String, u8, Option<String>, String)> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let (hop, normalized_parent, parent_corr) = if let Some(raw_pid) = parent_signal_id {
            let pid = raw_pid.trim();
            if pid.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'parent_signal_id' must not be empty".to_owned(),
                ));
            }
            let parent = guard.entries.get(pid).cloned().ok_or_else(|| {
                KernelError::InvalidArgument(format!("unknown or expired parent_signal_id '{pid}'"))
            })?;
            let next_hop = parent.hop.saturating_add(1);
            if next_hop > max_hops {
                return Err(KernelError::SignalHopLimitExceeded { max_hops });
            }
            (next_hop, Some(pid.to_owned()), Some(parent.correlation_id))
        } else {
            (0, None, None)
        };

        let seq = self.seq.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let id = format!("{}{seq}", self.boot_prefix);
        let correlation_id = parent_corr.unwrap_or_else(|| id.clone());

        if guard.entries.len() >= MAX_TRACKED_SIGNALS
            && let Some(oldest) = guard.order.pop_front()
        {
            guard.entries.remove(&oldest);
        }
        guard.order.push_back(id.clone());
        guard.entries.insert(
            id.clone(),
            TrackedSignal {
                hop,
                correlation_id: correlation_id.clone(),
            },
        );
        Ok((id, hop, normalized_parent, correlation_id))
    }
}

/// Deterministic `Clock`-backed per-[`SourceId`] sliding 60-second rate limiter for `"signal.emit"`.
#[derive(Default)]
pub(crate) struct SignalEmitLimiter {
    windows: Mutex<HashMap<SourceId, VecDeque<i64>>>,
}

impl std::fmt::Debug for SignalEmitLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("SignalEmitLimiter")
            .field("tracked_sources", &count)
            .finish()
    }
}

impl SignalEmitLimiter {
    /// Checks and records one emit attempt for `source_id` against `max_per_minute` (`0` disables),
    /// returning exact `retry_after_secs` when rate limited.
    pub(crate) fn check_and_record(
        &self,
        source_id: &SourceId,
        max_per_minute: u32,
        now_ms: i64,
    ) -> Result<()> {
        if max_per_minute == 0 {
            return Ok(());
        }
        let cutoff = now_ms.saturating_sub(MINUTE_WINDOW_MS);
        let mut guard = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() > IDLE_PRUNE_THRESHOLD {
            guard.retain(|_, w| w.back().is_some_and(|&ts| ts > cutoff));
        }
        let window = guard.entry(source_id.clone()).or_default();
        while window.front().is_some_and(|&ts| ts <= cutoff) {
            window.pop_front();
        }
        if window.len() >= max_per_minute as usize {
            let oldest = window.front().copied().unwrap_or(now_ms);
            let remaining_ms = oldest
                .saturating_add(MINUTE_WINDOW_MS)
                .saturating_sub(now_ms)
                .max(1);
            let retry_after_secs = u64::try_from(remaining_ms)
                .unwrap_or(1)
                .div_ceil(1_000)
                .max(1);
            return Err(KernelError::SignalRateLimited {
                max_per_minute,
                retry_after_secs,
            });
        }
        window.push_back(now_ms);
        Ok(())
    }

    /// Clears all in-memory rate-limit window state for `source_id` (e.g. on `ext.remove`).
    pub(crate) fn clear_source(&self, source_id: &SourceId) {
        self.windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(source_id);
    }
}

/// Counts the exact compact JSON byte length of `value` without allocating an output buffer,
/// aborting serialization as soon as the byte count exceeds `max_bytes`.
pub(crate) fn json_serialized_len_bounded(value: &Value, max_bytes: usize) -> Result<usize> {
    struct CountingWriter {
        written: usize,
        limit: usize,
        exceeded: bool,
    }

    impl io::Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let next = self.written.saturating_add(buf.len());
            self.written = next;
            if next > self.limit {
                self.exceeded = true;
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "json byte limit exceeded",
                ));
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut writer = CountingWriter {
        written: 0,
        limit: max_bytes,
        exceeded: false,
    };
    match serde_json::to_writer(&mut writer, value) {
        Ok(()) => Ok(writer.written),
        Err(_) if writer.exceeded => Err(KernelError::InvalidArgument(format!(
            "serialized JSON payload exceeds maximum of {max_bytes} bytes"
        ))),
        Err(err) => Err(KernelError::InvalidArgument(format!(
            "cannot serialize JSON payload: {err}"
        ))),
    }
}
