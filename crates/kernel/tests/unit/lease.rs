// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Total-order ABBA deadlock prevention, mid-wait cancellation, and strict per-invocation
//! serialization via [`CapabilityRegistry::acquire_leases`].

use std::sync::Arc;

use kernel::capability::CapabilityRegistry;
use kernel::{CancelToken, KernelError};
use proto::SourceId;
use tokio::sync::Notify;

use crate::TestResult;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_prevents_abba_deadlock_under_concurrent_load() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let scope = SourceId::new("node:mac")?;

    let mut handles = Vec::new();
    for i in 0..20_u32 {
        let reg = Arc::clone(&registry);
        let sc = scope.clone();
        let locks = if i % 2 == 0 {
            vec!["lock_a".to_owned(), "lock_b".to_owned()]
        } else {
            vec!["lock_b".to_owned(), "lock_a".to_owned()]
        };
        handles.push(tokio::spawn(async move {
            let _lease = reg
                .acquire_leases(Some(&sc), &locks, &CancelToken::new())
                .await?;
            tokio::task::yield_now().await;
            Ok::<(), KernelError>(())
        }));
    }
    for handle in handles {
        assert_eq!(handle.await?, Ok(()));
    }
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}

#[tokio::test]
async fn registry_cancels_waiting_lease_without_leaking_held_lock() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let scope = SourceId::new("node:mac")?;

    let release_holder = Arc::new(Notify::new());
    let holder_acquired = Arc::new(Notify::new());
    let reg_holder = Arc::clone(&registry);
    let sc_holder = scope.clone();
    let release_inner = Arc::clone(&release_holder);
    let acquired_inner = Arc::clone(&holder_acquired);
    let holder_task = tokio::spawn(async move {
        let _lease = reg_holder
            .acquire_leases(
                Some(&sc_holder),
                &["exclusive".to_owned()],
                &CancelToken::new(),
            )
            .await?;
        acquired_inner.notify_one();
        release_inner.notified().await;
        Ok::<(), KernelError>(())
    });

    holder_acquired.notified().await;
    assert_eq!(registry.active_lease_count(), 1);

    let waiter_cancel = CancelToken::new();
    let waiter_trigger = waiter_cancel.clone();
    let waiter_entered = Arc::new(Notify::new());
    let waiter_entered_inner = Arc::clone(&waiter_entered);
    let reg_waiter = Arc::clone(&registry);
    let waiter_task = tokio::spawn(async move {
        waiter_entered_inner.notify_one();
        reg_waiter
            .acquire_leases(Some(&scope), &["exclusive".to_owned()], &waiter_cancel)
            .await
    });

    waiter_entered.notified().await;
    tokio::task::yield_now().await;
    assert!(!waiter_task.is_finished());
    waiter_trigger.cancel();
    assert!(matches!(waiter_task.await?, Err(KernelError::Cancelled)));

    release_holder.notify_one();
    assert_eq!(holder_task.await?, Ok(()));
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}

#[tokio::test]
async fn concurrent_invocations_do_not_bypass_or_premature_unlock() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let release_first = Arc::new(Notify::new());
    let first_acquired = Arc::new(Notify::new());

    let registry_first = Arc::clone(&registry);
    let first_release = Arc::clone(&release_first);
    let first_entered = Arc::clone(&first_acquired);
    let t1 = tokio::spawn(async move {
        let _lease = registry_first
            .acquire_leases(None, &["repo:/srv/app".to_owned()], &CancelToken::new())
            .await?;
        first_entered.notify_one();
        first_release.notified().await;
        Ok::<(), KernelError>(())
    });
    first_acquired.notified().await;

    let t2_entered = Arc::new(Notify::new());
    let t2_entered_inner = Arc::clone(&t2_entered);
    let reg_2 = Arc::clone(&registry);
    let t2 = tokio::spawn(async move {
        t2_entered_inner.notify_one();
        let _lease = reg_2
            .acquire_leases(None, &["repo:/srv/app".to_owned()], &CancelToken::new())
            .await?;
        Ok::<(), KernelError>(())
    });

    t2_entered.notified().await;
    tokio::task::yield_now().await;
    assert!(!t2.is_finished());

    release_first.notify_one();
    assert_eq!(t1.await?, Ok(()));
    assert_eq!(t2.await?, Ok(()));
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}

#[tokio::test]
async fn lease_manager_trims_whitespace_in_lock_keys_before_dedup_and_contention() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let first = registry
        .acquire_leases(None, &["  desktop  ".to_owned()], &CancelToken::new())
        .await?;
    assert_eq!(registry.active_lease_count(), 1);

    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    let waiter_entered = Arc::new(Notify::new());
    let waiter_entered_inner = Arc::clone(&waiter_entered);
    let reg_waiter = Arc::clone(&registry);
    let waiter = tokio::spawn(async move {
        waiter_entered_inner.notify_one();
        reg_waiter
            .acquire_leases(None, &["desktop".to_owned()], &cancel)
            .await
    });

    waiter_entered.notified().await;
    tokio::task::yield_now().await;
    assert!(!waiter.is_finished());
    trigger.cancel();
    assert!(matches!(waiter.await?, Err(KernelError::Cancelled)));

    drop(first);
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}
