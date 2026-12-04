// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Re-exported cooperative cancellation primitives ([`CancelToken`], [`CancelGuard`]) and lazy
//! sliding [`Heartbeat`] idle watchdog shared by `capability` and `hook`.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::time::Instant;

pub use proto::cancel::{CancelGuard, CancelToken};

#[derive(Debug)]
struct HeartbeatInner {
    origin: Instant,
    last_activity_ms: AtomicU64,
}

/// Lock-free liveness handle passed into `Capability::invoke` and `Hook::call`.
///
/// Calling [`Heartbeat::touch`] resets the sliding idle watchdog in `O(1)` (~1ns atomic store)
/// with zero channel overhead, allowing healthy long-horizon executions to run indefinitely.
#[derive(Debug, Clone)]
pub struct Heartbeat {
    inner: Arc<HeartbeatInner>,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self::new()
    }
}

impl Heartbeat {
    /// Creates a new [`Heartbeat`] initialized to the current monotonic instant.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(HeartbeatInner {
                origin: Instant::now(),
                last_activity_ms: AtomicU64::new(0),
            }),
        }
    }

    /// Signals forward progress and resets the sliding idle timeout clock.
    #[inline]
    pub fn touch(&self) {
        let elapsed_ms = u64::try_from(self.inner.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.inner
            .last_activity_ms
            .store(elapsed_ms, Ordering::Release);
    }

    /// Returns the monotonic [`Instant`] of the most recent [`Heartbeat::touch`] (or creation).
    #[inline]
    pub fn last_activity(&self) -> Instant {
        let ms = self.inner.last_activity_ms.load(Ordering::Acquire);
        self.inner.origin + Duration::from_millis(ms)
    }
}

/// Runs `fut` under a lazy sliding idle watchdog backed by `heartbeat`.
///
/// - If `idle_timeout` is [`Duration::ZERO`], waits for `fut` with no idle timeout.
/// - Returns `Ok(output)` if `fut` completes, or `Err(())` if no [`Heartbeat::touch`] occurred
///   for `idle_timeout`.
pub(crate) async fn run_with_idle_timeout<F, T>(
    idle_timeout: Duration,
    heartbeat: &Heartbeat,
    fut: F,
) -> std::result::Result<T, ()>
where
    F: Future<Output = T>,
{
    if idle_timeout.is_zero() {
        return Ok(fut.await);
    }

    tokio::pin!(fut);
    let mut deadline = heartbeat.last_activity() + idle_timeout;

    loop {
        tokio::select! {
            biased;
            output = &mut fut => return Ok(output),
            () = tokio::time::sleep_until(deadline) => {
                let next_deadline = heartbeat.last_activity() + idle_timeout;
                if next_deadline <= Instant::now() {
                    return Err(());
                }
                deadline = next_deadline;
            }
        }
    }
}
