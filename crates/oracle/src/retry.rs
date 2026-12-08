// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure earliest-eligible candidate scheduler unifying pre-first-delta transient backoff retries
//! and instant multi-target failover inside [`crate::OracleRouter`].

use std::time::{Duration, Instant};

use kernel::{KernelError, OracleErrorKind};
use proto::oracle::RetryPolicy;

/// Next scheduling action produced by [`CandidateSchedule::next_dispatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextDispatch {
    /// Candidate `idx` is immediately eligible for dispatch at `now`.
    Ready(usize),
    /// All remaining candidates are cooling down; sleep until `wake_at` then dispatch `idx`.
    SleepUntil {
        /// Index of the earliest-waking candidate.
        idx: usize,
        /// Monotonic wake timestamp.
        wake_at: Instant,
    },
    /// Every candidate has exhausted its retry budget or been disqualified by an oversized `Retry-After`.
    Exhausted,
}

#[derive(Debug, Clone, Copy)]
struct CandidateSlot {
    attempts: u32,
    eligible_at: Option<Instant>,
}

/// Deterministic scheduler tracking attempt counts and cooldown deadlines across route candidates.
///
/// Always prefers the lowest-index ready candidate so multi-target routes fail over in `0ms` while
/// single-target routes (or fully cooling routes) wait cleanly with Full-Jitter exponential backoff.
#[derive(Debug, Clone)]
pub struct CandidateSchedule {
    policy: RetryPolicy,
    slots: Vec<CandidateSlot>,
}

impl CandidateSchedule {
    /// Initializes a fresh schedule for `candidate_count` targets, all immediately eligible at `now`.
    #[must_use]
    pub fn new(candidate_count: usize, policy: RetryPolicy, now: Instant) -> Self {
        Self {
            policy,
            slots: vec![
                CandidateSlot {
                    attempts: 0,
                    eligible_at: Some(now),
                };
                candidate_count
            ],
        }
    }

    /// Selects the next candidate to invoke (or cooldown wake deadline) at monotonic timestamp `now`.
    #[must_use]
    pub fn next_dispatch(&self, now: Instant) -> NextDispatch {
        let mut earliest: Option<(usize, Instant)> = None;
        for (idx, slot) in self.slots.iter().enumerate() {
            let Some(ready_at) = slot.eligible_at else {
                continue;
            };
            if ready_at <= now {
                return NextDispatch::Ready(idx);
            }
            match earliest {
                Some((_, best_at)) if ready_at >= best_at => {}
                _ => earliest = Some((idx, ready_at)),
            }
        }
        match earliest {
            Some((idx, wake_at)) => NextDispatch::SleepUntil { idx, wake_at },
            None => NextDispatch::Exhausted,
        }
    }

    /// Returns `true` when at least one candidate is immediately ready at `now`.
    #[inline]
    #[must_use]
    pub fn has_ready_candidate(&self, now: Instant) -> bool {
        matches!(self.next_dispatch(now), NextDispatch::Ready(_))
    }

    /// Returns the number of completed attempts recorded for candidate `idx`.
    #[inline]
    #[must_use]
    pub fn attempts_for(&self, idx: usize) -> u32 {
        self.slots.get(idx).map_or(0, |slot| slot.attempts)
    }

    /// Records a pre-first-delta transient failure for candidate `idx`, updating its attempt counter
    /// and cooldown deadline.
    ///
    /// Returns `Some(cooldown)` when candidate `idx` remains eligible for a future retry, or `None`
    /// when candidate `idx` has exhausted `max_retries_per_target` or exceeded `max_retry_after_ms`.
    pub fn record_transient_failure(
        &mut self,
        idx: usize,
        err: &KernelError,
        now: Instant,
        jitter_unit: f64,
    ) -> Option<Duration> {
        let slot = self.slots.get_mut(idx)?;
        let retry_attempt = slot.attempts;
        slot.attempts = slot.attempts.saturating_add(1);

        let retry_after_ms = match err {
            KernelError::Oracle {
                kind: OracleErrorKind::RateLimited { retry_after_ms },
                ..
            } => *retry_after_ms,
            _ => None,
        };

        let delay_ms = self
            .policy
            .compute_delay_ms(retry_attempt, retry_after_ms, jitter_unit);
        if let Some(ms) = delay_ms {
            let cooldown = Duration::from_millis(ms);
            slot.eligible_at = Some(now + cooldown);
            Some(cooldown)
        } else {
            slot.eligible_at = None;
            None
        }
    }
}
