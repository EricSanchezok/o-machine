// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified four-tier `PriorityInbox` shared identically by Foreground and every specialist `Bot`.
//!
//! Enforces one unified priority interruption ladder across two cancellation scopes:
//! - `AbortTurn` (`DataClientFrame::Cancel`, `stop`, `close`, `shutdown`): cancels `turn_abort` to
//!   hard-abort `run_turn` (and hard-cancel `Cancel` and `Detach` capabilities).
//! - `PreemptStep` (`Priority::Urgent` or coalescing `force_preempt`): cancels both `step_cancel`
//!   (preempting LLM generation and hard-cancelling `Cancel` capabilities) and `step_detach`
//!   (cooperatively detaching `InterruptPolicy::Detach` capabilities).
//! - `DetachStep` (`Priority::High`): cancels only `step_detach` so `InterruptPolicy::Detach`
//!   capabilities hand off background work immediately without disturbing LLM inference or
//!   `Cancel`/`Atomic` capabilities.
//! - `Priority::Normal` / `Priority::Low`: strictly non-interrupting FIFO queueing.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use proto::SourceId;
use proto::event::{Part, Priority, Source};
use tokio::sync::Notify;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::telemetry::RuntimeMetrics;

/// Typed message envelope delivered into a [`PriorityInbox`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    /// Originating channel or actor metadata (`None` when omitted).
    pub source: Option<Source>,
    /// `EventKind::User` payload parts (always carrying `[source: ...]` or `[from: ...]` attribution).
    pub parts: Vec<Part>,
    /// Scheduling priority (`Urgent > High > Normal > Low`).
    pub priority: Priority,
    /// Optional `Timeline::Channel` event ID used to advance Foreground's crash-recovery ingestion cursor.
    pub channel_event_id: Option<u64>,
    /// Optional client idempotency key deduplicated per `(bot_id, idempotency_key)` on `Timeline::Bot`.
    pub idempotency_key: Option<String>,
    /// Peer-to-peer Bot `talk` relay hop count (`0` from Foreground/human/kernel).
    pub hop: u8,
}

struct ActiveStep {
    seq: u64,
    cancel: CancelToken,
    detach: CancelToken,
}

/// Per-step cancellation and cooperative detach handles returned by [`PriorityInbox::begin_step`].
pub(crate) struct StepSignals {
    /// Fired strictly on `turn_abort` (hard-cancels `Cancel` and `Detach` tools).
    pub(crate) hard_cancel: CancelToken,
    /// Fired on `turn_abort`, `Priority::Urgent`, or `force_preempt` (preempts LLM & `Cancel` tools).
    pub(crate) cancel: CancelToken,
    /// Fired on `Priority::Urgent`, `Priority::High`, or `force_preempt` (cooperatively detaches
    /// `InterruptPolicy::Detach` tools without cancelling `turn_abort` or LLM inference).
    pub(crate) detach: CancelToken,
}

#[derive(Default)]
struct InboxState {
    urgent: VecDeque<Envelope>,
    high: VecDeque<Envelope>,
    normal: VecDeque<Envelope>,
    low: VecDeque<Envelope>,
    active_step: Option<ActiveStep>,
}

impl InboxState {
    fn bucket_mut(&mut self, priority: Priority) -> &mut VecDeque<Envelope> {
        match priority {
            Priority::Urgent => &mut self.urgent,
            Priority::High => &mut self.high,
            Priority::Normal => &mut self.normal,
            Priority::Low => &mut self.low,
        }
    }

    fn total_len(&self) -> usize {
        self.urgent.len() + self.high.len() + self.normal.len() + self.low.len()
    }

    fn drain_all_ordered(&mut self) -> Vec<Envelope> {
        let total = self.total_len();
        if total == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(total);
        out.extend(self.urgent.drain(..));
        out.extend(self.high.drain(..));
        out.extend(self.normal.drain(..));
        out.extend(self.low.drain(..));
        out
    }

    fn purge_source(&mut self, target: &SourceId) -> usize {
        let before = self.total_len();
        for bucket in [
            &mut self.urgent,
            &mut self.high,
            &mut self.normal,
            &mut self.low,
        ] {
            bucket.retain(|env| env.source.as_ref().map(|s| &s.id) != Some(target));
        }
        before - self.total_len()
    }
}

/// RAII guard unregistering an active step's `CancelToken` from [`PriorityInbox`] on drop.
pub(crate) struct StepGuard {
    inner: Arc<InboxInner>,
    seq: u64,
}

impl Drop for StepGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock()
            && state
                .active_step
                .as_ref()
                .is_some_and(|s| s.seq == self.seq)
        {
            state.active_step = None;
        }
    }
}

struct InboxInner {
    state: Mutex<InboxState>,
    notify: Notify,
    max_depth: usize,
    metrics: Option<Arc<RuntimeMetrics>>,
    track_depth: bool,
    next_step_seq: AtomicU64,
}

/// Concurrent four-level priority mailbox driving `run_turn` on both Foreground and Bots.
#[derive(Clone)]
pub struct PriorityInbox {
    inner: Arc<InboxInner>,
}

impl std::fmt::Debug for PriorityInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PriorityInbox")
            .field("queued", &self.len())
            .field("max_depth", &self.inner.max_depth)
            .finish_non_exhaustive()
    }
}

impl PriorityInbox {
    /// Creates a bounded [`PriorityInbox`] without global Foreground queue-gauge reporting.
    #[must_use]
    pub fn new(max_depth: usize) -> Self {
        Self::with_optional_metrics(max_depth, None, false)
    }

    /// Creates a bounded [`PriorityInbox`] reporting queue depth and preemptions into `metrics`.
    #[must_use]
    pub(crate) fn with_metrics(max_depth: usize, metrics: Arc<RuntimeMetrics>) -> Self {
        Self::with_optional_metrics(max_depth, Some(metrics), true)
    }

    /// Creates a bounded per-trajectory [`PriorityInbox`] reporting step preemptions into `metrics`
    /// without overwriting the global `foreground_inbox_depth` gauge.
    #[must_use]
    pub(crate) fn with_preempt_metrics(max_depth: usize, metrics: Arc<RuntimeMetrics>) -> Self {
        Self::with_optional_metrics(max_depth, Some(metrics), false)
    }

    fn with_optional_metrics(
        max_depth: usize,
        metrics: Option<Arc<RuntimeMetrics>>,
        track_depth: bool,
    ) -> Self {
        Self {
            inner: Arc::new(InboxInner {
                state: Mutex::new(InboxState::default()),
                notify: Notify::new(),
                max_depth: max_depth.max(1),
                metrics,
                track_depth,
                next_step_seq: AtomicU64::new(1),
            }),
        }
    }

    /// Returns the total number of queued [`Envelope`]s across all priority buckets.
    pub fn len(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total_len()
    }

    /// Returns `true` when all four priority buckets are empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Maximum queued messages before non-`Urgent` deliveries apply backpressure.
    pub fn max_depth(&self) -> usize {
        self.inner.max_depth
    }

    /// Returns `true` when queued messages have reached or exceeded [`PriorityInbox::max_depth`].
    pub fn is_saturated(&self) -> bool {
        self.len() >= self.inner.max_depth
    }

    /// Delivers `envelope` into its priority bucket (`Urgent` immediately fires active `step_cancel`).
    pub fn deliver(&self, envelope: Envelope) -> Result<()> {
        self.deliver_with_preempt(envelope, false)
    }

    /// Delivers `envelope` into its priority bucket and triggers step signals per the four-tier
    /// priority ladder (`Urgent` / `force_preempt` -> `cancel` + `detach`; `High` -> `detach` only;
    /// `Normal` / `Low` -> non-interrupting queue).
    pub(crate) fn deliver_with_preempt(
        &self,
        envelope: Envelope,
        force_preempt: bool,
    ) -> Result<()> {
        let mut step_to_preempt: Option<CancelToken> = None;
        let mut step_to_detach: Option<CancelToken> = None;

        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            let urgent_cap = self.inner.max_depth.saturating_mul(2).max(64);
            if envelope.priority == Priority::Urgent {
                if state.urgent.len() >= urgent_cap {
                    return Err(KernelError::InboxSaturated {
                        max_depth: urgent_cap,
                    });
                }
            } else if state.total_len() >= self.inner.max_depth {
                return Err(KernelError::InboxSaturated {
                    max_depth: self.inner.max_depth,
                });
            }

            if let Some(active) = &state.active_step {
                if envelope.priority == Priority::Urgent || force_preempt {
                    if !active.cancel.is_cancelled() {
                        step_to_preempt = Some(active.cancel.clone());
                    }
                    if !active.detach.is_cancelled() {
                        step_to_detach = Some(active.detach.clone());
                    }
                } else if envelope.priority == Priority::High && !active.detach.is_cancelled() {
                    step_to_detach = Some(active.detach.clone());
                }
            }

            state.bucket_mut(envelope.priority).push_back(envelope);
            if self.inner.track_depth
                && let Some(metrics) = &self.inner.metrics
            {
                metrics.set_foreground_inbox_depth(state.total_len());
            }
        }

        if let Some(token) = step_to_preempt {
            if let Some(metrics) = &self.inner.metrics {
                metrics.inc_preempted_steps();
            }
            token.cancel();
        }
        if let Some(token) = step_to_detach {
            token.cancel();
        }
        self.inner.notify.notify_one();
        Ok(())
    }

    /// Purges queued envelopes from `source_id`, returning the count of removed items.
    pub fn purge_source(&self, source_id: &SourceId) -> usize {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = state.purge_source(source_id);
        if removed > 0
            && self.inner.track_depth
            && let Some(metrics) = &self.inner.metrics
        {
            metrics.set_foreground_inbox_depth(state.total_len());
        }
        removed
    }

    /// Atomically drains all ready [`Envelope`]s in strict `Urgent -> High -> Normal -> Low` order.
    pub fn drain_ready(&self) -> Vec<Envelope> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let batch = state.drain_all_ordered();
        if !batch.is_empty()
            && self.inner.track_depth
            && let Some(metrics) = &self.inner.metrics
        {
            metrics.set_foreground_inbox_depth(0);
        }
        batch
    }

    /// Sleeps until at least one [`Envelope`] is available (or `shutdown` cancels), then drains all ready items.
    pub async fn wait_and_drain(&self, shutdown: &CancelToken) -> Result<Vec<Envelope>> {
        loop {
            if shutdown.is_cancelled() {
                return Err(KernelError::ShuttingDown);
            }

            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let batch = self.drain_ready();
            if !batch.is_empty() {
                return Ok(batch);
            }

            if shutdown.run_until_cancelled(&mut notified).await.is_none() {
                return Err(KernelError::ShuttingDown);
            }
        }
    }

    /// Registers per-step cancellation (`step_cancel`, child of `turn_abort`) and cooperative detach
    /// (`step_detach`, fired on `Urgent` or `High`) tokens without races against queued envelopes.
    pub(crate) fn begin_step(&self, turn_abort: &CancelToken) -> (StepSignals, StepGuard) {
        let hard_cancel = turn_abort.child();
        let step_cancel = hard_cancel.child();
        let step_detach = CancelToken::new();
        let seq = self.inner.next_step_seq.fetch_add(1, Ordering::Relaxed);

        let mut preempt_immediately = false;
        let mut detach_immediately = false;
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.urgent.is_empty() {
                preempt_immediately = true;
                detach_immediately = true;
            } else if !state.high.is_empty() {
                detach_immediately = true;
            }
            state.active_step = Some(ActiveStep {
                seq,
                cancel: step_cancel.clone(),
                detach: step_detach.clone(),
            });
        }

        if preempt_immediately {
            if let Some(metrics) = &self.inner.metrics {
                metrics.inc_preempted_steps();
            }
            step_cancel.cancel();
        }
        if detach_immediately {
            step_detach.cancel();
        }

        (
            StepSignals {
                hard_cancel,
                cancel: step_cancel,
                detach: step_detach,
            },
            StepGuard {
                inner: Arc::clone(&self.inner),
                seq,
            },
        )
    }
}
