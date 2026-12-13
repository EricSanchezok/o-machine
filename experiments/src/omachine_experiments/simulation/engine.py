"""Discrete-event simulation engine implementing Algorithm 1 and all Table 1 strategies.

Advances simulated physical time t >= 0 via a deterministic min-heap event queue,
faithfully modeling:
  - Concurrent speculative trajectories over immutable 8K-1M history snapshots H_{v_u}
  - Coupled KV-cache prefill TTFT, reasoning decode time, and real USD ($) API billing
  - Trajectory sandbox effect buffering (A_def) vs. eager emission
  - Continuous-severity (beta in (0, 1]) mid-flight revision coalescing and draft reuse
  - Exclusive serialization lease L for immediate actions (A_imm) and r_max starvation cap
  - Parallel arrival classification (OnArrive) and atomic commit validation (TryCommit)
  - All five shared-history baselines in Table 1 and all Section 5.3 ablations
"""

from __future__ import annotations

import heapq
import math
from collections import defaultdict, deque
from dataclasses import dataclass, field, replace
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


@dataclass(frozen=True)
class _PlannedStepExecution:
    source_arrival_id: int
    blueprint: StepBlueprint
    emitted_under_superseded_intent: bool = False


@dataclass
class _ExecutedStepFootprintRecord:
    """Per-step footprint provenance so invalidated/cancelled steps cleanly retract writes."""

    source_arrival_id: int
    step_index: int
    is_write_step: bool
    explicit_read_slots: frozenset[int]
    implicit_read_slots: frozenset[int]
    explicit_write_slots: frozenset[int]
    implicit_write_slots: frozenset[int]
    write_footprint_pruned: bool = False
    read_footprint_pruned: bool = False
    compressed_footprint_tokens: int = 0
    raw_step_tokens: int = 0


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
    executed_step_records: list[_ExecutedStepFootprintRecord] = field(default_factory=list)
    rebranch_count: int = 0

    schedule_token: int = 0

    # Active in-flight step timing metadata (for exact prefill + decode partial preemption billing).
    in_flight_step: _PlannedStepExecution | None = None
    in_flight_context_blocks: tuple[EventTokenBlock, ...] = ()
    in_flight_step_start_time: float = 0.0
    in_flight_prefill_duration_seconds: float = 0.0
    in_flight_generation_duration_seconds: float = 0.0
    in_flight_total_llm_duration_seconds: float = 0.0
    in_flight_tool_duration_seconds: float = 0.0
    in_flight_has_started_first_step: bool = False

    pending_steered_arrivals: list[TaskArrival] = field(default_factory=list)

    in_commit_validation: bool = False
    waiting_for_barrier_step: _PlannedStepExecution | None = None
    pending_barrier_decision: CommitDecision | None = None
    pending_commit_decision: CommitDecision | None = None

    @property
    def batch_arrival_ids(self) -> frozenset[int]:
        return frozenset(arrival.arrival_id for arrival in self.batch_arrivals)

    def current_footprint(self) -> CompactFootprint:
        explicit_reads: set[int] = set()
        implicit_reads: set[int] = set()
        explicit_writes: set[int] = set()
        implicit_writes: set[int] = set()
        only_structured_read_only = True
        active_steps = 0
        prompt_tokens = sum(arr.arrival_input_tokens for arr in self.batch_arrivals)
        active_content_tokens = prompt_tokens
        raw_tokens = prompt_tokens

        for rec in self.executed_step_records:
            if not rec.read_footprint_pruned or not rec.write_footprint_pruned:
                active_steps += 1
                active_content_tokens += rec.compressed_footprint_tokens
                raw_tokens += rec.raw_step_tokens
            if not rec.read_footprint_pruned:
                explicit_reads.update(rec.explicit_read_slots)
                implicit_reads.update(rec.implicit_read_slots)
            if not rec.write_footprint_pruned:
                explicit_writes.update(rec.explicit_write_slots)
                implicit_writes.update(rec.implicit_write_slots)
                if rec.is_write_step or rec.implicit_write_slots:
                    only_structured_read_only = False

        intent_vectors = tuple(
            dict.fromkeys(arr.semantic_vector for arr in self.batch_arrivals if arr.semantic_vector)
        )
        return CompactFootprint(
            explicit_read_slots=frozenset(explicit_reads),
            explicit_write_slots=frozenset(explicit_writes),
            implicit_read_slots=frozenset(implicit_reads),
            implicit_write_slots=frozenset(implicit_writes),
            is_structured_read_only=only_structured_read_only,
            summarized_step_count=active_steps,
            summarized_content_tokens=active_content_tokens,
            raw_content_tokens=raw_tokens,
            intent_vectors=intent_vectors,
        )

    def full_ground_truth_footprint(self) -> CompactFootprint:
        """Return Definition 1 ground-truth footprint across executed AND remaining planned steps."""
        executed = self.current_footprint()
        rem_explicit_reads = set(executed.explicit_read_slots)
        rem_implicit_reads = set(executed.implicit_read_slots)
        rem_explicit_writes = set(executed.explicit_write_slots)
        rem_implicit_writes = set(executed.implicit_write_slots)
        only_ro = executed.is_structured_read_only

        pending_steps = list(self.remaining_steps)
        if self.waiting_for_barrier_step is not None:
            pending_steps.append(self.waiting_for_barrier_step)
        if self.in_flight_step is not None:
            pending_steps.append(self.in_flight_step)

        for step in pending_steps:
            bp = step.blueprint
            rem_explicit_reads.update(bp.explicit_read_slots)
            rem_implicit_reads.update(bp.implicit_read_slots)
            rem_explicit_writes.update(bp.explicit_write_slots)
            rem_implicit_writes.update(bp.implicit_write_slots)
            if bp.is_write_step or bp.implicit_write_slots:
                only_ro = False

        return CompactFootprint(
            explicit_read_slots=frozenset(rem_explicit_reads),
            explicit_write_slots=frozenset(rem_explicit_writes),
            implicit_read_slots=frozenset(rem_implicit_reads),
            implicit_write_slots=frozenset(rem_implicit_writes),
            is_structured_read_only=only_ro,
            summarized_step_count=executed.summarized_step_count + len(pending_steps),
            summarized_content_tokens=executed.summarized_content_tokens,
            raw_content_tokens=executed.raw_content_tokens,
            intent_vectors=executed.intent_vectors,
        )

    def active_observed_external_versions(self) -> tuple[dict[int, int], dict[int, int]]:
        fp = self.current_footprint()
        read_versions = {
            slot: self.snapshot_slot_versions.get(slot, 0) for slot in fp.all_read_slots
        }
        write_versions = {
            slot: self.snapshot_slot_versions.get(slot, 0) for slot in fp.all_write_slots
        }
        return read_versions, write_versions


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

        self._targets_with_future_revision: frozenset[int] = frozenset(
            arr.revision_target_arrival_id
            for arr in workload.arrivals
            if arr.revision_target_arrival_id is not None
        )
        self._committed_revisions_by_target: dict[int, list[TaskArrival]] = defaultdict(list)

        self._prefix_cache = PrefixCacheTree(
            pricing_config=config.pricing,
            initial_history_tokens=workload.initial_history_tokens,
        )
        self._committed_version = 0
        self._committed_history_blocks: list[EventTokenBlock] = [
            self._prefix_cache.initial_history_block
        ]
        self._history_length_at_version: dict[int, int] = {0: 1}
        self._commit_footprints: dict[int, CompactFootprint] = {}

        self._verifier = GroundTruthWorldVerifier()
        self._validator = TwoTierValidator(
            validator_config=config.validator,
            contention_config=config.state_contention,
            pricing_config=config.pricing,
            rng=np.random.default_rng(validator_seed),
        )

        self._active_trajectories: dict[int, _ActiveTrajectory] = {}
        self._lease_holder_id: int | None = None
        self._commit_gate_holder_id: int | None = None
        self._is_waking_waiters = False

        self._queued_pending_batches: deque[list[TaskArrival]] = deque()
        self._step_lease_waiters: deque[int] = deque()
        self._barrier_lease_waiters: deque[int] = deque()
        self._commit_waiters: deque[int] = deque()

        self._pending_classifications: dict[int, _PendingArrivalClassification] = {}
        self._next_classification_id = 1
        self._next_trajectory_id = 1

        self._clock_seconds = 0.0
        self._event_heap: list[_ScheduledEvent] = []
        self._next_event_seq = 1

        self._arrival_commit_times: dict[int, float] = {}
        self._total_oracle_compute_cost = 0.0
        self._total_oracle_cost_usd = 0.0
        self._total_validator_compute_cost = 0.0
        self._total_validator_cost_usd = 0.0
        self._rebranch_count = 0
        self._coalesced_arrival_count = 0
        self._arrival_check_call_count = 0
        self._commit_validation_call_count = 0
        self._tier1_resolved_check_count = 0
        self._tier2_invoked_check_count = 0
        self._max_concurrent_active_trajectories = 0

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
        if self._strategy == ConcurrencyStrategy.INTRA_SESSION_QUEUEING:
            if self._active_trajectories:
                self._queued_pending_batches.append([arrival])
            else:
                self._spawn_trajectory([arrival])
            return

        if self._strategy == ConcurrencyStrategy.PREEMPTION:
            if self._active_trajectories:
                active = next(iter(self._active_trajectories.values()))
                aborted_batch = self._abort_trajectory_for_preemption(active)
                self._queued_pending_batches.appendleft(aborted_batch)
            self._spawn_trajectory([arrival])
            return

        if self._strategy == ConcurrencyStrategy.STEP_BOUNDARY_STEERING:
            if self._active_trajectories:
                active = next(iter(self._active_trajectories.values()))
                active.pending_steered_arrivals.append(arrival)
                self._coalesced_arrival_count += 1
            else:
                self._spawn_trajectory([arrival])
            return

        if not self._arrival_coalescing_enabled:
            self._dispatch_or_queue_new_batch([arrival])
            return

        if arrival.revision_target_arrival_id is not None:
            for queued_batch in self._queued_pending_batches:
                if any(
                    item.arrival_id == arrival.revision_target_arrival_id for item in queued_batch
                ):
                    queued_batch.append(arrival)
                    queued_batch.sort(key=lambda item: (item.arrival_time_seconds, item.arrival_id))
                    self._coalesced_arrival_count += 1
                    return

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
                persistent_history_tokens=self._workload.initial_history_tokens,
            )
            self._arrival_check_call_count += 1
            self._total_validator_compute_cost += outcome.compute_cost_units
            self._total_validator_cost_usd += outcome.cost_usd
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
        conflicting_trajectories = [
            self._active_trajectories[tid]
            for tid in candidate_conflicting_ids
            if tid in self._active_trajectories
            and tid != self._lease_holder_id
            and not self._active_trajectories[tid].in_commit_validation
        ]

        if not conflicting_trajectories:
            self._dispatch_or_queue_new_batch([arrival])
            return

        if len(conflicting_trajectories) == 1:
            self._coalesce_arrival_in_place(conflicting_trajectories[0], arrival)
            return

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
        interrupted_step = self._cancel_in_flight_step_and_bill_partial(traj)
        if interrupted_step is not None:
            traj.remaining_steps.appendleft(interrupted_step)

        self._remove_trajectory_from_wait_queues(traj.trajectory_id)
        traj.waiting_for_barrier_step = None
        traj.pending_barrier_decision = None
        traj.pending_commit_decision = None
        self._coalesced_arrival_count += 1

        pruned_any = self._apply_revision_or_append_steps_in_place(traj, arrival)

        if pruned_any and self._config.pricing.revocation_note_tokens > 0:
            traj.local_blocks.append(
                self._prefix_cache.allocate_block(self._config.pricing.revocation_note_tokens)
            )
        traj.local_blocks.append(self._prefix_cache.allocate_block(arrival.arrival_input_tokens))
        traj.batch_arrivals.append(arrival)
        traj.batch_arrivals.sort(key=lambda item: (item.arrival_time_seconds, item.arrival_id))

        if traj.remaining_steps:
            self._schedule_next_step_or_wait(traj)
        else:
            self._enter_try_commit(traj)

    def _apply_revision_or_append_steps_in_place(
        self, traj: _ActiveTrajectory, arrival: TaskArrival
    ) -> bool:
        """Continuous-severity (beta in (0, 1]) work-conserving in-place revision handler."""
        if (
            arrival.revision_target_arrival_id is None
            or arrival.revision_target_arrival_id not in traj.batch_arrival_ids
        ):
            under_old = arrival.arrival_id in self._targets_with_future_revision
            for step_bp in arrival.steps:
                traj.remaining_steps.append(
                    _PlannedStepExecution(
                        source_arrival_id=arrival.arrival_id,
                        blueprint=step_bp,
                        emitted_under_superseded_intent=under_old,
                    )
                )
            return False

        target_id = arrival.revision_target_arrival_id
        target_arrival = self._workload.arrival_by_id(target_id)
        beta = (
            1.0
            if arrival.revision_invalidation_ratio is None
            else arrival.revision_invalidation_ratio
        )
        is_cancellation = arrival.is_full_cancellation

        unexecuted_target_steps = [
            step for step in traj.remaining_steps if step.source_arrival_id == target_id
        ]
        other_remaining_steps = [
            step for step in traj.remaining_steps if step.source_arrival_id != target_id
        ]
        completed_target_count = max(0, len(target_arrival.steps) - len(unexecuted_target_steps))
        rework_count = (
            completed_target_count
            if is_cancellation
            else int(math.ceil(beta * completed_target_count))
        )
        kept_step_cutoff = max(0, completed_target_count - rework_count)

        pruned_any = False
        if self._effect_staging_enabled:
            # Retract buffered effects emitted by invalidated steps (`step_index >= kept_step_cutoff`).
            retained_effects: list[ActionEffectRecord] = []
            for eff in traj.buffered_effects:
                if eff.source_arrival_id == target_id and eff.step_index >= kept_step_cutoff:
                    pruned_any = True
                elif eff.source_arrival_id == target_id:
                    retained_effects.append(replace(eff, emitted_under_superseded_intent=False))
                else:
                    retained_effects.append(eff)
            traj.buffered_effects = retained_effects

            for rec in traj.executed_step_records:
                if rec.source_arrival_id == target_id and rec.step_index >= kept_step_cutoff:
                    rec.write_footprint_pruned = True
                    if is_cancellation:
                        rec.read_footprint_pruned = True
        else:
            # Eagerly emitted effects on invalidated steps already escaped into W_R!
            updated_eager: list[ActionEffectRecord] = []
            superseded_ids: set[int] = set()
            for eff in traj.eagerly_released_effects:
                if eff.source_arrival_id == target_id and eff.step_index >= kept_step_cutoff:
                    updated_eager.append(replace(eff, superseded_by_revision=True))
                    superseded_ids.add(eff.effect_id)
                else:
                    updated_eager.append(eff)
            traj.eagerly_released_effects = updated_eager
            self._verifier.mark_released_effects_superseded(superseded_ids)

        new_queue: deque[_PlannedStepExecution] = deque(other_remaining_steps)
        if is_cancellation:
            for suffix_bp in arrival.coalesced_suffix_steps:
                new_queue.append(
                    _PlannedStepExecution(
                        source_arrival_id=arrival.arrival_id,
                        blueprint=suffix_bp,
                        emitted_under_superseded_intent=False,
                    )
                )
        else:
            # Re-run the invalidated tail of completed steps + remaining steps + adaptation suffix.
            for rework_bp in target_arrival.steps[kept_step_cutoff:completed_target_count]:
                new_queue.append(
                    _PlannedStepExecution(
                        source_arrival_id=target_id,
                        blueprint=rework_bp,
                        emitted_under_superseded_intent=False,
                    )
                )
            for rem_step in unexecuted_target_steps:
                new_queue.append(
                    _PlannedStepExecution(
                        source_arrival_id=target_id,
                        blueprint=rem_step.blueprint,
                        emitted_under_superseded_intent=False,
                    )
                )
            for suffix_bp in arrival.coalesced_suffix_steps:
                new_queue.append(
                    _PlannedStepExecution(
                        source_arrival_id=arrival.arrival_id,
                        blueprint=suffix_bp,
                        emitted_under_superseded_intent=False,
                    )
                )

        traj.remaining_steps = new_queue
        return pruned_any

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
        planned_steps = self._build_planned_steps_for_fresh_batch(batch)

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

    def _build_planned_steps_for_fresh_batch(
        self, batch: list[TaskArrival]
    ) -> deque[_PlannedStepExecution]:
        in_batch_revisions: dict[int, list[TaskArrival]] = defaultdict(list)
        batch_id_set = {arrival.arrival_id for arrival in batch}
        for arrival in batch:
            if (
                arrival.revision_target_arrival_id is not None
                and arrival.revision_target_arrival_id in batch_id_set
            ):
                in_batch_revisions[arrival.revision_target_arrival_id].append(arrival)

        steps: deque[_PlannedStepExecution] = deque()
        for arrival in batch:
            all_revisions = in_batch_revisions.get(arrival.arrival_id, []) + (
                self._committed_revisions_by_target.get(arrival.arrival_id, [])
            )

            if all_revisions:
                any_cancel = any(r.is_full_cancellation for r in all_revisions)
                has_external = any(r.arrival_id not in batch_id_set for r in all_revisions)
                has_in_batch = any(r.arrival_id in batch_id_set for r in all_revisions)
                if any_cancel or has_external:
                    if has_external and not has_in_batch:
                        for suffix_bp in all_revisions[-1].coalesced_suffix_steps[:1]:
                            steps.append(
                                _PlannedStepExecution(
                                    source_arrival_id=arrival.arrival_id,
                                    blueprint=replace(
                                        suffix_bp,
                                        effect_timing=EffectTiming.READ_ONLY,
                                        explicit_write_slots=frozenset(),
                                        implicit_write_slots=frozenset(),
                                    ),
                                    emitted_under_superseded_intent=False,
                                )
                            )
                    continue

                for step_bp in arrival.steps:
                    steps.append(
                        _PlannedStepExecution(
                            source_arrival_id=arrival.arrival_id,
                            blueprint=step_bp,
                            emitted_under_superseded_intent=False,
                        )
                    )
                continue

            if (
                arrival.revision_target_arrival_id is not None
                and arrival.revision_target_arrival_id in batch_id_set
            ):
                for suffix_bp in arrival.coalesced_suffix_steps:
                    steps.append(
                        _PlannedStepExecution(
                            source_arrival_id=arrival.arrival_id,
                            blueprint=suffix_bp,
                            emitted_under_superseded_intent=False,
                        )
                    )
                continue

            under_old_intent = arrival.arrival_id in self._targets_with_future_revision
            for step_bp in arrival.steps:
                steps.append(
                    _PlannedStepExecution(
                        source_arrival_id=arrival.arrival_id,
                        blueprint=step_bp,
                        emitted_under_superseded_intent=under_old_intent,
                    )
                )

        return steps

    def _abort_trajectory_for_preemption(self, traj: _ActiveTrajectory) -> list[TaskArrival]:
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
        traj.schedule_token += 1
        traj.in_flight_step = None
        traj.in_flight_has_started_first_step = False
        traj.in_commit_validation = False
        traj.waiting_for_barrier_step = None
        traj.pending_barrier_decision = None
        traj.pending_commit_decision = None

        traj.snapshot_version = self._committed_version
        traj.snapshot_slot_versions = self._verifier.snapshot_all_slot_versions()
        traj.local_blocks = [
            self._prefix_cache.allocate_block(arrival.arrival_input_tokens)
            for arrival in traj.batch_arrivals
        ]
        traj.buffered_effects.clear()
        traj.eagerly_released_effects.clear()
        traj.executed_step_records.clear()
        traj.remaining_steps = self._build_planned_steps_for_fresh_batch(traj.batch_arrivals)

        traj.rebranch_count += 1
        self._rebranch_count += 1

        if acquire_lease_if_capped and traj.rebranch_count >= self._max_rebranch_attempts:
            self._lease_holder_id = traj.trajectory_id

        if traj.remaining_steps:
            self._schedule_next_step_or_wait(traj)
        else:
            self._enter_try_commit(traj)

    def _cancel_in_flight_step_and_bill_partial(
        self, traj: _ActiveTrajectory
    ) -> _PlannedStepExecution | None:
        traj.schedule_token += 1
        if traj.in_flight_step is None:
            return None

        step = traj.in_flight_step
        elapsed_seconds = max(0.0, self._clock_seconds - traj.in_flight_step_start_time)

        if elapsed_seconds < traj.in_flight_total_llm_duration_seconds:
            billing = self._prefix_cache.bill_partial_preempted_step(
                context_blocks=traj.in_flight_context_blocks,
                planned_output_tokens=step.blueprint.output_generation_tokens,
                prefill_duration_seconds=traj.in_flight_prefill_duration_seconds,
                generation_duration_seconds=traj.in_flight_generation_duration_seconds,
                elapsed_step_seconds=elapsed_seconds,
            )
        else:
            billing = self._prefix_cache.bill_full_step(
                context_blocks=traj.in_flight_context_blocks,
                output_tokens=step.blueprint.output_generation_tokens,
                generation_thinking_seconds=traj.in_flight_generation_duration_seconds,
            )

        self._total_oracle_compute_cost += billing.compute_cost_units
        self._total_oracle_cost_usd += billing.cost_usd
        traj.in_flight_step = None
        return step

    # ========================================================================
    # Procedure OnStep & Early Immediate Barrier (Algorithm 1 Lines 74-90)
    # ========================================================================

    def _schedule_next_step_or_wait(self, traj: _ActiveTrajectory) -> None:
        if self._lease_holder_id not in (None, traj.trajectory_id):
            if traj.trajectory_id not in self._step_lease_waiters:
                self._step_lease_waiters.append(traj.trajectory_id)
            return

        if not traj.in_flight_has_started_first_step:
            traj.snapshot_version = self._committed_version
            traj.snapshot_slot_versions = self._verifier.snapshot_all_slot_versions()
            if any(
                arr.arrival_id in self._committed_revisions_by_target for arr in traj.batch_arrivals
            ):
                traj.remaining_steps = self._build_planned_steps_for_fresh_batch(
                    traj.batch_arrivals
                )
                if not traj.remaining_steps:
                    self._enter_try_commit(traj)
                    return
            traj.in_flight_has_started_first_step = True

        next_step = traj.remaining_steps.popleft()
        context_blocks = self._assemble_context_blocks(traj)
        prefill_s, total_llm_s = self._prefix_cache.preview_step_llm_duration_seconds(
            context_blocks=context_blocks,
            generation_thinking_seconds=next_step.blueprint.thinking_duration_seconds,
        )
        tool_seconds = next_step.blueprint.tool_duration_seconds

        traj.in_flight_step = next_step
        traj.in_flight_context_blocks = context_blocks
        traj.in_flight_step_start_time = self._clock_seconds
        traj.in_flight_prefill_duration_seconds = prefill_s
        traj.in_flight_generation_duration_seconds = next_step.blueprint.thinking_duration_seconds
        traj.in_flight_total_llm_duration_seconds = total_llm_s
        traj.in_flight_tool_duration_seconds = tool_seconds

        self._push_event(
            timestamp_seconds=self._clock_seconds + total_llm_s + tool_seconds,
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

        billing = self._prefix_cache.bill_full_step(
            context_blocks=traj.in_flight_context_blocks,
            output_tokens=step.blueprint.output_generation_tokens,
            generation_thinking_seconds=traj.in_flight_generation_duration_seconds,
        )
        self._total_oracle_compute_cost += billing.compute_cost_units
        self._total_oracle_cost_usd += billing.cost_usd

        self._record_executed_step_footprint(traj, step)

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

        self._finalize_step_effects_and_continue(traj, step)

    def _enter_immediate_barrier(self, traj: _ActiveTrajectory) -> None:
        self._lease_holder_id = traj.trajectory_id
        step = traj.waiting_for_barrier_step
        assert step is not None

        if traj.snapshot_version == self._committed_version:
            traj.waiting_for_barrier_step = None
            self._finalize_step_effects_and_continue(traj, step)
            return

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

        suffix_footprint = self._merged_suffix_footprint(
            traj.snapshot_version, self._committed_version
        )
        outcome = self._validator.validate_against_committed_suffix(
            suffix_footprint=suffix_footprint,
            trajectory_footprint=traj.current_footprint(),
            enable_tier1_filter=self._tier1_filter_enabled,
            full_ground_truth_trajectory_footprint=traj.full_ground_truth_footprint(),
            persistent_history_tokens=self._workload.initial_history_tokens,
        )
        self._commit_validation_call_count += 1
        self._total_validator_compute_cost += outcome.compute_cost_units
        self._total_validator_cost_usd += outcome.cost_usd
        if outcome.used_tier2:
            self._tier2_invoked_check_count += 1
        else:
            self._tier1_resolved_check_count += 1

        traj.in_commit_validation = True
        traj.pending_barrier_decision = outcome.decision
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
        decision = traj.pending_barrier_decision
        traj.pending_barrier_decision = None
        step = traj.waiting_for_barrier_step
        traj.waiting_for_barrier_step = None
        assert step is not None

        if decision == CommitDecision.CONFLICT:
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=False)
            return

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
                emitted_under_superseded_intent=step.emitted_under_superseded_intent,
            )
            if not self._effect_staging_enabled:
                self._verifier.record_released_effect(effect)
                traj.eagerly_released_effects.append(effect)
            elif (
                self._lease_holder_id == traj.trajectory_id
                and bp.effect_timing == EffectTiming.IMMEDIATE
            ):
                for buffered in traj.buffered_effects:
                    self._verifier.record_released_effect(buffered)
                self._verifier.record_released_effect(effect)
                traj.buffered_effects.append(effect)
            else:
                traj.buffered_effects.append(effect)

        traj.local_blocks.append(
            self._prefix_cache.allocate_block(
                bp.output_generation_tokens + bp.input_observation_tokens
            )
        )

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
        pending = list(traj.pending_steered_arrivals)
        traj.pending_steered_arrivals.clear()

        for arrival in pending:
            self._apply_revision_or_append_steps_in_place(traj, arrival)
            traj.local_blocks.append(
                self._prefix_cache.allocate_block(arrival.arrival_input_tokens)
            )
            traj.batch_arrivals.append(arrival)
            traj.batch_arrivals.sort(key=lambda item: (item.arrival_time_seconds, item.arrival_id))

    # ========================================================================
    # Procedure TryCommit (Algorithm 1 Lines 91-99)
    # ========================================================================

    def _enter_try_commit(self, traj: _ActiveTrajectory) -> None:
        if self._lease_holder_id not in (None, traj.trajectory_id) or (
            self._commit_gate_holder_id not in (None, traj.trajectory_id)
        ):
            if traj.trajectory_id not in self._commit_waiters:
                self._commit_waiters.append(traj.trajectory_id)
            return

        if (
            self._lease_holder_id == traj.trajectory_id
            or traj.snapshot_version == self._committed_version
            or self._commit_validation_mode == CommitValidationMode.ALWAYS_COMMUTE
        ):
            self._execute_commit(traj)
            return

        if self._commit_validation_mode == CommitValidationMode.STRICT_VERSION_MATCH:
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=True)
            self._wake_waiters()
            return

        suffix_footprint = self._merged_suffix_footprint(
            traj.snapshot_version, self._committed_version
        )
        outcome = self._validator.validate_against_committed_suffix(
            suffix_footprint=suffix_footprint,
            trajectory_footprint=traj.current_footprint(),
            enable_tier1_filter=self._tier1_filter_enabled,
            full_ground_truth_trajectory_footprint=traj.full_ground_truth_footprint(),
            persistent_history_tokens=self._workload.initial_history_tokens,
        )
        self._commit_validation_call_count += 1
        self._total_validator_compute_cost += outcome.compute_cost_units
        self._total_validator_cost_usd += outcome.cost_usd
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

        self._commit_gate_holder_id = traj.trajectory_id
        traj.in_commit_validation = True
        traj.pending_commit_decision = outcome.decision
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
        decision = traj.pending_commit_decision
        traj.pending_commit_decision = None
        if decision == CommitDecision.COMMUTE:
            self._execute_commit(traj)
        else:
            self._rebase_trajectory_onto_latest(traj, acquire_lease_if_capped=True)
            self._wake_waiters()

    def _execute_commit(self, traj: _ActiveTrajectory) -> None:
        self._committed_version += 1
        self._committed_history_blocks.extend(traj.local_blocks)
        self._history_length_at_version[self._committed_version] = len(
            self._committed_history_blocks
        )

        active_footprint = traj.current_footprint()
        self._commit_footprints[self._committed_version] = active_footprint
        observed_reads, observed_writes = traj.active_observed_external_versions()

        committed_effects = tuple(
            traj.buffered_effects if self._effect_staging_enabled else traj.eagerly_released_effects
        )
        batch_ids = tuple(arrival.arrival_id for arrival in traj.batch_arrivals)

        self._verifier.commit_batch(
            commit_version=self._committed_version,
            commit_time_seconds=self._clock_seconds,
            snapshot_version=traj.snapshot_version,
            batch_arrival_ids=batch_ids,
            committed_effects=committed_effects,
            observed_external_read_versions=observed_reads,
            observed_external_write_versions=observed_writes,
            additional_written_slots=active_footprint.all_write_slots,
        )

        for arrival in traj.batch_arrivals:
            self._arrival_commit_times[arrival.arrival_id] = self._clock_seconds
            if arrival.revision_target_arrival_id is not None:
                self._committed_revisions_by_target[arrival.revision_target_arrival_id].append(
                    arrival
                )

        del self._active_trajectories[traj.trajectory_id]
        if self._lease_holder_id == traj.trajectory_id:
            self._lease_holder_id = None

        while self._queued_pending_batches and (
            self._max_concurrent is None or len(self._active_trajectories) < self._max_concurrent
        ):
            next_batch = self._queued_pending_batches.popleft()
            self._spawn_trajectory(next_batch)

        self._wake_waiters()

    def _wake_waiters(self) -> None:
        if self._is_waking_waiters:
            return
        self._is_waking_waiters = True
        try:
            while True:
                progressed = False
                while (
                    self._commit_waiters
                    and self._lease_holder_id is None
                    and self._commit_gate_holder_id is None
                ):
                    tid = self._commit_waiters.popleft()
                    traj = self._active_trajectories.get(tid)
                    if traj is not None:
                        progressed = True
                        self._enter_try_commit(traj)

                while (
                    self._barrier_lease_waiters
                    and self._lease_holder_id is None
                    and self._commit_gate_holder_id is None
                ):
                    tid = self._barrier_lease_waiters.popleft()
                    traj = self._active_trajectories.get(tid)
                    if traj is not None and traj.waiting_for_barrier_step is not None:
                        progressed = True
                        self._enter_immediate_barrier(traj)
                        break

                if self._lease_holder_id is None:
                    while self._step_lease_waiters:
                        tid = self._step_lease_waiters.popleft()
                        traj = self._active_trajectories.get(tid)
                        if (
                            traj is not None
                            and traj.in_flight_step is None
                            and traj.remaining_steps
                        ):
                            progressed = True
                            self._schedule_next_step_or_wait(traj)

                if not progressed:
                    break
        finally:
            self._is_waking_waiters = False

    def _assemble_context_blocks(self, traj: _ActiveTrajectory) -> tuple[EventTokenBlock, ...]:
        base_len = self._history_length_at_version[traj.snapshot_version]
        return tuple(self._committed_history_blocks[:base_len]) + tuple(traj.local_blocks)

    def _record_executed_step_footprint(
        self, traj: _ActiveTrajectory, step: _PlannedStepExecution
    ) -> None:
        bp = step.blueprint
        raw_step_tokens = bp.output_generation_tokens + bp.input_observation_tokens
        compressed_tokens = min(
            self._config.validator.footprint_max_tokens_per_step,
            max(
                12,
                int(
                    round(
                        self._config.validator.footprint_token_compression_ratio * raw_step_tokens
                    )
                ),
            ),
        )
        traj.executed_step_records.append(
            _ExecutedStepFootprintRecord(
                source_arrival_id=step.source_arrival_id,
                step_index=bp.step_index,
                is_write_step=bp.is_write_step,
                explicit_read_slots=bp.explicit_read_slots,
                implicit_read_slots=bp.implicit_read_slots,
                explicit_write_slots=bp.explicit_write_slots,
                implicit_write_slots=bp.implicit_write_slots,
                compressed_footprint_tokens=compressed_tokens,
                raw_step_tokens=raw_step_tokens,
            )
        )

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
        response_seconds_list: list[float] = []
        extra_wait_seconds_list: list[float] = []
        interactive_responses: list[float] = []
        ideal_compute_total = 0.0
        ideal_usd_total = 0.0

        for arrival in self._workload.arrivals:
            commit_time = self._arrival_commit_times[arrival.arrival_id]
            response_s = max(0.0, commit_time - arrival.arrival_time_seconds)
            extra_wait_s = max(0.0, response_s - arrival.standalone_latency_seconds)

            response_seconds_list.append(response_s)
            extra_wait_seconds_list.append(extra_wait_s)
            normalized_latencies.append(response_s / arrival.standalone_latency_seconds)
            is_lightweight_turn = (
                not arrival.is_revision and arrival.tool_call_count <= 1
            ) or arrival.is_full_cancellation
            if is_lightweight_turn:
                interactive_responses.append(response_s)

            ideal_compute_total += arrival.standalone_compute_cost
            ideal_usd_total += arrival.standalone_cost_usd

        if not interactive_responses and self._workload.arrivals:
            min_tools = min(a.tool_call_count for a in self._workload.arrivals)
            interactive_responses = [
                max(0.0, self._arrival_commit_times[a.arrival_id] - a.arrival_time_seconds)
                for a in self._workload.arrivals
                if a.tool_call_count == min_tools
            ]

        total_compute_cost = self._total_oracle_compute_cost + self._total_validator_compute_cost
        total_cost_usd = self._total_oracle_cost_usd + self._total_validator_cost_usd
        wasted_cost_usd = max(0.0, total_cost_usd - ideal_usd_total)

        mean_latency_amp = float(np.mean(normalized_latencies)) if normalized_latencies else 1.0
        p95_latency_amp = (
            float(np.percentile(normalized_latencies, 95)) if normalized_latencies else 1.0
        )
        mean_response_s = float(np.mean(response_seconds_list)) if response_seconds_list else 0.0
        mean_extra_wait_s = (
            float(np.mean(extra_wait_seconds_list)) if extra_wait_seconds_list else 0.0
        )
        p95_extra_wait_s = (
            float(np.percentile(extra_wait_seconds_list, 95)) if extra_wait_seconds_list else 0.0
        )
        interactive_resp_s = float(np.mean(interactive_responses)) if interactive_responses else 0.0
        cost_amp = total_compute_cost / max(1e-9, ideal_compute_total)

        superseded_effect_ids: set[int] = set(self._verifier.direct_superseded_effect_ids)
        for arrival in self._workload.arrivals:
            if arrival.revision_target_arrival_id is not None:
                target_id = arrival.revision_target_arrival_id
                target_commit_time = self._arrival_commit_times[target_id]
                if arrival.arrival_time_seconds < target_commit_time:
                    superseded_effect_ids.update(
                        self._verifier.old_intent_released_effects_for_arrival(target_id)
                    )

        return EpisodeMetrics(
            strategy_label=self._strategy_label,
            trial_index=self._trial_index,
            episode_seed=self._workload.episode_seed,
            mean_latency_amplification=mean_latency_amp,
            serializability_violation_rate=self._verifier.serializability_violation_rate,
            leaked_effect_count=self._verifier.leaked_effect_count,
            compute_cost_amplification=cost_amp,
            mean_response_seconds=mean_response_s,
            mean_extra_wait_seconds=mean_extra_wait_s,
            p95_extra_wait_seconds=p95_extra_wait_s,
            interactive_response_seconds=interactive_resp_s,
            total_cost_usd=total_cost_usd,
            ideal_cost_usd=ideal_usd_total,
            wasted_cost_usd=wasted_cost_usd,
            validator_cost_usd=self._total_validator_cost_usd,
            empirical_pairwise_conflict_rate=self._workload.empirical_pairwise_conflict_rate,
            initial_resource_count=self._workload.initial_resource_count,
            evolved_resource_count=self._workload.evolved_resource_count,
            total_arrivals=len(self._workload.arrivals),
            total_commits=len(self._verifier.commits),
            inconsistent_commit_count=self._verifier.inconsistent_commit_count,
            total_released_effect_count=self._verifier.total_released_effect_count,
            unretracted_superseded_effect_count=len(superseded_effect_ids),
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
