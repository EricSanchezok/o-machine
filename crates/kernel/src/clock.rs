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

    /// Advances the clock to at least `target_ms` (never moving backward),
    /// returning the resulting Unix millisecond timestamp.
    #[inline]
    pub fn set_ms(&self, target_ms: i64) -> i64 {
        let clamped = target_ms.max(0);
        self.now_ms
            .fetch_max(clamped, Ordering::AcqRel)
            .max(clamped)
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

#[cfg(test)]
mod tests {
    use super::{Clock, ManualClock, SystemClock};

    #[test]
    fn system_clock_clamps_backward_ntp_skews_and_negative_epochs() {
        let clock = SystemClock::new();
        assert_eq!(clock.clamp_monotonic(-500), 0);
        assert_eq!(clock.clamp_monotonic(1_700_000_000_100), 1_700_000_000_100);
        assert_eq!(clock.clamp_monotonic(1_700_000_000_250), 1_700_000_000_250);
        // Simulated NTP step backward by 80ms must hold the high-water mark.
        assert_eq!(clock.clamp_monotonic(1_700_000_000_170), 1_700_000_000_250);
        assert_eq!(clock.clamp_monotonic(1_700_000_000_251), 1_700_000_000_251);
        assert!(SystemClock::new().now_ms() > 0);
    }

    #[test]
    fn manual_clock_advances_saturatingly_and_never_regresses() {
        let clock = ManualClock::new(-10);
        assert_eq!(clock.now_ms(), 0);
        assert_eq!(clock.advance_ms(1_500), 1_500);
        assert_eq!(clock.advance_ms(-200), 1_500);
        assert_eq!(clock.set_ms(900), 1_500);
        assert_eq!(clock.set_ms(5_000), 5_000);
        assert_eq!(clock.advance_ms(i64::MAX), i64::MAX);
        let as_trait: &dyn Clock = &clock;
        assert_eq!(as_trait.now_ms(), i64::MAX);
    }
}
