// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic unit tests for `oracle::retry::CandidateSchedule`.

use std::time::{Duration, Instant};

use kernel::{KernelError, OracleErrorKind};
use oracle::RetryPolicy;
use oracle::retry::{CandidateSchedule, NextDispatch};

#[test]
fn single_target_progresses_through_full_jitter_backoff_and_exhausts() {
    let policy = RetryPolicy {
        max_retries_per_target: 2,
        initial_delay_ms: 500,
        max_delay_ms: 5_000,
        max_retry_after_ms: 10_000,
    };
    let t0 = Instant::now();
    let mut schedule = CandidateSchedule::new(1, policy, t0);

    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Ready(0));

    let unavailable = KernelError::oracle(OracleErrorKind::Unavailable, "503");
    let wait1 = schedule.record_transient_failure(0, &unavailable, t0, 1.0);
    assert_eq!(wait1, Some(Duration::from_millis(500)));
    assert_eq!(schedule.attempts_for(0), 1);
    assert_eq!(
        schedule.next_dispatch(t0),
        NextDispatch::SleepUntil {
            idx: 0,
            wake_at: t0 + Duration::from_millis(500),
        }
    );

    let t1 = t0 + Duration::from_millis(500);
    assert_eq!(schedule.next_dispatch(t1), NextDispatch::Ready(0));
    let rate_limited = KernelError::oracle(
        OracleErrorKind::RateLimited {
            retry_after_ms: Some(2_000),
        },
        "429",
    );
    let wait2 = schedule.record_transient_failure(0, &rate_limited, t1, 0.5);
    assert_eq!(wait2, Some(Duration::from_millis(2_000)));
    assert_eq!(schedule.attempts_for(0), 2);

    let t2 = t1 + Duration::from_millis(2_000);
    assert_eq!(schedule.next_dispatch(t2), NextDispatch::Ready(0));
    let wait3 = schedule.record_transient_failure(0, &unavailable, t2, 0.5);
    assert_eq!(wait3, None);
    assert_eq!(schedule.attempts_for(0), 3);
    assert_eq!(schedule.next_dispatch(t2), NextDispatch::Exhausted);
}

#[test]
fn multi_target_fails_over_immediately_and_wakes_earliest_cooling_candidate() {
    let policy = RetryPolicy {
        max_retries_per_target: 2,
        initial_delay_ms: 400,
        max_delay_ms: 5_000,
        max_retry_after_ms: 10_000,
    };
    let t0 = Instant::now();
    let mut schedule = CandidateSchedule::new(2, policy, t0);

    // Primary hits 429 with 3s cooldown -> backup (idx 1) is ready at 0ms!
    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Ready(0));
    let rl_3s = KernelError::oracle(
        OracleErrorKind::RateLimited {
            retry_after_ms: Some(3_000),
        },
        "429",
    );
    schedule.record_transient_failure(0, &rl_3s, t0, 0.5);
    assert!(schedule.has_ready_candidate(t0));
    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Ready(1));

    // Backup hits 503 with 400ms cooldown -> earliest wake is backup at t0 + 400ms.
    let err_503 = KernelError::oracle(OracleErrorKind::Unavailable, "503");
    schedule.record_transient_failure(1, &err_503, t0, 1.0);
    assert!(!schedule.has_ready_candidate(t0));
    assert_eq!(
        schedule.next_dispatch(t0),
        NextDispatch::SleepUntil {
            idx: 1,
            wake_at: t0 + Duration::from_millis(400),
        }
    );
}

#[test]
fn oversized_retry_after_disqualifies_target_without_blocking_backup_or_caller() {
    let policy = RetryPolicy {
        max_retries_per_target: 2,
        initial_delay_ms: 500,
        max_delay_ms: 5_000,
        max_retry_after_ms: 10_000,
    };
    let t0 = Instant::now();
    let mut schedule = CandidateSchedule::new(2, policy, t0);

    let rl_huge = KernelError::oracle(
        OracleErrorKind::RateLimited {
            retry_after_ms: Some(60_000),
        },
        "quota exhausted for 60s",
    );
    // Primary disqualified immediately; backup still runs immediately.
    assert_eq!(
        schedule.record_transient_failure(0, &rl_huge, t0, 0.5),
        None
    );
    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Ready(1));

    // If backup also receives oversized Retry-After -> exhausted immediately with zero sleep.
    assert_eq!(
        schedule.record_transient_failure(1, &rl_huge, t0, 0.5),
        None
    );
    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Exhausted);
}

#[test]
fn disabled_policy_performs_single_pass_failover_with_zero_retries() {
    let t0 = Instant::now();
    let mut schedule = CandidateSchedule::new(2, RetryPolicy::disabled(), t0);
    let err = KernelError::oracle(OracleErrorKind::Unavailable, "503");

    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Ready(0));
    assert_eq!(schedule.record_transient_failure(0, &err, t0, 0.5), None);
    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Ready(1));
    assert_eq!(schedule.record_transient_failure(1, &err, t0, 0.5), None);
    assert_eq!(schedule.next_dispatch(t0), NextDispatch::Exhausted);
}
