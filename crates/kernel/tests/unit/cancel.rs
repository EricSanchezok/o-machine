// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CancelToken` hierarchical propagation, `CancelGuard` RAII drop semantics, and `run_until_cancelled`.

use std::future::pending;

use kernel::CancelToken;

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
