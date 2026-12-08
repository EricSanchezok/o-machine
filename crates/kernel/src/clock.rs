// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Monotonic non-decreasing wall-clock boundary and deterministic virtual clock for tests.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Monotonic non-decreasing wall-clock source returning Unix epoch milliseconds.
///
/// # Time Discipline
/// - Use [`Clock::now_ms`] for persisted `Event.created_at` timestamps, `TelemetryEntry` points,
///   `BlobStore` TTL horizons, and compactor cooldown watermarks.
/// - Always use `tokio::time::Instant` / `std::time::Instant` for elapsed latency (`latency_ms`)
///   and execution timeouts.
pub trait Clock: fmt::Debug + Send + Sync {
    /// Returns the current Unix epoch timestamp in milliseconds (`>= 0`, monotonically non-decreasing).
    fn now_ms(&self) -> i64;
}

/// Production [`Clock`] backed by `SystemTime::now()` with a lock-free high-water floor
/// preventing backward timestamp jumps across NTP step adjustments or host suspend/resume cycles.
#[derive(Debug, Default)]
pub struct SystemClock {
    last_ms: AtomicI64,
}

impl SystemClock {
    /// Creates a new [`SystemClock`] with its monotonic floor initialized to `0`.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_ms: AtomicI64::new(0),
        }
    }

    /// Creates a [`SystemClock`] seeded with a minimum Unix millisecond floor (e.g. the latest
    /// persisted `Event.created_at` on process startup so timestamps never regress across restarts).
    #[inline]
    #[must_use]
    pub const fn with_floor(min_unix_ms: i64) -> Self {
        Self {
            last_ms: AtomicI64::new(if min_unix_ms < 0 { 0 } else { min_unix_ms }),
        }
    }

    /// Convenience constructor returning a shared [`Clock`] trait object.
    #[must_use]
    pub fn shared() -> Arc<dyn Clock> {
        Arc::new(Self::new())
    }

    /// Returns the current monotonic non-decreasing Unix epoch timestamp in milliseconds.
    #[inline]
    pub fn now_ms(&self) -> i64 {
        let raw = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        self.clamp_monotonic(raw)
    }

    #[inline]
    fn clamp_monotonic(&self, raw_ms: i64) -> i64 {
        let non_negative = raw_ms.max(0);
        self.last_ms
            .fetch_max(non_negative, Ordering::AcqRel)
            .max(non_negative)
    }
}

impl Clock for SystemClock {
    #[inline]
    fn now_ms(&self) -> i64 {
        Self::now_ms(self)
    }
}

/// Deterministic, lock-free controllable [`Clock`] for testing TTL expiry, cooldown windows,
/// and time-series queries without sleeping in real wall-clock time.
#[derive(Debug)]
pub struct ManualClock {
    now_ms: AtomicI64,
}

impl ManualClock {
    /// Creates a [`ManualClock`] anchored at `initial_ms` (clamped to `>= 0`).
    #[inline]
    #[must_use]
    pub const fn new(initial_ms: i64) -> Self {
        Self {
            now_ms: AtomicI64::new(if initial_ms < 0 { 0 } else { initial_ms }),
        }
    }

    /// Returns the current virtual Unix epoch timestamp in milliseconds.
    #[inline]
    pub fn now_ms(&self) -> i64 {
        self.now_ms.load(Ordering::Acquire)
    }

    /// Advances the clock forward by `delta_ms` (`<= 0` is a no-op to preserve monotonicity),
    /// returning the updated Unix millisecond timestamp.
    pub fn advance_ms(&self, delta_ms: i64) -> i64 {
        if delta_ms <= 0 {
            return self.now_ms();
        }
        let mut prev = self.now_ms.load(Ordering::Acquire);
        loop {
            let next = prev.saturating_add(delta_ms);
            match self
                .now_ms
                .compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Clock for ManualClock {
    #[inline]
    fn now_ms(&self) -> i64 {
        Self::now_ms(self)
    }
}

const MS_PER_DAY: i64 = 86_400_000;

/// Formats a Unix epoch timestamp in milliseconds as an RFC 3339 UTC timestamp
/// (`YYYY-MM-DDTHH:MM:SSZ`, zero external dependencies).
// Source: Howard Hinnant's public-domain Gregorian calendar conversion (`civil_from_days`).
#[must_use]
pub(crate) fn format_utc_rfc3339(epoch_ms: i64) -> String {
    let days = epoch_ms.div_euclid(MS_PER_DAY);
    let rem_ms = epoch_ms.rem_euclid(MS_PER_DAY);
    let hour = rem_ms / 3_600_000;
    let minute = (rem_ms % 3_600_000) / 60_000;
    let second = (rem_ms % 60_000) / 1_000;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}
