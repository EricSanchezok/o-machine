// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded 4-level priority `InterruptQueue` with active-turn preemption, same-source coalescing,
//! same-source `JobFinished` piggybacking, and cancelled-input tracking.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use proto::SourceId;
use proto::event::Event;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::telemetry::RuntimeMetrics;
use crate::worker::{Job, JobOutcome};

const DEFAULT_MAX_QUEUE_DEPTH: usize = 1024;
const MAX_CANCELLED_INPUT_RING: usize = 512;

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
#[derive(Debug, Clone, PartialEq)]
pub struct Interrupt {
    /// Scheduling priority.
    pub priority: Priority,
    /// Wakeup payload.
    pub kind: InterruptKind,
}

/// Discriminated wakeup cause.
#[derive(Debug, Clone, PartialEq)]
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

struct QueueBuckets {
    urgent: VecDeque<Interrupt>,
    high: VecDeque<Interrupt>,
    normal: VecDeque<Interrupt>,
    low: VecDeque<Interrupt>,
    active_turn: Option<ActiveTurn>,
    cancelled_ring: VecDeque<u64>,
    cancelled_set: BTreeSet<u64>,
    cancelled_snapshot: Arc<[u64]>,
}

impl Default for QueueBuckets {
    fn default() -> Self {
        Self {
            urgent: VecDeque::new(),
            high: VecDeque::new(),
            normal: VecDeque::new(),
            low: VecDeque::new(),
            active_turn: None,
            cancelled_ring: VecDeque::new(),
            cancelled_set: BTreeSet::new(),
            cancelled_snapshot: Arc::from([]),
        }
    }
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

    fn record_cancelled_ids(&mut self, ids: &[u64]) {
        let mut changed = false;
        for &id in ids {
            if self.cancelled_set.insert(id) {
                self.cancelled_ring.push_back(id);
                changed = true;
                while self.cancelled_ring.len() > MAX_CANCELLED_INPUT_RING {
                    if let Some(evicted) = self.cancelled_ring.pop_front() {
                        self.cancelled_set.remove(&evicted);
                    }
                }
            }
        }
        if changed {
            let sorted: Vec<u64> = self.cancelled_set.iter().copied().collect();
            self.cancelled_snapshot = Arc::from(sorted);
        }
    }

    fn purge_source_inputs(&mut self, target: &SourceId) -> usize {
        let mut purged_ids = Vec::new();
        for bucket in [
            &mut self.urgent,
            &mut self.high,
            &mut self.normal,
            &mut self.low,
        ] {
            bucket.retain(|item| match &item.kind {
                InterruptKind::Input(ev) if ev.source.as_ref().map(|s| &s.id) == Some(target) => {
                    purged_ids.push(ev.id);
                    false
                }
                _ => true,
            });
        }
        if !purged_ids.is_empty() {
            self.record_cancelled_ids(&purged_ids);
        }
        purged_ids.len()
    }

    fn drain_matching_job_completions(&mut self, src_id: &SourceId, out: &mut Vec<Interrupt>) {
        for bucket in [
            &mut self.urgent,
            &mut self.high,
            &mut self.normal,
            &mut self.low,
        ] {
            let mut idx = 0;
            while idx < bucket.len() {
                let matches_source = matches!(
                    &bucket[idx].kind,
                    InterruptKind::JobFinished { job, .. }
                        if job.source.as_ref().is_none_or(|s| &s.id == src_id)
                );
                if matches_source {
                    if let Some(item) = bucket.remove(idx) {
                        out.push(item);
                    }
                } else {
                    idx += 1;
                }
            }
        }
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
    max_depth: usize,
    next_turn_seq: std::sync::atomic::AtomicU64,
}

/// Concurrent four-level priority queue driving the Foreground main loop.
///
/// Coalesces consecutive queued `Input`s from the same `SourceId` (and piggybacks ready
/// `JobFinished` notifications for that `SourceId`) while isolating distinct `SourceId`s into
/// separate turns so `ServerFrame::Stream` always has a single target.
#[derive(Clone)]
pub struct InterruptQueue {
    inner: Arc<InterruptQueueInner>,
}

impl std::fmt::Debug for InterruptQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterruptQueue")
            .field("queued", &self.len())
            .field("max_depth", &self.inner.max_depth)
            .finish_non_exhaustive()
    }
}

impl Default for InterruptQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl InterruptQueue {
    /// Creates an empty [`InterruptQueue`] with default capacity (`1024`) and standalone metrics.
    pub fn new() -> Self {
        Self::with_capacity_and_metrics(DEFAULT_MAX_QUEUE_DEPTH, Arc::new(RuntimeMetrics::new()))
    }

    /// Creates an empty [`InterruptQueue`] reporting queue depth and preemptions into `metrics`.
    pub fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self::with_capacity_and_metrics(DEFAULT_MAX_QUEUE_DEPTH, metrics)
    }

    /// Creates an empty [`InterruptQueue`] bounded at `max_depth` for external input backpressure.
    pub fn with_capacity_and_metrics(max_depth: usize, metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            inner: Arc::new(InterruptQueueInner {
                buckets: Mutex::new(QueueBuckets::default()),
                notify: Notify::new(),
                metrics,
                max_depth: max_depth.max(1),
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

    /// Maximum queued external interrupts before [`Gateway::submit_trigger`](super::Gateway::submit_trigger) applies backpressure.
    pub fn max_depth(&self) -> usize {
        self.inner.max_depth
    }

    /// Returns `true` when queued interrupts have reached or exceeded [`InterruptQueue::max_depth`].
    pub fn is_saturated(&self) -> bool {
        self.len() >= self.inner.max_depth
    }

    /// Returns a sorted `O(1)` snapshot of recent main-timeline `User` event IDs that were
    /// explicitly cancelled before producing any assistant reply.
    pub fn cancelled_input_ids(&self) -> Arc<[u64]> {
        Arc::clone(
            &self
                .inner
                .buckets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancelled_snapshot,
        )
    }

    /// Marks `ids` as cancelled-before-output so future context projections skip ghost prompts.
    pub(crate) fn mark_inputs_cancelled(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        self.inner
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_cancelled_ids(ids);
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
    /// Foreground preemption token under the same lock.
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

            if shutdown.run_until_cancelled(&mut notified).await.is_none() {
                return Err(KernelError::ShuttingDown);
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

            if shutdown.run_until_cancelled(&mut notified).await.is_none() {
                return Err(KernelError::ShuttingDown);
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
            state.drain_matching_job_completions(&src_id, &mut batch);
        }
        Some(batch)
    }
}
