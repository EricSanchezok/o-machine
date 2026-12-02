// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thread-safe 4-level priority `InterruptQueue` with active-turn preemption and same-source coalescing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use proto::SourceId;
use proto::event::Event;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::telemetry::RuntimeMetrics;
use crate::worker::{Job, JobOutcome};

/// Four-tier scheduling priority (`Urgent` triggers active-turn preemption).
#[derive(Debug, Ord, PartialOrd, Eq, PartialEq, Clone, Copy, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    Normal,
    High,
    Urgent,
}

/// Wakeup signal delivered to the Foreground main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interrupt {
    /// Scheduling priority.
    pub priority: Priority,
    /// Wakeup payload.
    pub kind: InterruptKind,
}

/// Discriminated wakeup cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptKind {
    /// Newly persisted external or peripheral input event on `Timeline::Main`.
    Input(Event),
    /// Explicit cancellation scoped to a single authenticated `SourceId`.
    Cancel { source_id: SourceId },
    /// Asynchronous background job completion from `WorkerPool`.
    JobFinished { job: Job, outcome: JobOutcome },
}

impl Interrupt {
    /// Returns the associated external [`SourceId`], if any.
    pub fn source_id(&self) -> Option<&SourceId> {
        match &self.kind {
            InterruptKind::Input(ev) => ev.source.as_ref().map(|s| &s.id),
            InterruptKind::Cancel { source_id } => Some(source_id),
            InterruptKind::JobFinished { job, .. } => job.source.as_ref().map(|s| &s.id),
        }
    }
}

#[derive(Default)]
struct QueueBuckets {
    urgent: VecDeque<Interrupt>,
    high: VecDeque<Interrupt>,
    normal: VecDeque<Interrupt>,
    low: VecDeque<Interrupt>,
    active_turn: Option<ActiveTurn>,
}

struct ActiveTurn {
    turn_seq: u64,
    source_id: Option<SourceId>,
    cancel: CancelToken,
}

impl QueueBuckets {
    fn bucket_mut(&mut self, priority: Priority) -> &mut VecDeque<Interrupt> {
        match priority {
            Priority::Urgent => &mut self.urgent,
            Priority::High => &mut self.high,
            Priority::Normal => &mut self.normal,
            Priority::Low => &mut self.low,
        }
    }

    fn pop_highest(&mut self) -> Option<Interrupt> {
        self.urgent
            .pop_front()
            .or_else(|| self.high.pop_front())
            .or_else(|| self.normal.pop_front())
            .or_else(|| self.low.pop_front())
    }

    fn peek_highest(&self) -> Option<&Interrupt> {
        self.urgent
            .front()
            .or_else(|| self.high.front())
            .or_else(|| self.normal.front())
            .or_else(|| self.low.front())
    }

    fn purge_source_inputs(&mut self, target: &SourceId) -> usize {
        let mut removed = 0;
        for bucket in [
            &mut self.urgent,
            &mut self.high,
            &mut self.normal,
            &mut self.low,
        ] {
            let before = bucket.len();
            bucket.retain(|item| {
                !matches!(&item.kind, InterruptKind::Input(ev) if ev.source.as_ref().map(|s| &s.id) == Some(target))
            });
            removed += before - bucket.len();
        }
        removed
    }

    fn total_len(&self) -> usize {
        self.urgent.len() + self.high.len() + self.normal.len() + self.low.len()
    }
}

/// RAII guard unregistering the active Foreground turn when the turn completes.
pub(crate) struct ActiveTurnGuard {
    queue: Arc<InterruptQueueInner>,
    turn_seq: u64,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.queue.buckets.lock()
            && state
                .active_turn
                .as_ref()
                .is_some_and(|t| t.turn_seq == self.turn_seq)
        {
            state.active_turn = None;
        }
    }
}

struct InterruptQueueInner {
    buckets: Mutex<QueueBuckets>,
    notify: Notify,
    metrics: Arc<RuntimeMetrics>,
    next_turn_seq: std::sync::atomic::AtomicU64,
}

/// Concurrent four-level priority queue driving the Foreground main loop.
///
/// Coalesces consecutive queued `Input`s from the same `SourceId` while isolating distinct
/// `SourceId`s into separate turns so `ServerFrame::Stream` always has a single target.
#[derive(Clone)]
pub struct InterruptQueue {
    inner: Arc<InterruptQueueInner>,
}

impl std::fmt::Debug for InterruptQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterruptQueue")
            .field("queued", &self.len())
            .finish_non_exhaustive()
    }
}

impl Default for InterruptQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl InterruptQueue {
    /// Creates an empty [`InterruptQueue`] with standalone metrics.
    pub fn new() -> Self {
        Self::with_metrics(Arc::new(RuntimeMetrics::new()))
    }

    /// Creates an empty [`InterruptQueue`] reporting queue depth and preemptions into `metrics`.
    pub fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            inner: Arc::new(InterruptQueueInner {
                buckets: Mutex::new(QueueBuckets::default()),
                notify: Notify::new(),
                metrics,
                next_turn_seq: std::sync::atomic::AtomicU64::new(1),
            }),
        }
    }

    /// Returns the total number of queued interrupts across all priority tiers.
    pub fn len(&self) -> usize {
        self.inner
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total_len()
    }

    /// Returns `true` when all priority buckets are empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Registers the active Foreground turn so `Urgent` arrivals or matching `Cancel` signals
    /// can preempt its `CancelToken` immediately.
    #[cfg(test)]
    pub(crate) fn register_active_turn(
        &self,
        source_id: Option<SourceId>,
        cancel: CancelToken,
    ) -> ActiveTurnGuard {
        let seq = self
            .inner
            .next_turn_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut state = self
                .inner
                .buckets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.active_turn = Some(ActiveTurn {
                turn_seq: seq,
                source_id,
                cancel,
            });
        }
        ActiveTurnGuard {
            queue: Arc::clone(&self.inner),
            turn_seq: seq,
        }
    }

    /// Enqueues an [`Interrupt`], triggering immediate active-turn preemption when required.
    pub fn push(&self, interrupt: Interrupt) {
        let mut cancel_to_fire: Option<CancelToken> = None;
        let mut should_notify = false;

        {
            let mut state = self
                .inner
                .buckets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            match &interrupt.kind {
                InterruptKind::Cancel { source_id } => {
                    if let Some(active) = &state.active_turn
                        && active.source_id.as_ref() == Some(source_id)
                        && !active.cancel.is_cancelled()
                    {
                        cancel_to_fire = Some(active.cancel.clone());
                    }
                    state.purge_source_inputs(source_id);
                }
                InterruptKind::Input(_) | InterruptKind::JobFinished { .. } => {
                    if interrupt.priority == Priority::Urgent
                        && let Some(active) = &state.active_turn
                        && !active.cancel.is_cancelled()
                    {
                        cancel_to_fire = Some(active.cancel.clone());
                    }
                    state.bucket_mut(interrupt.priority).push_back(interrupt);
                    should_notify = true;
                }
            }
            self.inner.metrics.set_queued_interrupts(state.total_len());
        }

        if let Some(token) = cancel_to_fire {
            self.inner.metrics.inc_preempted_turns();
            token.cancel();
        }
        if should_notify {
            self.inner.notify.notify_one();
        }
    }

    /// Atomically pops the highest-priority coalesced interrupt batch and activates its
    /// Foreground preemption token under the same lock, eliminating any race window between
    /// dequeueing a batch and registering active-turn cancellation.
    pub(crate) async fn begin_turn(
        &self,
        shutdown: &CancelToken,
    ) -> Result<(Vec<Interrupt>, CancelToken, ActiveTurnGuard)> {
        loop {
            if shutdown.is_cancelled() {
                return Err(KernelError::ShuttingDown);
            }

            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut state = self
                    .inner
                    .buckets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                if let Some(batch) = Self::pop_coalesced_locked(&mut state) {
                    let turn_source_id = batch
                        .iter()
                        .rev()
                        .find_map(|item| item.source_id().cloned());
                    let turn_cancel = shutdown.child();
                    let seq = self
                        .inner
                        .next_turn_seq
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    state.active_turn = Some(ActiveTurn {
                        turn_seq: seq,
                        source_id: turn_source_id,
                        cancel: turn_cancel.clone(),
                    });
                    self.inner.metrics.set_queued_interrupts(state.total_len());
                    let guard = ActiveTurnGuard {
                        queue: Arc::clone(&self.inner),
                        turn_seq: seq,
                    };
                    return Ok((batch, turn_cancel, guard));
                }
            }

            tokio::select! {
                biased;
                () = shutdown.cancelled() => return Err(KernelError::ShuttingDown),
                () = &mut notified => {}
            }
        }
    }

    /// Waits for and pops the highest-priority interrupt batch, coalescing immediately adjacent
    /// `Input` events from the exact same `SourceId` while keeping other `SourceId`s separate.
    pub async fn pop_batch(&self, shutdown: &CancelToken) -> Result<Vec<Interrupt>> {
        loop {
            if shutdown.is_cancelled() {
                return Err(KernelError::ShuttingDown);
            }

            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut state = self
                    .inner
                    .buckets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                if let Some(batch) = Self::pop_coalesced_locked(&mut state) {
                    self.inner.metrics.set_queued_interrupts(state.total_len());
                    return Ok(batch);
                }
            }

            tokio::select! {
                biased;
                () = shutdown.cancelled() => return Err(KernelError::ShuttingDown),
                () = &mut notified => {}
            }
        }
    }

    fn pop_coalesced_locked(state: &mut QueueBuckets) -> Option<Vec<Interrupt>> {
        let first = state.pop_highest()?;
        let target_source = match &first.kind {
            InterruptKind::Input(ev) => ev.source.as_ref().map(|s| s.id.clone()),
            _ => None,
        };

        let mut batch = vec![first];
        if let Some(src_id) = target_source {
            while let Some(next) = state.peek_highest() {
                let same_source_input = matches!(
                    &next.kind,
                    InterruptKind::Input(ev)
                        if ev.source.as_ref().map(|s| &s.id) == Some(&src_id)
                );
                if same_source_input {
                    if let Some(popped) = state.pop_highest() {
                        batch.push(popped);
                    }
                } else {
                    break;
                }
            }
        }
        Some(batch)
    }
}

#[cfg(test)]
mod tests {
    use proto::SourceId;
    use proto::event::{Event, EventKind, Part, Source};

    use super::{Interrupt, InterruptKind, InterruptQueue, Priority};
    use crate::cancel::CancelToken;

    fn sample_input(id: u64, src_id: &str, text: &str) -> Event {
        let Ok(sid) = SourceId::new(src_id) else {
            panic!("valid id");
        };
        Event {
            id,
            job_id: None,
            source: Some(Source::new(sid, "cli")),
            kind: EventKind::User {
                parts: vec![Part::text(text)],
            },
            interrupted: false,
            created_at: 0,
        }
    }

    #[tokio::test]
    async fn coalesces_same_source_and_isolates_distinct_sources() {
        let q = InterruptQueue::new();
        let shutdown = CancelToken::new();

        q.push(Interrupt {
            priority: Priority::Urgent,
            kind: InterruptKind::Input(sample_input(1, "cli:a", "hello")),
        });
        q.push(Interrupt {
            priority: Priority::Urgent,
            kind: InterruptKind::Input(sample_input(2, "cli:a", "world")),
        });
        q.push(Interrupt {
            priority: Priority::Urgent,
            kind: InterruptKind::Input(sample_input(3, "feishu:b", "other")),
        });

        let Ok(batch_1) = q.pop_batch(&shutdown).await else {
            panic!("batch 1");
        };
        assert_eq!(batch_1.len(), 2);

        let Ok(batch_2) = q.pop_batch(&shutdown).await else {
            panic!("batch 2");
        };
        assert_eq!(batch_2.len(), 1);
        assert_eq!(
            batch_2[0].source_id().map(SourceId::as_str),
            Some("feishu:b")
        );
    }

    #[tokio::test]
    async fn scoped_cancel_only_cancels_matching_source() {
        let q = InterruptQueue::new();
        let Ok(feishu) = SourceId::new("feishu:work") else {
            panic!("valid id");
        };
        let Ok(cli) = SourceId::new("cli:mac") else {
            panic!("valid id");
        };

        let active_cancel = CancelToken::new();
        let _guard = q.register_active_turn(Some(feishu.clone()), active_cancel.clone());

        // Cancel from unrelated `cli:mac` must NOT cancel `feishu:work`'s active turn.
        q.push(Interrupt {
            priority: Priority::Urgent,
            kind: InterruptKind::Cancel { source_id: cli },
        });
        assert!(!active_cancel.is_cancelled());

        // Cancel from `feishu:work` preempts immediately.
        q.push(Interrupt {
            priority: Priority::Urgent,
            kind: InterruptKind::Cancel { source_id: feishu },
        });
        assert!(active_cancel.is_cancelled());
    }
}
