// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lock-free hierarchical cooperative cancellation primitive, RAII drop guard, and lazy sliding
//! `Heartbeat` idle watchdog shared by `capability` and `hook`.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};

/// RAII guard that automatically cancels its associated [`CancelToken`] when dropped,
/// unless explicitly disarmed via [`CancelGuard::disarm`].
#[must_use = "dropping a CancelGuard immediately cancels its CancelToken"]
#[derive(Debug)]
pub struct CancelGuard(DropGuard);

impl CancelGuard {
    /// Consumes the guard without cancelling the underlying [`CancelToken`], returning it.
    #[inline]
    pub fn disarm(self) -> CancelToken {
        CancelToken(self.0.disarm())
    }
}

/// Cheaply cloneable cooperative cancellation token with hierarchical one-way child propagation.
#[repr(transparent)]
#[must_use]
#[derive(Debug, Clone, Default)]
pub struct CancelToken(CancellationToken);

impl CancelToken {
    /// Creates a new uncancelled root token.
    #[inline]
    pub fn new() -> Self {
        Self(CancellationToken::new())
    }

    /// Creates a child token cancelled automatically when `self` is cancelled,
    /// while allowing independent cancellation of the child alone.
    #[inline]
    pub fn child(&self) -> Self {
        Self(self.0.child_token())
    }

    /// Signals cancellation to this token and all derived child tokens.
    #[inline]
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// Returns `true` if cancellation has already been signaled.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Returns an RAII [`CancelGuard`] that cancels a clone of `self` when dropped.
    #[inline]
    pub fn drop_guard(&self) -> CancelGuard {
        CancelGuard(self.0.clone().drop_guard())
    }

    /// Converts `self` into an RAII [`CancelGuard`] that cancels the token when dropped.
    #[inline]
    pub fn into_drop_guard(self) -> CancelGuard {
        CancelGuard(self.0.drop_guard())
    }

    /// Completes as soon as cancellation is signaled (immediately if already cancelled).
    ///
    /// Returns an opaque `Send + Sync` future so downstream crates stay decoupled from `tokio-util`.
    #[inline]
    pub fn cancelled(&self) -> impl Future<Output = ()> + Send + Sync + '_ {
        self.0.cancelled()
    }

    /// Polls `fut` until completion or until cancellation is signaled, checking cancellation
    /// deterministically before polling `fut` on every wakeup.
    ///
    /// Returns `Some(output)` if `fut` completed first, or `None` if cancelled.
    #[inline]
    pub fn run_until_cancelled<'a, F>(
        &'a self,
        fut: F,
    ) -> impl Future<Output = Option<F::Output>> + 'a
    where
        F: Future + 'a,
    {
        self.0.run_until_cancelled(fut)
    }
}

#[derive(Debug)]
struct HeartbeatInner {
    origin: Instant,
    last_beat_ns: AtomicU64,
}

/// Cheaply cloneable liveness handle resetting sliding idle watchdogs on progress.
// Source: Netty `IdleStateHandler` lazy deadline pattern —
// https://github.com/netty/netty/blob/4.1/handler/src/main/java/io/netty/handler/timeout/IdleStateHandler.java
// Derived: recording monotonic elapsed nanoseconds in an AtomicU64 on hot-path `touch()` avoids
// resetting timer-wheel entries on every stdout/progress packet; the timer wakes only once per window.
#[derive(Debug, Clone)]
pub struct Heartbeat(Arc<HeartbeatInner>);

impl Default for Heartbeat {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Heartbeat {
    /// Creates a fresh [`Heartbeat`] anchored at the current monotonic instant.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(HeartbeatInner {
            origin: Instant::now(),
            last_beat_ns: AtomicU64::new(0),
        }))
    }

    /// Signals live progress in `O(1)` (~5ns lock-free store), extending the idle watchdog window.
    #[inline]
    pub fn touch(&self) {
        let elapsed_ns = u64::try_from(self.0.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.0.last_beat_ns.fetch_max(elapsed_ns, Ordering::Release);
    }

    /// Returns the monotonic duration elapsed since the most recent [`Heartbeat::touch`].
    #[inline]
    pub(crate) fn idle_duration(&self) -> Duration {
        let now_ns = u64::try_from(self.0.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let last_ns = self.0.last_beat_ns.load(Ordering::Acquire);
        Duration::from_nanos(now_ns.saturating_sub(last_ns))
    }
}

/// Marker returned when [`run_with_idle_timeout`] observes no [`Heartbeat::touch`] for an entire window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IdleTimedOut;

/// Polls `fut` under a sliding `idle_timeout` window (`Duration::ZERO` disables the watchdog).
pub(crate) async fn run_with_idle_timeout<F>(
    idle_timeout: Duration,
    heartbeat: &Heartbeat,
    fut: F,
) -> Result<F::Output, IdleTimedOut>
where
    F: Future,
{
    if idle_timeout.is_zero() {
        return Ok(fut.await);
    }

    heartbeat.touch();
    tokio::pin!(fut);

    loop {
        let idle = heartbeat.idle_duration();
        let Some(remaining) = idle_timeout.checked_sub(idle) else {
            return Err(IdleTimedOut);
        };
        if remaining.is_zero() {
            return Err(IdleTimedOut);
        }

        tokio::select! {
            biased;
            output = &mut fut => return Ok(output),
            () = tokio::time::sleep(remaining) => {}
        }
    }
}
