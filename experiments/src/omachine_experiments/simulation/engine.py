"""Discrete-event simulation engine implementing Algorithm 1 and all Table 1 strategies.

Advances simulated physical time t >= 0 via a deterministic min-heap event queue,
faithfully modeling:
  - Concurrent speculative trajectories over immutable history snapshots H_{v_u}
  - Append-only prefix caching and partial mid-step preemption billing
  - Trajectory sandbox effect buffering (A_def) vs eager emission
  - Exclusive serialization lease L for immediate actions (A_imm) and r_max starvation cap
  - Parallel arrival classification (OnArrive) and atomic commit validation (TryCommit)
  - All five shared-history baselines in Table 1 and all Section 5.3 ablations
"""

from __future__ import annotations

import heapq
from collections import deque
from dataclasses import dataclass, field
from enum import Enum

import numpy as np

from omachine_experiments.config import (
    CommitValidationMode,
    ConcurrencyStrategy,
    SimulationExperimentConfig,
)
from omachine_experiments.metrics import EpisodeMetrics
from omachine_experiments.simulation.correctness import (
    ActionEffectRecord,
    GroundTruthWorldVerifier,
)
from omachine_experiments.simulation.prefix_cache import EventTokenBlock, PrefixCacheTree
from omachine_experiments.simulation.validator import (
    ArrivalDecision,
    CommitDecision,
    CompactFootprint,
    TwoTierValidator,
)
from omachine_experiments.simulation.workload import (
    EffectTiming,
    EpisodeWorkload,
    RevisionMode,
    StepBlueprint,
    TaskArrival,
)


class _EventKind(int, Enum):
    """Deterministic tie-breaking priority order for simultaneous simulation events."""

    ARRIVAL_RECEIVED = 10
    ARRIVAL_CLASSIFIED = 20
    STEP_COMPLETED = 30
    BARRIER_VALIDATED = 40
    COMMIT_VALIDATED = 50


@dataclass(order=True)
class _ScheduledEvent:
    timestamp_seconds: float
    sequence_id: int
    kind: _EventKind = field(compare=False)
    target_id: int = field(compare=False)
    expected_token: int = field(compare=False, default=0)


@dataclass
class _PlannedStepExecution:
    source_arrival_id: int
    blueprint: StepBlueprint


@dataclass
class _ActiveTrajectory:
    """Runtime state of one active trajectory u = (X_u, v_u, delta_u, B_u, r_u)."""

    trajectory_id: int
    batch_arrivals: list[TaskArrival]
    snapshot_version: int
    snapshot_slot_versions: dict[int, int]
    local_blocks: list[EventTokenBlock]

    remaining_steps: deque[_PlannedStepExecution]
    buffered_effects: list[ActionEffectRecord] = field(default_factory=list)
    eagerly_released_effects: list[ActionEffectRecord] = field(default_factory=list)
    rebranch_count: int = 0

    # Compact footprint accumulated by steps executed so far on this branch attempt.
    explicit_read_slots: set[int] = field(default_factory=set)
    explicit_write_slots: set[int] = field(default_factory=set)
    implicit_read_slots: set[int] = field(default_factory=set)
    implicit_write_slots: set[int] = field(default_factory=set)
    only_structured_read_only_steps: bool = True

    # External slot versions observed at first read/write on this attempt (for exact verification).
    observed_external_read_versions: dict[int, int] = field(default_factory=dict)
    observed_external_write_versions: dict[int, int] = field(default_factory=dict)

    # Monotonic schedule token incremented on preemption/coalescing/rebase to cancel stale events.
    schedule_token: int = 0

    # Active in-flight step metadata (for exact mid-step preemption billing).
    in_flight_step: _PlannedStepExecution | None = None
    in_flight_context_blocks: tuple[EventTokenBlock, ...] = ()
    in_flight_step_start_time: float = 0.0
    in_flight_thinking_duration_seconds: float = 0.0
    in_flight_tool_duration_seconds: float = 0.0
    in_flight_has_started_first_step: bool = False

    # Pending arrivals queued for next step boundary (used by STEP_BOUNDARY_STEERING).
    pending_steered_arrivals: list[TaskArrival] = field(default_factory=list)

    # Set while holding the atomic validation gate (protected from arrival coalescing).
    in_commit_validation: bool = False
    waiting_for_barrier_step: _PlannedStepExecution | None = None

    @property
    def batch_arrival_ids(self) -> frozenset[int]:
        return frozenset(arrival.arrival_id for arrival in self.batch_arrivals)

    def current_footprint(self) -> CompactFootprint:
        return CompactFootprint(
            explicit_read_slots=frozenset(self.explicit_read_slots),
            explicit_write_slots=frozenset(self.explicit_write_slots),
            implicit_read_slots=frozenset(self.implicit_read_slots),
            implicit_write_slots=frozenset(self.implicit_write_slots),
            is_structured_read_only=self.only_structured_read_only_steps,
        )


@dataclass
class _PendingArrivalClassification:
    arrival: TaskArrival
    conflicting_trajectory_ids: list[int]


def run_single_episode(
    config: SimulationExperimentConfig,
    workload: EpisodeWorkload,
    trial_index: int,
    validator_seed: int,
    strategy_label: str | None = None,
) -> EpisodeMetrics:
    """Execute one complete discrete-event simulation episode and return exact EpisodeMetrics."""
    config.validate()
    simulator = _DiscreteEventProtocolSimulator(
        config=config,
        workload=workload,
        trial_index=trial_index,
        validator_seed=validator_seed,
        strategy_label=strategy_label or config.protocol.strategy.value,
    )
    return simulator.run()


class _DiscreteEventProtocolSimulator:
    """Stateful discrete-event simulator executing one strategy over one EpisodeWorkload."""

    def __init__(
        self,
        config: SimulationExperimentConfig,
        workload: EpisodeWorkload,
        trial_index: int,
        validator_seed: int,
        strategy_label: str,
    ) -> None:
        self._config = config
        self._workload = workload
        self._trial_index = trial_index
        self._strategy_label = strategy_label

        self._strategy = config.protocol.strategy
        self._max_concurrent = config.protocol.resolved_max_concurrent_trajectories()
        self._effect_staging_enabled = config.protocol.resolved_effect_staging_enabled()
        self._arrival_coalescing_enabled = config.protocol.resolved_arrival_coalescing_enabled()
        self._tier1_filter_enabled = config.protocol.resolved_tier1_filter_enabled()
        self._early_barrier_enabled = config.protocol.resolved_early_immediate_barrier_enabled()
        self._commit_validation_mode = config.protocol.resolved_commit_validation_mode()
        self._max_rebranch_attempts = config.protocol.max_rebranch_attempts

        # Core runtime state: (H_v, v, T, W, L).
        self._prefix_cache = PrefixCacheTree(
            cost_config=config.prefix_cache_cost,
            initial_history_tokens=workload.initial_history_tokens,
        )
        self._committed_version = 0
        self._committed_history_blocks: list[EventTokenBlock] = [
            self._prefix_cache.initial_history_block
        ]
        # Maps commit version v -> (len(committed_history_blocks), CompactFootprint of Delta_v).
        self._history_length_at_version: dict[int, int] = {0: 1}
        self._commit_footprints: dict[int, CompactFootprint] = {}

        self._verifier = GroundTruthWorldVerifier()
        self._validator = TwoTierValidator(
            validator_config=config.validator,
            contention_config=config.state_contention,
            rng=np.random.default_rng(validator_seed),
        )

        self._active_trajectories: dict[int, _ActiveTrajectory] = {}
        self._lease_holder_id: int | None = None
        self._commit_gate_holder_id: int | None = None

        # FIFO wait queues for concurrency caps, lease L, and atomic commit gate.
        self._queued_pending_batches: deque[list[TaskArrival]] = deque()
        self._step_lease_waiters: deque[int] = deque()
        self._barrier_lease_waiters: deque[int] = deque()
        self._commit_waiters: deque[int] = deque()

        # Pending asynchronous OnArrive classification outcomes.
        self._pending_classifications: dict[int, _PendingArrivalClassification] = {}
        self._next_classification_id = 1
        self._next_trajectory_id = 1

        # Event queue and clock.
        self._clock_seconds = 0.0
        self._event_heap: list[_ScheduledEvent] = []
        self._next_event_seq = 1

        # Accounting & diagnostic counters.
        self._arrival_commit_times: dict[int, float] = {}
        self._total_oracle_compute_cost = 0.0
        self._total_validator_compute_cost = 0.0
        self._rebranch_count = 0
        self._coalesced_arrival_count = 0
        self._arrival_check_call_count = 0
        self._commit_validation_call_count = 0
        self._tier1_resolved_check_count = 0
        self._tier2_invoked_check_count = 0
        self._max_concurrent_active_trajectories = 0

    # ========================================================================
    # Main Event Loop
    # ========================================================================

    def run(self) -> EpisodeMetrics:
        for arrival in self._workload.arrivals:
            self._push_event(
                timestamp_seconds=arrival.arrival_time_seconds,
                kind=_EventKind.ARRIVAL_RECEIVED,
                target_id=arrival.arrival_id,
            )

        processed_events = 0
        while self._event_heap:
            event = heapq.heappop(self._event_heap)
            processed_events += 1
            if processed_events > self._config.protocol.max_simulation_events:
                raise RuntimeError(
                    f"Simulation exceeded max_simulation_events={self._config.protocol.max_simulation_events}; "
                    f"active={len(self._active_trajectories)}, lease={self._lease_holder_id}"
                )

            self._clock_seconds = event.timestamp_seconds
            if event.kind == _EventKind.ARRIVAL_RECEIVED:
                self._handle_arrival_received(self._workload.arrival_by_id(event.target_id))
            elif event.kind == _EventKind.ARRIVAL_CLASSIFIED:
                self._handle_arrival_classified(event.target_id)
            elif event.kind == _EventKind.STEP_COMPLETED:
                self._handle_step_completed(event.target_id, event.expected_token)
            elif event.kind == _EventKind.BARRIER_VALIDATED:
                self._handle_barrier_validated(event.target_id, event.expected_token)
            elif event.kind == _EventKind.COMMIT_VALIDATED:
                self._handle_commit_validated(event.target_id, event.expected_token)

        if self._active_trajectories or self._queued_pending_batches:
            raise RuntimeError(
                "Simulation terminated with unfinished trajectories "
                f"(active={len(self._active_trajectories)}, queued={len(self._queued_pending_batches)})."
            )

        return self._build_episode_metrics()

    def _push_event(
        self,
        timestamp_seconds: float,
        kind: _EventKind,
        target_id: int,
        expected_token: int = 0,
    ) -> None:
        heapq.heappush(
            self._event_heap,
            _ScheduledEvent(
                timestamp_seconds=timestamp_seconds,
                sequence_id=self._next_event_seq,
                kind=kind,
                target_id=target_id,
                expected_token=expected_token,
            ),
        )
        self._next_event_seq += 1

    # ========================================================================
    # Procedure OnArrive (Algorithm 1 Lines 64-73 + Table 1 Specializations)
    # ========================================================================

    def _handle_arrival_received(self, arrival: TaskArrival) -> None:
        # 1. Single-trajectory baseline: Intra-session FIFO queueing.
        if self._strategy == ConcurrencyStrategy.INTRA_SESSION_QUEUEING:
            if self._active_trajectories:
                self._queued_pending_batches.append([arrival])
            else:
                self._spawn_trajectory([arrival])
            return

        # 2. Single-trajectory baseline: Preemption (abort active run, run arrival, restart aborted batch).
        if self._strategy == ConcurrencyStrategy.PREEMPTION:
            if self._active_trajectories:
                active = next(iter(self._active_trajectories.values()))
                aborted_batch = self._abort_trajectory_for_preemption(active)
                # Push aborted batch to the front of restart queue so it resumes after new arrival commits.
                self._queued_pending_batches.appendleft(aborted_batch)
            self._spawn_trajectory([arrival])
            return

        # 3. Single-trajectory baseline: Step-boundary steering (D_arr == COALESCE at step boundary).
        if self._strategy == ConcurrencyStrategy.STEP_BOUNDARY_STEERING:
            if self._active_trajectories:
                active = next(iter(self._active_trajectories.values()))
                active.pending_steered_arrivals.append(arrival)
                self._coalesced_arrival_count += 1
            else:
                self._spawn_trajectory([arrival])
            return

        # 4. Multi-trajectory strategies (Forked sessions, Buffered strict OCC, Staged Commutative).
        if not self._arrival_coalescing_enabled:
            self._dispatch_or_queue_new_batch([arrival])
            return

        # Check all unlocked, non-committing active trajectories in parallel (Algorithm 1 line 65).
        eligible_trajectories = [
            traj
            for traj in self._active_trajectories.values()
            if traj.trajectory_id != self._lease_holder_id and not traj.in_commit_validation
        ]
        if not eligible_trajectories:
            self._dispatch_or_queue_new_batch([arrival])
            return

        conflicting_ids: list[int] = []
        max_check_latency = 0.0
        for traj in eligible_trajectories:
            outcome = self._validator.classify_arrival(
                incoming_arrival=arrival,
                active_batch_arrival_ids=traj.batch_arrival_ids,
                active_footprint=traj.current_footprint(),
                enable_tier1_filter=self._tier1_filter_enabled,
            )
            self._arrival_check_call_count += 1
            self._total_validator_compute_cost += outcome.compute_cost
            if outcome.used_tier2:
                self._tier2_invoked_check_count += 1
            else:
                self._tier1_resolved_check_count += 1

            max_check_latency = max(max_check_latency, outcome.latency_seconds)
            if outcome.decision == ArrivalDecision.COALESCE:
                conflicting_ids.append(traj.trajectory_id)

        if max_check_latency <= 0.0:
            self._apply_arrival_classification(arrival, conflicting_ids)
            return

        cls_id = self._next_classification_id
        self._next_classification_id += 1
        self._pending_classifications[cls_id] = _PendingArrivalClassification(
            arrival=arrival,
            conflicting_trajectory_ids=conflicting_ids,
        )
        self._push_event(
            timestamp_seconds=self._clock_seconds + max_check_latency,
            kind=_EventKind.ARRIVAL_CLASSIFIED,
            target_id=cls_id,
        )

    def _handle_arrival_classified(self, classification_id: int) -> None:
        pending = self._pending_classifications.pop(classification_id)
        self._apply_arrival_classification(pending.arrival, pending.conflicting_trajectory_ids)

    def _apply_arrival_classification(
        self,
        arrival: TaskArrival,
        candidate_conflicting_ids: list[int],
    ) -> None:
        # Filter to trajectories that are STILL active, unlocked, and not committing.
        conflicting_trajectories = [
            self._active_trajectories[tid]
            for tid in candidate_conflicting_ids
            if tid in self._active_trajectories
            and tid != self._lease_holder_id
            and not self._active_trajectories[tid].in_commit_validation
        ]

        # Case A: No conflicting unlocked branches -> dispatch speculative trajectory (Line 66-67).
        if not conflicting_trajectories:
            self._dispatch_or_queue_new_batch([arrival])
            return

        # Case B: Exactly one conflicting trajectory u -> coalesce in place (Line 68-69).
        if len(conflicting_trajectories) == 1:
            target_traj = conflicting_trajectories[0]
            self._coalesce_arrival_in_place(target_traj, arrival)
            return

        # Case C: Multiple conflicting trajectories -> merge and rebranch from H_v (Line 70-72).
        merged_arrivals: list[TaskArrival] = []
        for traj in conflicting_trajectories:
            self._cancel_in_flight_step_and_bill_partial(traj)
            self._remove_trajectory_from_wait_queues(traj.trajectory_id)
            merged_arrivals.extend(traj.batch_arrivals)
            del self._active_trajectories[traj.trajectory_id]

        merged_arrivals.append(arrival)
        merged_arrivals.sort(key=lambda item: (item.arrival_time_seconds, item.arrival_id))
        self._coalesced_arrival_count += 1
        self._dispatch_or_queue_new_batch(merged_arrivals)

    def _coalesce_arrival_in_place(self, traj: _ActiveTrajectory, arrival: TaskArrival) -> None:
        """Preempt `traj`, prune superseded buffered effects, append revocation note + x_i, continue."""
        self._cancel_in_flight_step_and_bill_partial(traj)
        self._remove_trajectory_from_wait_queues(traj.trajectory_id)
        self._coalesced_arrival_count += 1

        # Prune superseded effects if arrival targets a member of this trajectory.
        pruned_any = False
        if (
            arrival.revision_target_arrival_id is not None
            and arrival.revision_target_arrival_id in traj.batch_arrival_ids
        ):
            target_id = arrival.revision_target_arrival_id
            if self._effect_staging_enabled:
                # Staged deferrable effects in B_u are cleanly pruned before reaching W_R!
                before_len = len(traj.buffered_effects)
                traj.buffered_effects = [
                    eff for eff in traj.buffered_effects if eff.source_arrival_id != target_id
                ]
                pruned_any = len(traj.buffered_effects) < before_len
            else:
                # Eager effects already escaped into W_R and CANNOT be retracted!
                updated_eager: list[ActionEffectRecord] = []
                superseded_ids: set[int] = set()
                for eff in traj.eagerly_released_effects:
                    if eff.source_arrival_id == target_id:
                        updated_eager.append(
                            ActionEffectRecord(
                                effect_id=eff.effect_id,
                                source_arrival_id=eff.source_arrival_id,
                                step_index=eff.step_index,
                                effect_timing=eff.effect_timing,
                                write_slots=eff.write_slots,
                                superseded_by_revision=True,
                            )
                        )
                        superseded_ids.add(eff.effect_id)
                    else:
                        updated_eager.append(eff)
                traj.eagerly_released_effects = updated_eager
                self._verifier.mark_released_effects_superseded(superseded_ids)

            # Drop unexecuted steps of the superseded target and append revised suffix steps.
            traj.remaining_steps = deque(
                step for step in traj.remaining_steps if step.source_arrival_id != target_id
            )
            for suffix_bp in arrival.coalesced_suffix_steps:
                traj.remaining_steps.append(
                    _PlannedStepExecution(source_arrival_id=arrival.arrival_id, blueprint=suffix_bp)
                )
        else:
            # False-positive coalesce or non-revision merge: append arrival's steps onto trajectory.
            for step_bp in arrival.steps:
                traj.remaining_steps.append(
                    _PlannedStepExecution(source_arrival_id=arrival.arrival_id, blueprint=step_bp)
                )

        # Append brief revocation note + incoming arrival to delta_u (preserving KV prefix cache!).
        if pruned_any and self._config.prefix_cache_cost.revocation_note_tokens > 0:
            traj.local_blocks.append(
                self._prefix_cache.allocate_block(
                    self._config.prefix_cache_cost.revocation_note_tokens
                )
            )
        traj.local_blocks.append(self._prefix_cache.allocate_block(arrival.arrival_input_tokens))
        traj.batch_arrivals.append(arrival)
        traj.batch_arrivals.sort(key=lambda item: (item.arrival_time_seconds, item.arrival_id))

        # Resume execution or enter TryCommit if no steps remain.
        if traj.remaining_steps:
            self._schedule_next_step_or_wait(traj)
        else:
            self._enter_try_commit(traj)

    # ========================================================================
    # Trajectory Spawning, Rebase, and Preemption Helpers
    # ========================================================================

    def _dispatch_or_queue_new_batch(self, batch: list[TaskArrival]) -> None:
        if (
            self._max_concurrent is not None
            and len(self._active_trajectories) >= self._max_concurrent
        ):
            self._queued_pending_batches.append(batch)
            return
        self._spawn_trajectory(batch)

    def _spawn_trajectory(self, batch: list[TaskArrival]) -> _ActiveTrajectory:
        traj_id = self._next_trajectory_id
        self._next_trajectory_id += 1

        local_blocks = [
            self._prefix_cache.allocate_block(arrival.arrival_input_tokens) for arrival in batch
        ]
        planned_steps = self._build_planned_steps_for_batch(batch)

        traj = _ActiveTrajectory(
            trajectory_id=traj_id,
            batch_arrivals=list(batch),
            snapshot_version=self._committed_version,
            snapshot_slot_versions=self._verifier.snapshot_all_slot_versions(),
            local_blocks=local_blocks,
            remaining_steps=planned_steps,
        )
        self._active_trajectories[traj_id] = traj
        self._max_concurrent_active_trajectories = max(
            self._max_concurrent_active_trajectories,
            len(self._active_trajectories),
        )

        if traj.remaining_steps:
            self._schedule_next_step_or_wait(traj)
        else:
            self._enter_try_commit(traj)
        return traj

    def _build_planned_steps_for_batch(
        self, batch: list[TaskArrival]
    ) -> deque[_PlannedStepExecution]:
        """Construct clean sequential steps for a fresh/rebased batch X_u (resolving in-batch revisions)."""
        cancelled_or_modified_targets: dict[int, TaskArrival] = {}
        for arrival in batch:
            if (
                arrival.revision_target_arrival_id is not None
                and arrival.revision_mode != RevisionMode.NONE
            ):
                cancelled_or_modified_targets[arrival.revision_target_arrival_id] = arrival

        steps: deque[_PlannedStepExecution] = deque()
        for arrival in batch:
            if arrival.arrival_id in cancelled_or_modified_targets:
                # This arrival was already superseded within X_u itself; skip old actions.
                continue
            if (
                arrival.revision_target_arrival_id is not None
                and arrival.revision_target_arrival_id in {item.arrival_id for item in batch}
            ):
                for suffix_bp in arrival.coalesced_suffix_steps:
                    steps.append(
                        _PlannedStepExecution(
                            source_arrival_id=arrival.arrival_id, blueprint=suffix_bp
                        )
                    )
            else:
                for step_bp in arrival.steps:
                    steps.append(
                        _PlannedStepExecution(
                            source_arrival_id=arrival.arrival_id, blueprint=step_bp
                        )
                    )
        return steps

    def _abort_trajectory_for_preemption(self, traj: _ActiveTrajectory) -> list[TaskArrival]:
        """Abort active trajectory under PREEMPTION baseline; eager effects remain leaked in W_R."""
        self._cancel_in_flight_step_and_bill_partial(traj)
        self._remove_trajectory_from_wait_queues(traj.trajectory_id)
        if self._lease_holder_id == traj.trajectory_id:
            self._lease_holder_id = None
        aborted_batch = list(traj.batch_arrivals)
        del self._active_trajectories[traj.trajectory_id]
        return aborted_batch

    def _rebase_trajectory_onto_latest(
        self,
        traj: _ActiveTrajectory,
        acquire_lease_if_capped: bool,
    ) -> None:
        """Reset u onto latest committed version H_v (Algorithm 1 lines 81 & 97)."""
        traj.schedule_token += 1
        traj.in_flight_step = None
        traj.in_flight_has_started_first_step = False
        traj.in_commit_validation = False
        traj.waiting_for_barrier_step = None

        traj.snapshot_version = self._committed_version
        traj.snapshot_slot_versions = self._verifier.snapshot_all_slot_versions()
        traj.local_blocks = [
            self._prefix_cache.allocate_block(arrival.arrival_input_tokens)
            for arrival in traj.batch_arrivals
        ]
        traj.buffered_effects.clear()
        traj.eagerly_released_effects.clear()
        traj.explicit_read_slots.clear()
        traj.explicit_write_slots.clear()
        traj.implicit_read_slots.clear()
        traj.implicit_write_slots.clear()
        traj.only_structured_read_only_steps = True
        traj.observed_external_read_versions.clear()
        traj.observed_external_write_versions.clear()
        traj.remaining_steps = self._build_planned_steps_for_batch(traj.batch_arrivals)

        traj.rebranch_count += 1
        self._rebranch_count += 1

        if acquire_lease_if_capped and traj.rebranch_count >= self._max_rebranch_attempts:
            self._lease_holder_id = traj.trajectory_id

        if traj.remaining_steps:
            self._schedule_next_step_or_wait(traj)
        else:
            self._enter_try_commit(traj)

    def _cancel_in_flight_step_and_bill_partial(self, traj: _ActiveTrajectory) -> None:
        """Cancel any scheduled STEP_COMPLETED event and charge partial LLM thinking cost."""
        traj.schedule_token += 1
        if traj.in_flight_step is None:
            return

        step = traj.in_flight_step
        elapsed_seconds = max(0.0, self._clock_seconds - traj.in_flight_step_start_time)
        think_duration = traj.in_flight_thinking_duration_seconds

        if think_duration > 0.0 and elapsed_seconds < think_duration:
            ratio = elapsed_seconds / think_duration
            billing = self._prefix_cache.bill_partial_preempted_step(
                context_blocks=traj.in_flight_context_blocks,
                planned_output_tokens=step.blueprint.output_generation_tokens,
                elapsed_thinking_ratio=ratio,
            )
            self._total_oracle_compute_cost += billing.compute_cost
        else:
            # Already completed thinking and was inside tool execution when interrupted.
            billing = self._prefix_cache.bill_full_step(
                context_blocks=traj.in_flight_context_blocks,
                output_tokens=step.blueprint.output_generation_tokens,
                sampled_thinking_seconds=think_duration,
            )
            self._total_oracle_compute_cost += billing.compute_cost

        traj.in_flight_step = None

    # ========================================================================
    # Procedure OnStep & Early Immediate Barrier (Algorithm 1 Lines 74-90)
    # ========================================================================

    def _schedule_next_step_or_wait(self, traj: _ActiveTrajectory) -> None:
        """Start u's next step if lease permits (L in {bot, u}), else wait on lease queue."""
        if self._lease_holder_id not in (None, traj.trajectory_id):
            if traj.trajectory_id not in self._step_lease_waiters:
                self._step_lease_waiters.append(traj.trajectory_id)
            return

        # Line 75: Sync snapshot onto latest committed version before starting first step!
        if not traj.in_flight_has_started_first_step:
            traj.snapshot_version = self._committed_version
            traj.snapshot_slot_versions = self._verifier.snapshot_all_slot_versions()
            traj.in_flight_has_started_first_step = True

        next_step = traj.remaining_steps.popleft()
        context_blocks = self._assemble_context_blocks(traj)
        thinking_seconds = self._prefix_cache.preview_thinking_duration_seconds(
            context_blocks=context_blocks,
            planned_output_tokens=next_step.blueprint.output_generation_tokens,
            sampled_thinking_seconds=next_step.blueprint.thinking_duration_seconds,
        )
        tool_seconds = next_step.blueprint.tool_duration_seconds

        traj.in_flight_step = next_step
        traj.in_flight_context_blocks = context_blocks
        traj.in_flight_step_start_time = self._clock_seconds
        traj.in_flight_thinking_duration_seconds = thinking_seconds
        traj.in_flight_tool_duration_seconds = tool_seconds

        self._push_event(
            timestamp_seconds=self._clock_seconds + thinking_seconds + tool_seconds,
            kind=_EventKind.STEP_COMPLETED,
            target_id=traj.trajectory_id,
            expected_token=traj.schedule_token,
        )

    def _handle_step_completed(self, trajectory_id: int, expected_token: int) -> None:
        traj = self._active_trajectories.get(trajectory_id)
        if traj is None or traj.schedule_token != expected_token or traj.in_flight_step is None:
            return

        step = traj.in_flight_step
        traj.in_flight_step = None

        # Charge full Eq. (1) step compute cost on completion.
        billing = self._prefix_cache.bill_full_step(
            context_blocks=traj.in_flight_context_blocks,
            output_tokens=step.blueprint.output_generation_tokens,
            sampled_thinking_seconds=traj.in_flight_thinking_duration_seconds,
        )
        self._total_oracle_compute_cost += billing.compute_cost

        # Record step's footprint and observed external slot versions.
        self._record_step_footprint_and_reads(traj, step.blueprint)

        # Check immediate-action early barrier (Algorithm 1 lines 77-85).
        is_immediate_action = (
            step.blueprint.effect_timing == EffectTiming.IMMEDIATE and self._effect_staging_enabled
        )
        if is_immediate_action and self._lease_holder_id != traj.trajectory_id:
            traj.waiting_for_barrier_step = step
            if self._lease_holder_id is None and self._commit_gate_holder_id is None:
                self._enter_immediate_barrier(traj)
            elif traj.trajectory_id not in self._barrier_lease_waiters:
                self._barrier_lease_waiters.append(traj.trajectory_id)
            return

        # Normal completion (read-only, deferrable, eager, or already holding lease L).
        self._finalize_step_effects_and_continue(traj, step)

    def _enter_immediate_barrier(self, traj: _ActiveTrajectory) -> None:
        """Acquire exclusive lease L at immediate action and validate against Delta_{v_u:v}."""
        self._lease_holder_id = traj.trajectory_id
        step = traj.waiting_for_barrier_step
        assert step is not None

        if traj.snapshot_version == self._committed_version:
            traj.waiting_for_barrier_step = None
            self._finalize_step_effects_and_continue(traj, step)
            return

        # Ablation: when early-barrier validation is disabled, conservatively rebase on any lag.
        if (
            not self._early_barrier_enabled
            or self._commit_validation_mode == CommitValidationMode.STRICT_VERSION_MATCH
        ):
            traj.waiting_for_barrier_step = None
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=False)
            return

        if self._commit_validation_mode == CommitValidationMode.ALWAYS_COMMUTE:
            traj.waiting_for_barrier_step = None
            self._finalize_step_effects_and_continue(traj, step)
            return

        # Algorithm 1 line 80: Validate against intervening commits Delta_{v_u:v}.
        suffix_footprint = self._merged_suffix_footprint(
            traj.snapshot_version, self._committed_version
        )
        outcome = self._validator.validate_against_committed_suffix(
            suffix_footprint=suffix_footprint,
            trajectory_footprint=traj.current_footprint(),
            enable_tier1_filter=self._tier1_filter_enabled,
        )
        self._commit_validation_call_count += 1
        self._total_validator_compute_cost += outcome.compute_cost
        if outcome.used_tier2:
            self._tier2_invoked_check_count += 1
        else:
            self._tier1_resolved_check_count += 1

        traj.in_commit_validation = True
        self._pending_barrier_decision = outcome.decision
        self._push_event(
            timestamp_seconds=self._clock_seconds + outcome.latency_seconds,
            kind=_EventKind.BARRIER_VALIDATED,
            target_id=traj.trajectory_id,
            expected_token=traj.schedule_token,
        )

    def _handle_barrier_validated(self, trajectory_id: int, expected_token: int) -> None:
        traj = self._active_trajectories.get(trajectory_id)
        if traj is None or traj.schedule_token != expected_token:
            return
        traj.in_commit_validation = False
        step = traj.waiting_for_barrier_step
        traj.waiting_for_barrier_step = None
        assert step is not None

        if self._pending_barrier_decision == CommitDecision.CONFLICT:
            # Line 81: Conflict -> keep lease L, discard speculative work, rebase onto H_v!
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=False)
            return

        # Line 84: Commutes -> flush buffered B_u and immediate action a under lease L!
        self._finalize_step_effects_and_continue(traj, step)

    def _finalize_step_effects_and_continue(
        self, traj: _ActiveTrajectory, step: _PlannedStepExecution
    ) -> None:
        bp = step.blueprint
        if bp.is_write_step:
            effect = ActionEffectRecord(
                effect_id=self._verifier.allocate_effect_id(),
                source_arrival_id=step.source_arrival_id,
                step_index=bp.step_index,
                effect_timing=bp.effect_timing,
                write_slots=bp.all_write_slots,
            )
            if not self._effect_staging_enabled:
                # Eager release directly into W_R (Queueing, Preemption, Steering, Forked, or staging-off ablation).
                self._verifier.record_released_effect(effect)
                traj.eagerly_released_effects.append(effect)
            elif (
                self._lease_holder_id == traj.trajectory_id
                and bp.effect_timing == EffectTiming.IMMEDIATE
            ):
                # Line 84: Under lease L at immediate action, flush prior B_u + current a into W_R!
                for buffered in traj.buffered_effects:
                    self._verifier.record_released_effect(buffered)
                self._verifier.record_released_effect(effect)
                traj.buffered_effects.append(effect)
            else:
                # Deferrable write buffered privately inside sandbox B_u (zero release until commit or lease barrier).
                traj.buffered_effects.append(effect)

        # Append output + tool observation token block to local branch delta_u (Line 86).
        traj.local_blocks.append(
            self._prefix_cache.allocate_block(
                bp.output_generation_tokens + bp.input_observation_tokens
            )
        )

        # Step-boundary steering drains arrivals buffered during this step.
        if (
            self._strategy == ConcurrencyStrategy.STEP_BOUNDARY_STEERING
            and traj.pending_steered_arrivals
        ):
            self._drain_steered_arrivals_at_step_boundary(traj)

        if traj.remaining_steps:
            self._schedule_next_step_or_wait(traj)
        else:
            self._enter_try_commit(traj)

    def _drain_steered_arrivals_at_step_boundary(self, traj: _ActiveTrajectory) -> None:
        """Inject arrivals buffered during the step under STEP_BOUNDARY_STEERING."""
        pending = list(traj.pending_steered_arrivals)
        traj.pending_steered_arrivals.clear()

        for arrival in pending:
            if (
                arrival.revision_target_arrival_id is not None
                and arrival.revision_target_arrival_id in traj.batch_arrival_ids
            ):
                target_id = arrival.revision_target_arrival_id
                # Eager effects already emitted before this step boundary cannot be undone!
                updated_eager: list[ActionEffectRecord] = []
                superseded_ids: set[int] = set()
                for eff in traj.eagerly_released_effects:
                    if eff.source_arrival_id == target_id:
                        updated_eager.append(
                            ActionEffectRecord(
                                effect_id=eff.effect_id,
                                source_arrival_id=eff.source_arrival_id,
                                step_index=eff.step_index,
                                effect_timing=eff.effect_timing,
                                write_slots=eff.write_slots,
                                superseded_by_revision=True,
                            )
                        )
                        superseded_ids.add(eff.effect_id)
                    else:
                        updated_eager.append(eff)
                traj.eagerly_released_effects = updated_eager
                self._verifier.mark_released_effects_superseded(superseded_ids)

                traj.remaining_steps = deque(
                    s for s in traj.remaining_steps if s.source_arrival_id != target_id
                )
                for suffix_bp in arrival.coalesced_suffix_steps:
                    traj.remaining_steps.append(
                        _PlannedStepExecution(
                            source_arrival_id=arrival.arrival_id, blueprint=suffix_bp
                        )
                    )
            else:
                for step_bp in arrival.steps:
                    traj.remaining_steps.append(
                        _PlannedStepExecution(
                            source_arrival_id=arrival.arrival_id, blueprint=step_bp
                        )
                    )

            traj.local_blocks.append(
                self._prefix_cache.allocate_block(arrival.arrival_input_tokens)
            )
            traj.batch_arrivals.append(arrival)
            traj.batch_arrivals.sort(key=lambda item: (item.arrival_time_seconds, item.arrival_id))

    # ========================================================================
    # Procedure TryCommit (Algorithm 1 Lines 91-99)
    # ========================================================================

    def _enter_try_commit(self, traj: _ActiveTrajectory) -> None:
        # Line 92: Wait until lease L in {bot, u} and no other trajectory is inside commit validation.
        if self._lease_holder_id not in (None, traj.trajectory_id) or (
            self._commit_gate_holder_id not in (None, traj.trajectory_id)
        ):
            if traj.trajectory_id not in self._commit_waiters:
                self._commit_waiters.append(traj.trajectory_id)
            return

        # Fast-path guard (Line 93): L == u or v_u == v or Forked sessions => commit immediately!
        if (
            self._lease_holder_id == traj.trajectory_id
            or traj.snapshot_version == self._committed_version
            or self._commit_validation_mode == CommitValidationMode.ALWAYS_COMMUTE
        ):
            self._execute_commit(traj)
            return

        # Strict OCC guard: deterministic conflict whenever v_u < v (zero model cost).
        if self._commit_validation_mode == CommitValidationMode.STRICT_VERSION_MATCH:
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=True)
            self._wake_waiters()
            return

        # Two-tier semantic validation D_val(Delta_{v_u:v}, u).
        suffix_footprint = self._merged_suffix_footprint(
            traj.snapshot_version, self._committed_version
        )
        outcome = self._validator.validate_against_committed_suffix(
            suffix_footprint=suffix_footprint,
            trajectory_footprint=traj.current_footprint(),
            enable_tier1_filter=self._tier1_filter_enabled,
        )
        self._commit_validation_call_count += 1
        self._total_validator_compute_cost += outcome.compute_cost
        if outcome.used_tier2:
            self._tier2_invoked_check_count += 1
        else:
            self._tier1_resolved_check_count += 1

        if outcome.latency_seconds <= 0.0:
            if outcome.decision == CommitDecision.COMMUTE:
                self._execute_commit(traj)
            else:
                self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=True)
                self._wake_waiters()
            return

        # Occupy atomic commit gate for validation latency so snapshot v stays coherent.
        self._commit_gate_holder_id = traj.trajectory_id
        traj.in_commit_validation = True
        self._pending_commit_decision = outcome.decision
        self._push_event(
            timestamp_seconds=self._clock_seconds + outcome.latency_seconds,
            kind=_EventKind.COMMIT_VALIDATED,
            target_id=traj.trajectory_id,
            expected_token=traj.schedule_token,
        )

    def _handle_commit_validated(self, trajectory_id: int, expected_token: int) -> None:
        traj = self._active_trajectories.get(trajectory_id)
        self._commit_gate_holder_id = None
        if traj is None or traj.schedule_token != expected_token:
            self._wake_waiters()
            return

        traj.in_commit_validation = False
        if self._pending_commit_decision == CommitDecision.COMMUTE:
            self._execute_commit(traj)
        else:
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=True)
            self._wake_waiters()

    def _execute_commit(self, traj: _ActiveTrajectory) -> None:
        """Atomically commit trajectory u onto H_v (Algorithm 1 lines 94-95)."""
        self._committed_version += 1
        self._committed_history_blocks.extend(traj.local_blocks)
        self._history_length_at_version[self._committed_version] = len(
            self._committed_history_blocks
        )
        self._commit_footprints[self._committed_version] = traj.current_footprint()

        committed_effects = tuple(
            traj.buffered_effects if self._effect_staging_enabled else traj.eagerly_released_effects
        )
        batch_ids = tuple(arrival.arrival_id for arrival in traj.batch_arrivals)

        # Include any standalone revision policy slot written even on a read-only cancellation step.
        extra_written_slots = frozenset(traj.explicit_write_slots | traj.implicit_write_slots)
        self._verifier.commit_batch(
            commit_version=self._committed_version,
            commit_time_seconds=self._clock_seconds,
            snapshot_version=traj.snapshot_version,
            batch_arrival_ids=batch_ids,
            committed_effects=committed_effects,
            observed_external_read_versions=traj.observed_external_read_versions,
            observed_external_write_versions=traj.observed_external_write_versions,
            additional_written_slots=extra_written_slots,
        )

        for arrival in traj.batch_arrivals:
            self._arrival_commit_times[arrival.arrival_id] = self._clock_seconds

        del self._active_trajectories[traj.trajectory_id]
        if self._lease_holder_id == traj.trajectory_id:
            self._lease_holder_id = None

        # Dispatch next queued batch if bounded by concurrency cap or single-trajectory baseline.
        while self._queued_pending_batches and (
            self._max_concurrent is None or len(self._active_trajectories) < self._max_concurrent
        ):
            next_batch = self._queued_pending_batches.popleft()
            self._spawn_trajectory(next_batch)

        self._wake_waiters()

    def _wake_waiters(self) -> None:
        """Deterministically wake ready commit, immediate-barrier, and step waiters."""
        # 1. First let waiting commits enter TryCommit if lease & commit gate are open.
        while (
            self._commit_waiters
            and self._lease_holder_id is None
            and self._commit_gate_holder_id is None
        ):
            tid = self._commit_waiters.popleft()
            traj = self._active_trajectories.get(tid)
            if traj is not None:
                self._enter_try_commit(traj)

        # 2. Next let the earliest immediate-barrier waiter acquire lease L.
        while (
            self._barrier_lease_waiters
            and self._lease_holder_id is None
            and self._commit_gate_holder_id is None
        ):
            tid = self._barrier_lease_waiters.popleft()
            traj = self._active_trajectories.get(tid)
            if traj is not None and traj.waiting_for_barrier_step is not None:
                self._enter_immediate_barrier(traj)
                break

        # 3. Finally, if lease L is free, resume all unlocked step waiters concurrently!
        if self._lease_holder_id is None:
            while self._step_lease_waiters:
                tid = self._step_lease_waiters.popleft()
                traj = self._active_trajectories.get(tid)
                if traj is not None and traj.in_flight_step is None and traj.remaining_steps:
                    self._schedule_next_step_or_wait(traj)

    # ========================================================================
    # Internal Helpers & Metrics Assembly
    # ========================================================================

    def _assemble_context_blocks(self, traj: _ActiveTrajectory) -> tuple[EventTokenBlock, ...]:
        base_len = self._history_length_at_version[traj.snapshot_version]
        return tuple(self._committed_history_blocks[:base_len]) + tuple(traj.local_blocks)

    def _record_step_footprint_and_reads(self, traj: _ActiveTrajectory, bp: StepBlueprint) -> None:
        # Record external versions observed from H_{v_u} (first touch on this trajectory attempt).
        for slot in bp.all_read_slots:
            if slot not in traj.observed_external_read_versions:
                traj.observed_external_read_versions[slot] = traj.snapshot_slot_versions.get(
                    slot, 0
                )
        for slot in bp.all_write_slots:
            if slot not in traj.observed_external_write_versions:
                traj.observed_external_write_versions[slot] = traj.snapshot_slot_versions.get(
                    slot, 0
                )

        traj.explicit_read_slots.update(bp.explicit_read_slots)
        traj.explicit_write_slots.update(bp.explicit_write_slots)
        traj.implicit_read_slots.update(bp.implicit_read_slots)
        traj.implicit_write_slots.update(bp.implicit_write_slots)

        if bp.is_write_step or bp.implicit_write_slots:
            traj.only_structured_read_only_steps = False

    def _merged_suffix_footprint(
        self, from_version_exclusive: int, to_version_inclusive: int
    ) -> CompactFootprint:
        merged = CompactFootprint.empty()
        for version in range(from_version_exclusive + 1, to_version_inclusive + 1):
            merged = merged.merged_with(self._commit_footprints[version])
        return merged

    def _remove_trajectory_from_wait_queues(self, trajectory_id: int) -> None:
        self._step_lease_waiters = deque(
            tid for tid in self._step_lease_waiters if tid != trajectory_id
        )
        self._barrier_lease_waiters = deque(
            tid for tid in self._barrier_lease_waiters if tid != trajectory_id
        )
        self._commit_waiters = deque(tid for tid in self._commit_waiters if tid != trajectory_id)

    def _build_episode_metrics(self) -> EpisodeMetrics:
        normalized_latencies: list[float] = []
        ideal_compute_total = 0.0
        for arrival in self._workload.arrivals:
            commit_time = self._arrival_commit_times[arrival.arrival_id]
            effective_latency = max(0.0, commit_time - arrival.arrival_time_seconds)
            normalized_latencies.append(effective_latency / arrival.standalone_latency_seconds)
            ideal_compute_total += arrival.standalone_compute_cost

        total_compute_cost = self._total_oracle_compute_cost + self._total_validator_compute_cost
        mean_latency_amp = float(np.mean(normalized_latencies)) if normalized_latencies else 1.0
        p95_latency_amp = (
            float(np.percentile(normalized_latencies, 95)) if normalized_latencies else 1.0
        )
        cost_amp = total_compute_cost / max(1e-9, ideal_compute_total)

        # Count released effects belonging to any target whose revision arrived before commit.
        revised_targets_escaped: set[int] = set()
        for arrival in self._workload.arrivals:
            if arrival.revision_target_arrival_id is not None:
                target_id = arrival.revision_target_arrival_id
                target_commit_time = self._arrival_commit_times[target_id]
                if arrival.arrival_time_seconds < target_commit_time:
                    revised_targets_escaped.add(target_id)
        escaped_target_effect_total = sum(
            self._verifier.released_effect_count_for_arrival(target_id)
            for target_id in revised_targets_escaped
        )
        unretracted_superseded_count = max(
            self._verifier.unretracted_superseded_effect_count,
            escaped_target_effect_total,
        )

        return EpisodeMetrics(
            strategy_label=self._strategy_label,
            trial_index=self._trial_index,
            episode_seed=self._workload.episode_seed,
            mean_latency_amplification=mean_latency_amp,
            serializability_violation_rate=self._verifier.serializability_violation_rate,
            leaked_effect_count=self._verifier.leaked_effect_count,
            compute_cost_amplification=cost_amp,
            total_arrivals=len(self._workload.arrivals),
            total_commits=len(self._verifier.commits),
            inconsistent_commit_count=self._verifier.inconsistent_commit_count,
            total_released_effect_count=self._verifier.total_released_effect_count,
            unretracted_superseded_effect_count=unretracted_superseded_count,
            total_compute_cost=total_compute_cost,
            ideal_compute_cost=ideal_compute_total,
            validator_compute_cost=self._total_validator_compute_cost,
            prefix_cache_hit_ratio=self._prefix_cache.prefix_cache_hit_ratio,
            rebranch_count=self._rebranch_count,
            coalesced_arrival_count=self._coalesced_arrival_count,
            arrival_check_call_count=self._arrival_check_call_count,
            commit_validation_call_count=self._commit_validation_call_count,
            tier1_resolved_check_count=self._tier1_resolved_check_count,
            tier2_invoked_check_count=self._tier2_invoked_check_count,
            p95_latency_amplification=p95_latency_amp,
            max_concurrent_active_trajectories=self._max_concurrent_active_trajectories,
            makespan_seconds=self._clock_seconds,
        )
