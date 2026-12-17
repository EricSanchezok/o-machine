// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Concurrent Foreground trajectory coordinator implementing Algorithm 1
//! (`OnArrive`, exclusive serialization lease `L` unified with `foreground_tape_lock`,
//! priority-ordered admission under concurrency cap, and unified `run`/`step` event loop).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use proto::event::{Event, Priority, Source, StreamFrame};
use proto::{ModelSlot, SourceId};
use serde_json::json;
use tokio::sync::{Notify, OwnedMutexGuard};
use tokio::task::JoinSet;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::foreground::commutativity::{ArrivalVerdict, CommutativityArbiter, TrajectoryFootprint};
use crate::foreground::compactor::ForegroundCompactor;
use crate::foreground::worker::{WorkerExit, run_trajectory_worker};
use crate::hook::HookRegistry;
use crate::oracle::{InferCaller, Oracle};
use crate::runtime::{Envelope, LiveConfig, PriorityInbox};
use crate::signal::SignalBus;
use crate::skill::SkillRegistry;
use crate::store::{BlobStore, EventStore, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry};

const MIN_TRAJECTORY_INBOX_CAPACITY: usize = 256;

/// RAII guard unregistering an active Foreground turn from [`ForegroundDataPlane`] on drop.
pub(crate) struct ForegroundTurnGuard {
    on_drop: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl ForegroundTurnGuard {
    pub(crate) fn new(on_drop: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(on_drop)),
        }
    }
}

impl Drop for ForegroundTurnGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.on_drop.take() {
            cleanup();
        }
    }
}

/// Narrow Data Plane port consumed by [`TrajectoryCoordinator`] so `foreground` stays strictly
/// acyclic below `gateway`.
pub(crate) trait ForegroundDataPlane: Send + Sync {
    /// Registers an active Foreground trajectory's abort token and triggering sources.
    fn register_foreground_turn(
        &self,
        turn_id: u64,
        turn_abort: CancelToken,
        trigger_sources: Vec<Option<SourceId>>,
    ) -> ForegroundTurnGuard;

    /// Appends newly coalesced triggering sources onto an already-registered active turn.
    fn add_foreground_turn_sources(&self, turn_id: u64, sources: &[Option<SourceId>]);

    /// Broadcasts one live `StreamFrame` to active Data sessions and `SignalBus`.
    fn broadcast_stream(&self, turn_id: u64, frame: &StreamFrame);

    /// Returns an `O(1)` snapshot of currently connected Data Plane channel sources.
    fn active_sources(&self) -> Arc<[Source]>;
}

/// Construction dependencies for [`TrajectoryCoordinator`].
pub(crate) struct TrajectoryCoordinatorInit {
    pub(crate) live_config: Arc<LiveConfig>,
    pub(crate) hooks: Arc<HookRegistry>,
    pub(crate) signals: Arc<SignalBus>,
    pub(crate) inbox: Arc<PriorityInbox>,
    pub(crate) tape_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) compactor: Arc<ForegroundCompactor>,
    pub(crate) data_plane: Arc<dyn ForegroundDataPlane>,
    pub(crate) bots: Arc<BotPool>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) infer: InferCaller,
    pub(crate) arbiter: CommutativityArbiter,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) shutdown: CancelToken,
}

/// Envelope stamped with a monotonic coordinator arrival sequence for deterministic merge ordering.
#[derive(Debug, Clone)]
pub(crate) struct TrackedEnvelope {
    pub(crate) arrival_seq: u64,
    pub(crate) envelope: Envelope,
}

/// Priority-ordered admission buffer holding arrivals deferred while at `max_concurrent_trajectories`.
#[derive(Default)]
struct DeferredQueue {
    urgent: VecDeque<TrackedEnvelope>,
    high: VecDeque<TrackedEnvelope>,
    normal: VecDeque<TrackedEnvelope>,
    low: VecDeque<TrackedEnvelope>,
}

impl DeferredQueue {
    fn push(&mut self, item: TrackedEnvelope) {
        match item.envelope.priority {
            Priority::Urgent => self.urgent.push_back(item),
            Priority::High => self.high.push_back(item),
            Priority::Normal => self.normal.push_back(item),
            Priority::Low => self.low.push_back(item),
        }
    }

    fn pop_highest(&mut self) -> Option<TrackedEnvelope> {
        self.urgent
            .pop_front()
            .or_else(|| self.high.pop_front())
            .or_else(|| self.normal.pop_front())
            .or_else(|| self.low.pop_front())
    }

    fn is_empty(&self) -> bool {
        self.urgent.is_empty()
            && self.high.is_empty()
            && self.normal.is_empty()
            && self.low.is_empty()
    }
}

struct LeaseWaiter {
    turn_id: u64,
    high_priority: bool,
}

#[derive(Default)]
struct CoordinatorState {
    active: BTreeMap<u64, Arc<ActiveTrajectory>>,
    lease_holder: Option<u64>,
    lease_waiters: VecDeque<LeaseWaiter>,
}

impl CoordinatorState {
    fn enqueue_waiter(&mut self, turn_id: u64, high_priority: bool) {
        if self.lease_waiters.iter().any(|w| w.turn_id == turn_id) {
            return;
        }
        if high_priority {
            let insert_at = self
                .lease_waiters
                .iter()
                .position(|w| !w.high_priority)
                .unwrap_or(self.lease_waiters.len());
            self.lease_waiters.insert(
                insert_at,
                LeaseWaiter {
                    turn_id,
                    high_priority: true,
                },
            );
        } else {
            self.lease_waiters.push_back(LeaseWaiter {
                turn_id,
                high_priority: false,
            });
        }
    }

    fn remove_waiter(&mut self, turn_id: u64) -> bool {
        let before = self.lease_waiters.len();
        self.lease_waiters.retain(|w| w.turn_id != turn_id);
        self.lease_waiters.len() != before
    }
}

/// Per-trajectory synchronization state shared between [`TrajectoryCoordinator`] and its worker.
pub(crate) struct ActiveTrajectory {
    pub(crate) turn_id: u64,
    pub(crate) inbox: Arc<PriorityInbox>,
    pub(crate) turn_abort: CancelToken,
    control: Mutex<TrajectoryControl>,
}

struct TrajectoryControl {
    envelopes: Vec<TrackedEnvelope>,
    pending_revocations: BTreeSet<String>,
    footprint: TrajectoryFootprint,
    coalesced_into: Option<u64>,
}

impl ActiveTrajectory {
    fn new(
        turn_id: u64,
        inbox_capacity: usize,
        turn_abort: CancelToken,
        initial: Vec<TrackedEnvelope>,
        metrics: Arc<RuntimeMetrics>,
    ) -> Self {
        let raw_envelopes: Vec<Envelope> = initial.iter().map(|t| t.envelope.clone()).collect();
        let footprint = TrajectoryFootprint::from_envelopes(&raw_envelopes);
        Self {
            turn_id,
            inbox: Arc::new(PriorityInbox::with_preempt_metrics(
                inbox_capacity.max(MIN_TRAJECTORY_INBOX_CAPACITY),
                metrics,
            )),
            turn_abort,
            control: Mutex::new(TrajectoryControl {
                envelopes: initial,
                pending_revocations: BTreeSet::new(),
                footprint,
                coalesced_into: None,
            }),
        }
    }

    /// Atomically drains pending inbox deliveries and revocations while snapshotting all
    /// arrival-ordered envelopes owned by this trajectory for a fresh attempt or rebase.
    pub(crate) fn snapshot_for_attempt(&self) -> Vec<Envelope> {
        let mut ctrl = self
            .control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self.inbox.drain_ready();
        ctrl.pending_revocations.clear();
        ctrl.envelopes.iter().map(|t| t.envelope.clone()).collect()
    }

    pub(crate) fn current_envelopes(&self) -> Vec<Envelope> {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .envelopes
            .iter()
            .map(|t| t.envelope.clone())
            .collect()
    }

    pub(crate) fn snapshot_footprint(&self) -> TrajectoryFootprint {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .footprint
            .clone()
    }

    pub(crate) fn update_footprint(&self, footprint: TrajectoryFootprint) {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .footprint = footprint;
    }

    pub(crate) fn take_pending_revocations(&self) -> BTreeSet<String> {
        let mut ctrl = self
            .control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut ctrl.pending_revocations)
    }

    pub(crate) fn coalesced_into(&self) -> Option<u64> {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .coalesced_into
    }

    fn deliver_coalesced(
        &self,
        tracked: TrackedEnvelope,
        revoked_call_ids: BTreeSet<String>,
        force_preempt: bool,
    ) -> bool {
        let mut ctrl = self
            .control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if ctrl.coalesced_into.is_some() {
            return false;
        }
        let env = tracked.envelope.clone();
        ctrl.footprint
            .apply_coalesced_preview(&env, &revoked_call_ids);
        ctrl.pending_revocations.extend(revoked_call_ids);
        ctrl.envelopes.push(tracked);
        if let Err(err) = self.inbox.deliver_with_preempt(env, force_preempt) {
            tracing::warn!(
                turn_id = self.turn_id,
                error = %err,
                "failed to deliver coalesced arrival into trajectory inbox"
            );
        }
        true
    }

    fn mark_coalesced_into(&self, into_turn_id: u64) -> Vec<TrackedEnvelope> {
        let mut ctrl = self
            .control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctrl.coalesced_into = Some(into_turn_id);
        ctrl.envelopes.clone()
    }
}

/// Exclusive serialization lease (`L = u`) unified with `foreground_tape_lock`.
pub(crate) struct LeaseGuard {
    core: Arc<CoordinatorCore>,
    turn_id: u64,
    tape_guard: Option<OwnedMutexGuard<()>>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        // Release `foreground_tape_lock` strictly before clearing `lease_holder` and notifying
        // waiters so woken trajectories or passive `event.append` callers observe an unlocked tape.
        drop(self.tape_guard.take());
        {
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.lease_holder == Some(self.turn_id) {
                state.lease_holder = None;
            }
        }
        self.core.state_changed.notify_waiters();
    }
}

struct WaiterGuard {
    core: Arc<CoordinatorCore>,
    turn_id: u64,
    armed: bool,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let removed = self
            .core
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_waiter(self.turn_id);
        if removed {
            self.core.state_changed.notify_waiters();
        }
    }
}

/// RAII registration guard removing a trajectory from `CoordinatorState.active` on exit.
pub(crate) struct ActiveRegistrationGuard {
    core: Arc<CoordinatorCore>,
    turn_id: u64,
}

impl Drop for ActiveRegistrationGuard {
    fn drop(&mut self) {
        let busy = {
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.active.remove(&self.turn_id);
            !state.active.is_empty()
        };
        self.core.metrics.set_foreground_busy(busy);
        self.core.state_changed.notify_waiters();
    }
}

/// Shared runtime services and synchronization state accessed by both coordinator and workers.
pub(crate) struct CoordinatorCore {
    pub(crate) live_config: Arc<LiveConfig>,
    pub(crate) hooks: Arc<HookRegistry>,
    pub(crate) signals: Arc<SignalBus>,
    pub(crate) ingress_inbox: Arc<PriorityInbox>,
    pub(crate) tape_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) compactor: Arc<ForegroundCompactor>,
    pub(crate) data_plane: Arc<dyn ForegroundDataPlane>,
    pub(crate) bots: Arc<BotPool>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state_store: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) infer: InferCaller,
    pub(crate) arbiter: CommutativityArbiter,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) shutdown: CancelToken,
    pub(crate) media_pruned_through_id: AtomicU64,
    turn_seq: AtomicU64,
    arrival_seq: AtomicU64,
    state: Mutex<CoordinatorState>,
    state_changed: Notify,
}

impl CoordinatorCore {
    fn next_turn_id(&self) -> u64 {
        self.turn_seq.fetch_add(1, Ordering::Relaxed)
    }

    fn track_envelope(&self, envelope: Envelope) -> TrackedEnvelope {
        TrackedEnvelope {
            arrival_seq: self.arrival_seq.fetch_add(1, Ordering::Relaxed),
            envelope,
        }
    }

    fn active_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .len()
    }

    /// Blocks an unleased trajectory until exclusive lease `L` is free (`L ∈ {⊥, turn_id}`)
    /// with no queued lease waiters ahead of it.
    pub(crate) async fn wait_until_lease_free_or_held(
        &self,
        turn_id: u64,
        cancel: &CancelToken,
    ) -> Result<()> {
        loop {
            if cancel.is_cancelled() {
                return Err(KernelError::Cancelled);
            }
            let notified = self.state_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if (state.lease_holder.is_none() && state.lease_waiters.is_empty())
                    || state.lease_holder == Some(turn_id)
                {
                    return Ok(());
                }
            }

            if cancel.run_until_cancelled(&mut notified).await.is_none() {
                return Err(KernelError::Cancelled);
            }
        }
    }

    /// Fairly acquires the exclusive serialization lease `L` and its backing `foreground_tape_lock`.
    ///
    /// Escalated retries (`high_priority = true`, i.e., `r_u >= r_max`) jump ahead of non-escalated
    /// waiters to guarantee starvation freedom.
    pub(crate) async fn acquire_lease(
        self: &Arc<Self>,
        turn_id: u64,
        high_priority: bool,
        cancel: &CancelToken,
    ) -> Result<LeaseGuard> {
        if cancel.is_cancelled() {
            return Err(KernelError::Cancelled);
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.enqueue_waiter(turn_id, high_priority);
        }
        let mut waiter_guard = WaiterGuard {
            core: Arc::clone(self),
            turn_id,
            armed: true,
        };

        loop {
            if cancel.is_cancelled() {
                return Err(KernelError::Cancelled);
            }
            let notified = self.state_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let claimed = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.lease_holder.is_none()
                    && state
                        .lease_waiters
                        .front()
                        .is_some_and(|front| front.turn_id == turn_id)
                {
                    state.lease_waiters.pop_front();
                    state.lease_holder = Some(turn_id);
                    true
                } else {
                    false
                }
            };
            if claimed {
                waiter_guard.armed = false;
                break;
            }

            if cancel.run_until_cancelled(&mut notified).await.is_none() {
                return Err(KernelError::Cancelled);
            }
        }

        // Now `lease_holder == Some(turn_id)`; acquire `foreground_tape_lock` cleanly outside the
        // synchronous state mutex so passive `event.append` and `timeline.compact` serialize cleanly.
        let Some(tape_guard) = cancel
            .run_until_cancelled(Arc::clone(&self.tape_lock).lock_owned())
            .await
        else {
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.lease_holder == Some(turn_id) {
                    state.lease_holder = None;
                }
            }
            self.state_changed.notify_waiters();
            return Err(KernelError::Cancelled);
        };

        Ok(LeaseGuard {
            core: Arc::clone(self),
            turn_id,
            tape_guard: Some(tape_guard),
        })
    }
}

enum ArrivalAction {
    SpawnFresh,
    Defer,
    BargeInLeased(Arc<ActiveTrajectory>),
    CoalesceSingle(Arc<ActiveTrajectory>, BTreeSet<String>),
    MergeMultiple {
        merged_turn_id: u64,
        merged_envelopes: Vec<TrackedEnvelope>,
        waiters_removed: bool,
    },
}

/// Concurrent Foreground trajectory coordinator replacing serial single-turn execution.
pub(crate) struct TrajectoryCoordinator {
    core: Arc<CoordinatorCore>,
}

impl TrajectoryCoordinator {
    pub(crate) fn new(init: TrajectoryCoordinatorInit) -> Self {
        Self {
            core: Arc::new(CoordinatorCore {
                live_config: init.live_config,
                hooks: init.hooks,
                signals: init.signals,
                ingress_inbox: init.inbox,
                tape_lock: init.tape_lock,
                compactor: init.compactor,
                data_plane: init.data_plane,
                bots: init.bots,
                capabilities: init.capabilities,
                skills: init.skills,
                events: init.events,
                state_store: init.state,
                blobs: init.blobs,
                oracle: init.oracle,
                infer: init.infer,
                arbiter: init.arbiter,
                telemetry: init.telemetry,
                metrics: init.metrics,
                clock: init.clock,
                shutdown: init.shutdown,
                media_pruned_through_id: AtomicU64::new(0),
                turn_seq: AtomicU64::new(1),
                arrival_seq: AtomicU64::new(1),
                state: Mutex::new(CoordinatorState::default()),
                state_changed: Notify::new(),
            }),
        }
    }

    /// Runs the continuous concurrent Foreground coordinator loop until [`Kernel::shutdown`],
    /// cleanly draining all active trajectory workers before returning.
    pub(crate) async fn run(&self) -> Result<()> {
        let _ = self.drive(false).await?;
        Ok(())
    }

    /// Waits for the next Foreground arrival(s) and drives the exact same concurrent coordinator
    /// loop until all active and deferred trajectories settle, returning the last committed event.
    pub(crate) async fn step(&self) -> Result<Option<Event>> {
        self.drive(true).await
    }

    pub(crate) async fn drain_compactor(&self) {
        self.core.compactor.drain().await;
    }

    async fn drive(&self, stop_when_settled: bool) -> Result<Option<Event>> {
        let mut tasks: JoinSet<WorkerExit> = JoinSet::new();
        let mut deferred = DeferredQueue::default();
        let mut last_event: Option<Event> = None;
        let mut first_error: Option<KernelError> = None;
        let mut had_work = false;

        loop {
            self.admit_deferred(&mut tasks, &mut deferred).await;

            if stop_when_settled && had_work && tasks.is_empty() && deferred.is_empty() {
                break;
            }

            if tasks.is_empty() {
                match self
                    .core
                    .ingress_inbox
                    .wait_and_drain(&self.core.shutdown)
                    .await
                {
                    Ok(batch) => {
                        had_work = true;
                        for env in batch {
                            let tracked = self.core.track_envelope(env);
                            self.on_arrive(tracked, &mut tasks, &mut deferred).await;
                        }
                    }
                    Err(KernelError::ShuttingDown) => {
                        if stop_when_settled && !had_work {
                            return Err(KernelError::ShuttingDown);
                        }
                        break;
                    }
                    Err(err) => return Err(err),
                }
                continue;
            }

            tokio::select! {
                Some(join_res) = tasks.join_next() => {
                    self.record_worker_exit(
                        join_res,
                        stop_when_settled,
                        &mut last_event,
                        &mut first_error,
                    );
                }
                arrived = self.core.ingress_inbox.wait_and_drain(&self.core.shutdown) => {
                    match arrived {
                        Ok(batch) => {
                            had_work = true;
                            for env in batch {
                                let tracked = self.core.track_envelope(env);
                                self.on_arrive(tracked, &mut tasks, &mut deferred).await;
                            }
                        }
                        Err(KernelError::ShuttingDown) => break,
                        Err(err) => {
                            if stop_when_settled {
                                first_error.get_or_insert(err);
                            }
                            break;
                        }
                    }
                }
            }
        }

        // Always drain every spawned worker before returning so no background task leaks past shutdown.
        while let Some(join_res) = tasks.join_next().await {
            self.record_worker_exit(
                join_res,
                stop_when_settled,
                &mut last_event,
                &mut first_error,
            );
        }

        if stop_when_settled {
            if let Some(err) = first_error {
                return Err(err);
            }
            return Ok(last_event);
        }
        Ok(None)
    }

    async fn admit_deferred(&self, tasks: &mut JoinSet<WorkerExit>, deferred: &mut DeferredQueue) {
        while !deferred.is_empty() && !self.core.shutdown.is_cancelled() {
            let max_conc = self
                .core
                .live_config
                .snapshot()
                .foreground_concurrency
                .max_concurrent_trajectories;
            if self.core.active_count() >= max_conc {
                break;
            }
            let Some(next) = deferred.pop_highest() else {
                break;
            };
            self.on_arrive(next, tasks, deferred).await;
        }
    }

    fn record_worker_exit(
        &self,
        join_res: std::result::Result<WorkerExit, tokio::task::JoinError>,
        stop_when_settled: bool,
        last_event: &mut Option<Event>,
        first_error: &mut Option<KernelError>,
    ) {
        match join_res {
            Ok(WorkerExit::Completed(event) | WorkerExit::Aborted(event)) => {
                if event.is_some() {
                    *last_event = event;
                }
            }
            Ok(WorkerExit::Coalesced) => {}
            Ok(WorkerExit::Error(err)) => {
                if stop_when_settled {
                    first_error.get_or_insert(err);
                } else {
                    self.core.telemetry.record(TelemetryEntry::Trace {
                        kind: "foreground.step_error".to_owned(),
                        payload: json!({
                            "code": err.code(),
                            "retryable": err.is_retryable(),
                            "message": err.to_string(),
                        }),
                        created_at: self.core.clock.now_ms(),
                    });
                }
            }
            Err(join_err) => {
                tracing::error!(error = %join_err, "foreground trajectory worker panicked");
            }
        }
    }

    async fn on_arrive(
        &self,
        tracked: TrackedEnvelope,
        tasks: &mut JoinSet<WorkerExit>,
        deferred: &mut DeferredQueue,
    ) {
        if self.core.shutdown.is_cancelled() {
            return;
        }
        let cfg = self.core.live_config.snapshot();
        let max_conc = cfg.foreground_concurrency.max_concurrent_trajectories;

        // Operational serialization fast-path: `max_concurrent_trajectories == 1` starts leased
        // (`ExecutionMode::Direct`, 0 arbiter calls) and folds mid-turn arrivals directly into its inbox.
        if max_conc <= 1 {
            let sole_active = {
                let state = self
                    .core
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.active.values().next().cloned()
            };
            if let Some(handle) = sole_active {
                self.deliver_direct_into_active(&handle, tracked, BTreeSet::new(), false);
            } else {
                let turn_id = self.core.next_turn_id();
                self.spawn_trajectory(turn_id, vec![tracked], true, tasks);
            }
            return;
        }

        // Snapshot candidate trajectories `T \ {L}` under lock before running parallel `D_arr` checks.
        let candidates: Vec<(u64, TrajectoryFootprint)> = {
            let state = self
                .core
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.active.is_empty() {
                drop(state);
                let turn_id = self.core.next_turn_id();
                self.spawn_trajectory(turn_id, vec![tracked], false, tasks);
                return;
            }
            state
                .active
                .iter()
                .filter(|&(&id, _)| state.lease_holder != Some(id))
                .map(|(&id, handle)| (id, handle.snapshot_footprint()))
                .collect()
        };

        let conflicts = self
            .evaluate_arrival_conflicts(&cfg, &tracked.envelope, candidates)
            .await;
        if self.core.shutdown.is_cancelled() {
            return;
        }

        self.apply_arrival_verdicts(tracked, conflicts, max_conc, tasks, deferred);
    }

    async fn evaluate_arrival_conflicts(
        &self,
        cfg: &Arc<crate::runtime::LiveConfigSnapshot>,
        incoming: &Envelope,
        candidates: Vec<(u64, TrajectoryFootprint)>,
    ) -> Vec<(u64, BTreeSet<String>)> {
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut checks = JoinSet::new();
        let (arbiter_model, arbiter_effort) = cfg.resolve_slot(ModelSlot::Arbiter);
        let arbiter_model = arbiter_model.to_owned();
        let concurrency_cfg = cfg.foreground_concurrency;
        for (turn_id, footprint) in candidates {
            let arbiter = self.core.arbiter.clone();
            let model = arbiter_model.clone();
            let env_clone = incoming.clone();
            let cancel = self.core.shutdown.clone();
            checks.spawn(async move {
                let verdict = arbiter
                    .check_arrival(
                        &model,
                        arbiter_effort,
                        &concurrency_cfg,
                        &env_clone,
                        &footprint,
                        &cancel,
                    )
                    .await;
                (turn_id, verdict)
            });
        }

        let mut conflicts = Vec::new();
        while let Some(res) = checks.join_next().await {
            if let Ok((turn_id, Ok(ArrivalVerdict::Coalesce { revoked_call_ids }))) = res {
                conflicts.push((turn_id, revoked_call_ids));
            }
        }
        conflicts.sort_by_key(|(turn_id, _)| *turn_id);
        conflicts
    }

    fn apply_arrival_verdicts(
        &self,
        tracked: TrackedEnvelope,
        conflicts: Vec<(u64, BTreeSet<String>)>,
        max_conc: usize,
        tasks: &mut JoinSet<WorkerExit>,
        deferred: &mut DeferredQueue,
    ) {
        let action = self.select_arrival_action(&tracked, conflicts, max_conc);
        match action {
            ArrivalAction::SpawnFresh => {
                let turn_id = self.core.next_turn_id();
                self.spawn_trajectory(turn_id, vec![tracked], false, tasks);
            }
            ArrivalAction::Defer => deferred.push(tracked),
            ArrivalAction::BargeInLeased(leased) => {
                self.deliver_direct_into_active(&leased, tracked, BTreeSet::new(), false);
            }
            ArrivalAction::CoalesceSingle(handle, revoked) => {
                // Algorithm 1 Line 7: preempt superseded step even for non-Urgent revisions.
                if !self.deliver_direct_into_active(&handle, tracked.clone(), revoked, true) {
                    if self.core.active_count() < max_conc {
                        let turn_id = self.core.next_turn_id();
                        self.spawn_trajectory(turn_id, vec![tracked], false, tasks);
                    } else {
                        deferred.push(tracked);
                    }
                }
            }
            ArrivalAction::MergeMultiple {
                merged_turn_id,
                merged_envelopes,
                waiters_removed,
            } => {
                if waiters_removed {
                    self.core.state_changed.notify_waiters();
                }
                self.spawn_trajectory(merged_turn_id, merged_envelopes, false, tasks);
            }
        }
    }

    fn select_arrival_action(
        &self,
        tracked: &TrackedEnvelope,
        conflicts: Vec<(u64, BTreeSet<String>)>,
        max_conc: usize,
    ) -> ArrivalAction {
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Re-validate conflicting IDs against still-active unleased trajectories (TOCTOU-safe).
        let live_conflicts: Vec<(Arc<ActiveTrajectory>, BTreeSet<String>)> = conflicts
            .into_iter()
            .filter_map(|(id, revoked)| {
                if state.lease_holder == Some(id) {
                    return None;
                }
                state
                    .active
                    .get(&id)
                    .cloned()
                    .map(|handle| (handle, revoked))
            })
            .collect();

        let mut live_iter = live_conflicts.into_iter();
        match live_iter.len() {
            0 => {
                if tracked.envelope.priority == Priority::Urgent
                    && let Some(leased_id) = state.lease_holder
                    && let Some(leased) = state.active.get(&leased_id).cloned()
                {
                    ArrivalAction::BargeInLeased(leased)
                } else if state.active.len() < max_conc {
                    ArrivalAction::SpawnFresh
                } else {
                    ArrivalAction::Defer
                }
            }
            1 => {
                if let Some((handle, revoked)) = live_iter.next() {
                    ArrivalAction::CoalesceSingle(handle, revoked)
                } else {
                    ArrivalAction::SpawnFresh
                }
            }
            _ => {
                let merged_turn_id = self.core.next_turn_id();
                let mut merged_envelopes = Vec::new();
                let mut waiters_removed = false;
                for (handle, _) in live_iter {
                    state.active.remove(&handle.turn_id);
                    waiters_removed |= state.remove_waiter(handle.turn_id);
                    merged_envelopes.extend(handle.mark_coalesced_into(merged_turn_id));
                    handle.turn_abort.cancel();
                }
                merged_envelopes.push(tracked.clone());
                merged_envelopes.sort_by_key(|item| item.arrival_seq);
                self.core
                    .metrics
                    .set_foreground_busy(!state.active.is_empty());
                ArrivalAction::MergeMultiple {
                    merged_turn_id,
                    merged_envelopes,
                    waiters_removed,
                }
            }
        }
    }

    fn deliver_direct_into_active(
        &self,
        handle: &ActiveTrajectory,
        tracked: TrackedEnvelope,
        revoked_call_ids: BTreeSet<String>,
        force_preempt: bool,
    ) -> bool {
        let source_opt = tracked.envelope.source.as_ref().map(|s| s.id.clone());
        if !handle.deliver_coalesced(tracked, revoked_call_ids, force_preempt) {
            return false;
        }
        self.core
            .data_plane
            .add_foreground_turn_sources(handle.turn_id, &[source_opt]);
        true
    }

    fn spawn_trajectory(
        &self,
        turn_id: u64,
        initial: Vec<TrackedEnvelope>,
        start_leased: bool,
        tasks: &mut JoinSet<WorkerExit>,
    ) {
        let turn_abort = self.core.shutdown.child();
        let trigger_sources: Vec<Option<SourceId>> = initial
            .iter()
            .map(|t| t.envelope.source.as_ref().map(|s| s.id.clone()))
            .collect();
        let handle = Arc::new(ActiveTrajectory::new(
            turn_id,
            self.core.ingress_inbox.max_depth(),
            turn_abort.clone(),
            initial,
            Arc::clone(&self.core.metrics),
        ));

        {
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.active.insert(turn_id, Arc::clone(&handle));
            self.core.metrics.set_foreground_busy(true);
        }

        let turn_guard =
            self.core
                .data_plane
                .register_foreground_turn(turn_id, turn_abort, trigger_sources);
        let reg_guard = ActiveRegistrationGuard {
            core: Arc::clone(&self.core),
            turn_id,
        };
        let core = Arc::clone(&self.core);
        tasks.spawn(async move {
            let _reg_guard = reg_guard;
            let _turn_guard = turn_guard;
            run_trajectory_worker(core, handle, start_leased).await
        });
    }
}
