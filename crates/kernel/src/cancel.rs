// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lock-free hierarchical cooperative cancellation primitive and RAII drop guard.

use std::future::Future;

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

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::CancelToken;

    #[tokio::test]
    async fn parent_cancellation_propagates_one_way_to_children() {
        let parent = CancelToken::new();
        let child_a = parent.child();
        let child_b = parent.child();

        child_a.cancel();
        assert!(child_a.is_cancelled());
        assert!(!parent.is_cancelled());
        assert!(!child_b.is_cancelled());

        parent.cancel();
        child_b.cancelled().await;
        assert!(child_b.is_cancelled());
    }

    #[tokio::test]
    async fn drop_guard_cancels_on_scope_exit_unless_disarmed() {
        let scoped = CancelToken::new();
        let child = scoped.child();
        {
            let _guard = scoped.drop_guard();
            assert!(!child.is_cancelled());
        }
        assert!(scoped.is_cancelled());
        assert!(child.is_cancelled());

        let kept = CancelToken::new();
        let guard = kept.clone().into_drop_guard();
        let recovered = guard.disarm();
        assert!(!kept.is_cancelled());
        assert!(!recovered.is_cancelled());
    }

    #[tokio::test]
    async fn run_until_cancelled_prioritizes_cancellation_over_ready_future() {
        let token = CancelToken::new();
        assert_eq!(token.run_until_cancelled(async { 42_u32 }).await, Some(42));

        token.cancel();
        // Even when the inner future is immediately ready, an already-cancelled token yields None.
        assert_eq!(token.run_until_cancelled(async { 42_u32 }).await, None);
        assert_eq!(token.run_until_cancelled(pending::<()>()).await, None);
    }
}
