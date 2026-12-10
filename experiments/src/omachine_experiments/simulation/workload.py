"""Common-Random-Numbers (CRN) stochastic workload generator.

Pre-samples a complete, immutable EpisodeWorkload from an isolated RNG stream so every
concurrency strategy in Table 1 and every Section 5.3 ablation runs on bit-identical
arrival streams, token volumes, step durations, state-slot dependencies, and revisions.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, replace
from enum import StrEnum

import numpy as np

from omachine_experiments.config import (
    ImmediateStepPlacement,
    SimulationExperimentConfig,
    TaskProfileConfig,
)
from omachine_experiments.distributions import sample_unique_slot_indices
from omachine_experiments.simulation.prefix_cache import compute_standalone_reference

# Reserved slot index namespace boundaries so private slots, shared slots, and revision
# intent-control slots never collide accidentally.
_PRIVATE_SLOT_NAMESPACE_OFFSET = 100_000
_REVISION_POLICY_SLOT_OFFSET = 1_000_000


class EffectTiming(StrEnum):
    """External effect classification partitioning A = A_def U A_imm (plus read-only a = empty)."""

    READ_ONLY = "read_only"
    DEFERRABLE = "deferrable"
    IMMEDIATE = "immediate"


class RevisionMode(StrEnum):
    """Whether an arrival is independent, modifies an active task in place, or cancels it."""

    NONE = "none"
    MODIFY_IN_PLACE = "modify_in_place"
    CANCEL_TARGET = "cancel_target"


@dataclass(frozen=True)
class StepBlueprint:
    """Pre-sampled deterministic specification of one ReAct step inside a task."""

    step_index: int
    thinking_duration_seconds: float
    input_observation_tokens: int
    output_generation_tokens: int
    tool_duration_seconds: float
    effect_timing: EffectTiming

    # Explicit resource keys recorded in sandbox footprints R_u^res / W_u^res (visible to Tier 1).
    explicit_read_slots: frozenset[int]
    explicit_write_slots: frozenset[int]

    # Implicit semantic dependencies omitted from structured keys (bypass Tier 1 -> Tier 2).
    implicit_read_slots: frozenset[int]
    implicit_write_slots: frozenset[int]

    @property
    def all_read_slots(self) -> frozenset[int]:
        return self.explicit_read_slots | self.implicit_read_slots

    @property
    def all_write_slots(self) -> frozenset[int]:
        return self.explicit_write_slots | self.implicit_write_slots

    @property
    def is_write_step(self) -> bool:
        return self.effect_timing != EffectTiming.READ_ONLY


@dataclass(frozen=True)
class TaskArrival:
    """One pre-sampled incoming event (x_i, t_i) with its multi-step program and ideal metrics."""

    arrival_id: int
    arrival_time_seconds: float
    arrival_input_tokens: int
    is_long_task: bool

    revision_mode: RevisionMode
    revision_target_arrival_id: int | None
    revision_policy_slot: int | None

    # Steps executed when this arrival runs normally on its own.
    steps: tuple[StepBlueprint, ...]

    # Steps appended when this arrival coalesces in place into its revision target.
    # For CANCEL_TARGET, this is empty (pruning buffered effects completes the cancellation).
    coalesced_suffix_steps: tuple[StepBlueprint, ...]

    # Exact contention-free standalone latency (tau_i) and compute cost C_ideal(x_i).
    standalone_latency_seconds: float
    standalone_compute_cost: float

    @property
    def is_revision(self) -> bool:
        return self.revision_mode != RevisionMode.NONE


@dataclass(frozen=True)
class EpisodeWorkload:
    """Complete pre-sampled arrival stream shared across all strategies in one CRN trial."""

    episode_seed: int
    initial_history_tokens: int
    arrivals: tuple[TaskArrival, ...]

    def arrival_by_id(self, arrival_id: int) -> TaskArrival:
        return self.arrivals[arrival_id]


def generate_episode_workload(
    config: SimulationExperimentConfig,
    episode_seed: int,
) -> EpisodeWorkload:
    """Sample a reproducible EpisodeWorkload using an isolated numpy RNG stream."""
    config.validate()
    rng = np.random.default_rng(episode_seed)

    if config.arrival_stream.force_orthogonal_interleaving_pattern:
        arrivals = _generate_orthogonal_interleaving_arrivals(config, rng)
    elif config.arrival_stream.force_single_target_revision_pattern:
        arrivals = _generate_single_target_revision_arrivals(config, rng)
    else:
        arrivals = _generate_general_stochastic_arrivals(config, rng)

    return EpisodeWorkload(
        episode_seed=episode_seed,
        initial_history_tokens=config.prefix_cache_cost.initial_history_tokens,
        arrivals=tuple(arrivals),
    )


# ============================================================================
# Stream Generators for General Stochastic & Structured Paper Regimes
# ============================================================================


def _generate_orthogonal_interleaving_arrivals(
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> list[TaskArrival]:
    """Regime 1 / Proposition 3 pattern: one long task at t=0 + K orthogonal brief arrivals."""
    arrivals: list[TaskArrival] = []
    arrival_count = config.arrival_stream.arrival_count

    # Arrival 0: long deferrable task on strictly private slot namespace.
    long_arrival = _build_independent_arrival(
        arrival_id=0,
        arrival_time_seconds=0.0,
        is_long_task=True,
        profile=config.long_task_profile,
        config=config,
        rng=rng,
        force_disjoint_private_slots=True,
    )
    arrivals.append(long_arrival)

    current_time = 0.0
    for arrival_id in range(1, arrival_count):
        gap_seconds = max(0.0, config.arrival_stream.inter_arrival_seconds.sample_float(rng))
        current_time += gap_seconds
        brief_arrival = _build_independent_arrival(
            arrival_id=arrival_id,
            arrival_time_seconds=current_time,
            is_long_task=False,
            profile=config.short_task_profile,
            config=config,
            rng=rng,
            force_disjoint_private_slots=True,
        )
        arrivals.append(brief_arrival)

    return arrivals


def _generate_single_target_revision_arrivals(
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> list[TaskArrival]:
    """Regime 2 pattern: one long task at t=0 interrupted at progress fraction f by a revision."""
    arrivals: list[TaskArrival] = []
    arrival_count = config.arrival_stream.arrival_count

    long_target = _build_independent_arrival(
        arrival_id=0,
        arrival_time_seconds=0.0,
        is_long_task=True,
        profile=config.long_task_profile,
        config=config,
        rng=rng,
        force_disjoint_private_slots=True,
    )
    arrivals.append(long_target)

    if arrival_count >= 2:
        progress_fraction = max(
            0.05,
            min(
                0.95,
                config.arrival_stream.revision_arrival_progress_ratio.sample_float(rng),
            ),
        )
        revision_time = progress_fraction * long_target.standalone_latency_seconds
        revision_arrival, updated_target = _build_revision_arrival_and_bind_target(
            arrival_id=1,
            arrival_time_seconds=revision_time,
            target_arrival=long_target,
            config=config,
            rng=rng,
        )
        arrivals[0] = updated_target
        arrivals.append(revision_arrival)

        current_time = 0.0
        for arrival_id in range(2, arrival_count):
            gap_seconds = max(0.0, config.arrival_stream.inter_arrival_seconds.sample_float(rng))
            current_time += gap_seconds
            extra_arrival = _build_independent_arrival(
                arrival_id=arrival_id,
                arrival_time_seconds=current_time,
                is_long_task=False,
                profile=config.short_task_profile,
                config=config,
                rng=rng,
                force_disjoint_private_slots=True,
            )
            arrivals.append(extra_arrival)

    return _sort_and_reindex_arrivals(arrivals)


def _generate_general_stochastic_arrivals(
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> list[TaskArrival]:
    """General parameterized arrival stream supporting mixed long/short tasks, conflicts, and revisions."""
    arrivals: list[TaskArrival] = []
    already_revised_targets: set[int] = set()
    current_time = 0.0

    for arrival_id in range(config.arrival_stream.arrival_count):
        if arrival_id > 0:
            gap_seconds = max(0.0, config.arrival_stream.inter_arrival_seconds.sample_float(rng))
            current_time += gap_seconds

        # Find earlier multi-step tasks likely still in-flight at `current_time`.
        eligible_targets = [
            prior
            for prior in arrivals
            if prior.is_long_task
            and not prior.is_revision
            and prior.arrival_id not in already_revised_targets
            and prior.arrival_time_seconds
            < current_time
            < prior.arrival_time_seconds + prior.standalone_latency_seconds
        ]

        should_revise = (
            bool(eligible_targets)
            and config.arrival_stream.mid_flight_revision_probability > 0.0
            and float(rng.random()) < config.arrival_stream.mid_flight_revision_probability
        )

        if should_revise:
            target_index = int(rng.integers(0, len(eligible_targets)))
            target = eligible_targets[target_index]
            revision_arrival, updated_target = _build_revision_arrival_and_bind_target(
                arrival_id=arrival_id,
                arrival_time_seconds=current_time,
                target_arrival=target,
                config=config,
                rng=rng,
            )
            arrivals[target.arrival_id] = updated_target
            already_revised_targets.add(target.arrival_id)
            arrivals.append(revision_arrival)
        else:
            is_long_task = float(rng.random()) < config.arrival_stream.long_task_probability
            profile = config.long_task_profile if is_long_task else config.short_task_profile
            arrivals.append(
                _build_independent_arrival(
                    arrival_id=arrival_id,
                    arrival_time_seconds=current_time,
                    is_long_task=is_long_task,
                    profile=profile,
                    config=config,
                    rng=rng,
                    force_disjoint_private_slots=False,
                )
            )

    return arrivals


# ============================================================================
# Task & Step Blueprint Builders
# ============================================================================


def _build_independent_arrival(
    arrival_id: int,
    arrival_time_seconds: float,
    is_long_task: bool,
    profile: TaskProfileConfig,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
    force_disjoint_private_slots: bool,
) -> TaskArrival:
    arrival_input_tokens = config.prefix_cache_cost.arrival_input_tokens.sample_int(rng, minimum=1)
    step_count = profile.step_count.sample_int(rng, minimum=1)
    effect_timings = _sample_step_effect_timings(step_count=step_count, profile=profile, rng=rng)

    # Determine calibrated shared-vs-private slot mode once per arrival when p_conf is configured.
    use_shared_conflict_slot = False
    if (
        not force_disjoint_private_slots
        and config.state_contention.explicit_pairwise_conflict_probability is not None
    ):
        p_conf = config.state_contention.explicit_pairwise_conflict_probability
        use_shared_conflict_slot = float(rng.random()) < math.sqrt(p_conf)

    steps: list[StepBlueprint] = []
    for step_index in range(step_count):
        effect_timing = effect_timings[step_index]
        explicit_reads, implicit_reads, explicit_writes, implicit_writes = _sample_step_slots(
            arrival_id=arrival_id,
            effect_timing=effect_timing,
            profile=profile,
            config=config,
            rng=rng,
            force_disjoint_private_slots=force_disjoint_private_slots,
            use_shared_conflict_slot=use_shared_conflict_slot,
        )
        steps.append(
            StepBlueprint(
                step_index=step_index,
                thinking_duration_seconds=max(
                    1e-4, profile.thinking_duration_seconds.sample_float(rng)
                ),
                input_observation_tokens=profile.step_input_tokens.sample_int(rng, minimum=1),
                output_generation_tokens=profile.step_output_tokens.sample_int(rng, minimum=1),
                tool_duration_seconds=max(0.0, profile.tool_duration_seconds.sample_float(rng)),
                effect_timing=effect_timing,
                explicit_read_slots=explicit_reads,
                explicit_write_slots=explicit_writes,
                implicit_read_slots=implicit_reads,
                implicit_write_slots=implicit_writes,
            )
        )

    standalone_latency, standalone_cost = compute_standalone_reference(
        cost_config=config.prefix_cache_cost,
        arrival_input_tokens=arrival_input_tokens,
        step_triples=[
            (
                step.input_observation_tokens,
                step.output_generation_tokens,
                step.thinking_duration_seconds,
                step.tool_duration_seconds,
            )
            for step in steps
        ],
    )

    return TaskArrival(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        arrival_input_tokens=arrival_input_tokens,
        is_long_task=is_long_task,
        revision_mode=RevisionMode.NONE,
        revision_target_arrival_id=None,
        revision_policy_slot=None,
        steps=tuple(steps),
        coalesced_suffix_steps=(),
        standalone_latency_seconds=standalone_latency,
        standalone_compute_cost=standalone_cost,
    )


def _build_revision_arrival_and_bind_target(
    arrival_id: int,
    arrival_time_seconds: float,
    target_arrival: TaskArrival,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> tuple[TaskArrival, TaskArrival]:
    """Create a mid-flight revision/cancellation arrival and attach a shared policy slot to its target."""
    policy_slot = _REVISION_POLICY_SLOT_OFFSET + target_arrival.arrival_id

    # Bind the target task's steps to implicitly read `policy_slot` so that if the revision
    # commits separately before the target commits, Definition 1 flags a genuine conflict!
    updated_target_steps = tuple(
        replace(step, implicit_read_slots=step.implicit_read_slots | frozenset({policy_slot}))
        for step in target_arrival.steps
    )
    updated_target = replace(target_arrival, steps=updated_target_steps)

    is_cancellation = float(rng.random()) < config.arrival_stream.full_cancellation_probability
    revision_mode = RevisionMode.CANCEL_TARGET if is_cancellation else RevisionMode.MODIFY_IN_PLACE
    arrival_input_tokens = config.prefix_cache_cost.arrival_input_tokens.sample_int(rng, minimum=1)

    # Standalone steps when the revision runs separately without coalescing into `target_arrival`.
    standalone_steps: list[StepBlueprint] = []
    if revision_mode == RevisionMode.CANCEL_TARGET:
        standalone_step_count = config.arrival_stream.standalone_revision_steps.sample_int(
            rng, minimum=1
        )
        for step_index in range(standalone_step_count):
            standalone_steps.append(
                StepBlueprint(
                    step_index=step_index,
                    thinking_duration_seconds=max(
                        1e-4, config.short_task_profile.thinking_duration_seconds.sample_float(rng)
                    ),
                    input_observation_tokens=config.short_task_profile.step_input_tokens.sample_int(
                        rng, minimum=1
                    ),
                    output_generation_tokens=config.short_task_profile.step_output_tokens.sample_int(
                        rng, minimum=1
                    ),
                    tool_duration_seconds=max(
                        0.0, config.short_task_profile.tool_duration_seconds.sample_float(rng)
                    ),
                    effect_timing=EffectTiming.DEFERRABLE,
                    explicit_read_slots=frozenset(),
                    explicit_write_slots=frozenset(),
                    implicit_read_slots=frozenset(),
                    implicit_write_slots=frozenset({policy_slot}),
                )
            )
    else:
        # MODIFY_IN_PLACE running standalone (without reusing target's draft) must execute the
        # full revised multi-step task itself on the target's state slots plus `policy_slot`.
        for idx, orig_step in enumerate(target_arrival.steps):
            standalone_steps.append(
                StepBlueprint(
                    step_index=idx,
                    thinking_duration_seconds=orig_step.thinking_duration_seconds,
                    input_observation_tokens=orig_step.input_observation_tokens,
                    output_generation_tokens=orig_step.output_generation_tokens,
                    tool_duration_seconds=orig_step.tool_duration_seconds,
                    effect_timing=(
                        EffectTiming.DEFERRABLE
                        if orig_step.effect_timing == EffectTiming.IMMEDIATE
                        else orig_step.effect_timing
                    ),
                    explicit_read_slots=orig_step.explicit_read_slots,
                    explicit_write_slots=orig_step.explicit_write_slots,
                    implicit_read_slots=orig_step.implicit_read_slots,
                    implicit_write_slots=orig_step.implicit_write_slots | frozenset({policy_slot}),
                )
            )

    # Suffix steps when coalesced in place into the target trajectory.
    coalesced_suffix: list[StepBlueprint] = []
    if revision_mode == RevisionMode.MODIFY_IN_PLACE:
        suffix_count = config.arrival_stream.coalesced_revision_suffix_steps.sample_int(
            rng, minimum=1
        )
        # Collect target write slots so revised suffix writes cleanly onto the revised intent.
        target_explicit_writes: set[int] = set()
        target_implicit_writes: set[int] = set()
        for step in target_arrival.steps:
            target_explicit_writes.update(step.explicit_write_slots)
            target_implicit_writes.update(step.implicit_write_slots)

        for suffix_index in range(suffix_count):
            coalesced_suffix.append(
                StepBlueprint(
                    step_index=suffix_index,
                    thinking_duration_seconds=max(
                        1e-4, config.short_task_profile.thinking_duration_seconds.sample_float(rng)
                    ),
                    input_observation_tokens=config.short_task_profile.step_input_tokens.sample_int(
                        rng, minimum=1
                    ),
                    output_generation_tokens=config.short_task_profile.step_output_tokens.sample_int(
                        rng, minimum=1
                    ),
                    tool_duration_seconds=max(
                        0.0, config.short_task_profile.tool_duration_seconds.sample_float(rng)
                    ),
                    effect_timing=EffectTiming.DEFERRABLE,
                    explicit_read_slots=frozenset(),
                    explicit_write_slots=frozenset(target_explicit_writes),
                    implicit_read_slots=frozenset(),
                    implicit_write_slots=frozenset(target_implicit_writes | {policy_slot}),
                )
            )
    else:
        # Cancellation requires one brief confirmation step (read-only) after pruning buffered effects.
        coalesced_suffix.append(
            StepBlueprint(
                step_index=0,
                thinking_duration_seconds=max(
                    1e-4, config.short_task_profile.thinking_duration_seconds.sample_float(rng)
                ),
                input_observation_tokens=config.short_task_profile.step_input_tokens.sample_int(
                    rng, minimum=1
                ),
                output_generation_tokens=config.short_task_profile.step_output_tokens.sample_int(
                    rng, minimum=1
                ),
                tool_duration_seconds=0.0,
                effect_timing=EffectTiming.READ_ONLY,
                explicit_read_slots=frozenset(),
                explicit_write_slots=frozenset(),
                implicit_read_slots=frozenset(),
                implicit_write_slots=frozenset({policy_slot}),
            )
        )

    standalone_latency, standalone_cost = compute_standalone_reference(
        cost_config=config.prefix_cache_cost,
        arrival_input_tokens=arrival_input_tokens,
        step_triples=[
            (
                step.input_observation_tokens,
                step.output_generation_tokens,
                step.thinking_duration_seconds,
                step.tool_duration_seconds,
            )
            for step in standalone_steps
        ],
    )

    revision_arrival = TaskArrival(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        arrival_input_tokens=arrival_input_tokens,
        is_long_task=False,
        revision_mode=revision_mode,
        revision_target_arrival_id=target_arrival.arrival_id,
        revision_policy_slot=policy_slot,
        steps=tuple(standalone_steps),
        coalesced_suffix_steps=tuple(coalesced_suffix),
        standalone_latency_seconds=standalone_latency,
        standalone_compute_cost=standalone_cost,
    )
    return revision_arrival, updated_target


def _sample_step_effect_timings(
    step_count: int,
    profile: TaskProfileConfig,
    rng: np.random.Generator,
) -> list[EffectTiming]:
    """Sample per-step effect timings respecting placement bias for immediate actions."""
    read_only_prob = profile.read_only_step_ratio
    deferrable_prob = profile.deferrable_write_ratio
    immediate_prob = profile.immediate_write_ratio

    if (
        profile.immediate_step_placement == ImmediateStepPlacement.FINAL_STEP
        and immediate_prob > 0.0
    ):
        # Non-final steps draw from read-only vs deferrable; final step becomes immediate with
        # probability scaled to match expected task-level immediate presence.
        non_imm_total = read_only_prob + deferrable_prob
        normalized_ro = (read_only_prob / non_imm_total) if non_imm_total > 0.0 else 0.0
        timings: list[EffectTiming] = []
        for idx in range(step_count):
            if idx == step_count - 1:
                timings.append(
                    EffectTiming.IMMEDIATE
                    if float(rng.random()) < immediate_prob
                    else (
                        EffectTiming.READ_ONLY
                        if float(rng.random()) < normalized_ro
                        else EffectTiming.DEFERRABLE
                    )
                )
            else:
                timings.append(
                    EffectTiming.READ_ONLY
                    if float(rng.random()) < normalized_ro
                    else EffectTiming.DEFERRABLE
                )
        return timings

    if (
        profile.immediate_step_placement == ImmediateStepPlacement.EARLY_STEPS
        and immediate_prob > 0.0
    ):
        half_point = max(1, step_count // 2)
        non_imm_total = read_only_prob + deferrable_prob
        normalized_ro = (read_only_prob / non_imm_total) if non_imm_total > 0.0 else 0.0
        boosted_imm = min(1.0, immediate_prob * 2.0)
        timings = []
        for idx in range(step_count):
            if idx < half_point and float(rng.random()) < boosted_imm:
                timings.append(EffectTiming.IMMEDIATE)
            else:
                timings.append(
                    EffectTiming.READ_ONLY
                    if float(rng.random()) < normalized_ro
                    else EffectTiming.DEFERRABLE
                )
        return timings

    # Default UNIFORM placement across all steps.
    timings = []
    for _ in range(step_count):
        draw = float(rng.random())
        if draw < read_only_prob:
            timings.append(EffectTiming.READ_ONLY)
        elif draw < read_only_prob + deferrable_prob:
            timings.append(EffectTiming.DEFERRABLE)
        else:
            timings.append(EffectTiming.IMMEDIATE)
    return timings


def _sample_step_slots(
    arrival_id: int,
    effect_timing: EffectTiming,
    profile: TaskProfileConfig,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
    force_disjoint_private_slots: bool,
    use_shared_conflict_slot: bool,
) -> tuple[frozenset[int], frozenset[int], frozenset[int], frozenset[int]]:
    """Sample explicit and implicit read/write state slots for one step."""
    read_count = profile.read_slots_per_step.sample_int(rng, minimum=0)
    write_count = (
        0
        if effect_timing == EffectTiming.READ_ONLY
        else profile.write_slots_per_step.sample_int(rng, minimum=1)
    )

    if force_disjoint_private_slots:
        private_slot = _PRIVATE_SLOT_NAMESPACE_OFFSET + arrival_id
        raw_reads = (private_slot,) if read_count > 0 else ()
        raw_writes = (private_slot,) if write_count > 0 else ()
    elif config.state_contention.explicit_pairwise_conflict_probability is not None:
        slot = 0 if use_shared_conflict_slot else (_PRIVATE_SLOT_NAMESPACE_OFFSET + arrival_id)
        raw_reads = (slot,) if read_count > 0 else ()
        raw_writes = (slot,) if write_count > 0 else ()
    else:
        total_slots = config.state_contention.total_state_slots
        zipf = config.state_contention.slot_access_skew_zipf_exponent
        raw_reads = sample_unique_slot_indices(rng, total_slots, read_count, zipf)
        raw_writes = sample_unique_slot_indices(rng, total_slots, write_count, zipf)

    implicit_prob = config.state_contention.implicit_dependency_probability
    explicit_reads, implicit_reads = _partition_explicit_vs_implicit(raw_reads, implicit_prob, rng)
    explicit_writes, implicit_writes = _partition_explicit_vs_implicit(
        raw_writes, implicit_prob, rng
    )
    return explicit_reads, implicit_reads, explicit_writes, implicit_writes


def _partition_explicit_vs_implicit(
    slots: tuple[int, ...],
    implicit_probability: float,
    rng: np.random.Generator,
) -> tuple[frozenset[int], frozenset[int]]:
    explicit: set[int] = set()
    implicit: set[int] = set()
    for slot in slots:
        if implicit_probability > 0.0 and float(rng.random()) < implicit_probability:
            implicit.add(slot)
        else:
            explicit.add(slot)
    return frozenset(explicit), frozenset(implicit)


def _sort_and_reindex_arrivals(arrivals: list[TaskArrival]) -> list[TaskArrival]:
    """Ensure arrivals are sorted chronologically while keeping revision_target_arrival_id consistent."""
    ordered = sorted(arrivals, key=lambda item: (item.arrival_time_seconds, item.arrival_id))
    id_map = {item.arrival_id: new_idx for new_idx, item in enumerate(ordered)}
    reindexed: list[TaskArrival] = []
    for new_idx, item in enumerate(ordered):
        new_target = (
            None
            if item.revision_target_arrival_id is None
            else id_map[item.revision_target_arrival_id]
        )
        reindexed.append(replace(item, arrival_id=new_idx, revision_target_arrival_id=new_target))
    return reindexed
