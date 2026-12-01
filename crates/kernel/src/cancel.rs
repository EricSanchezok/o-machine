// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lightweight, lock-free hierarchical cooperative cancellation primitive.

use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};

/// Cheaply cloneable cooperative cancellation token with hierarchical child propagation.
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

    /// Completes as soon as cancellation is signaled (immediately if already cancelled).
    #[inline]
    pub fn cancelled(&self) -> WaitForCancellationFuture<'_> {
        self.0.cancelled()
    }
}

#[cfg(test)]
mod tests {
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
}
