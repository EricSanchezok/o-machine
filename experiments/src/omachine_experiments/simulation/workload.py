"""Continuous probabilistic Common-Random-Numbers (CRN) ReAct workload generator.

Pre-samples an immutable `EpisodeWorkload` from an isolated RNG stream so every compared
strategy in Table 1 and every Section 5.3 ablation runs on bit-identical arrival timestamps,
latent task complexities, tool-call sequences, coupled reasoning tokens, Zipfian state-slot
dependencies, and continuous mid-flight revisions.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, replace
from enum import StrEnum

import numpy as np

from omachine_experiments.config import SimulationExperimentConfig
from omachine_experiments.distributions import (
    sample_float_from_normal_copula,
    sample_int_from_normal_copula,
    sample_unique_slot_indices,
)
from omachine_experiments.simulation.prefix_cache import compute_standalone_reference

_PRIVATE_SLOT_NAMESPACE_OFFSET = 100_000
_REVISION_POLICY_SLOT_OFFSET = 1_000_000


class EffectTiming(StrEnum):
    """External effect classification partitioning A = A_def U A_imm (plus read-only a = empty)."""

    READ_ONLY = "read_only"
    DEFERRABLE = "deferrable"
    IMMEDIATE = "immediate"


@dataclass(frozen=True)
class StepBlueprint:
    """Pre-sampled physical specification of one ReAct step inside a task."""

    step_index: int
    thinking_duration_seconds: float
    input_observation_tokens: int
    output_generation_tokens: int
    tool_duration_seconds: float
    effect_timing: EffectTiming

    explicit_read_slots: frozenset[int]
    explicit_write_slots: frozenset[int]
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
    """One incoming event `(x_i, t_i)` with its continuous ReAct program and standalone baselines."""

    arrival_id: int
    arrival_time_seconds: float
    arrival_input_tokens: int
    tool_call_count: int

    # None for independent tasks; continuous severity beta in (0, 1] for mid-flight revisions
    # (beta == 1.0 denotes full cancellation; 0 < beta < 1 denotes partial/major modification).
    revision_invalidation_ratio: float | None
    revision_target_arrival_id: int | None
    revision_policy_slot: int | None

    # Steps executed when this arrival runs standalone on its own trajectory.
    steps: tuple[StepBlueprint, ...]

    # Adaptation/confirmation suffix steps appended when coalesced in place into its target.
    coalesced_suffix_steps: tuple[StepBlueprint, ...]

    # Exact contention-free standalone latency (s), Eq. (1) cost units, and USD ($) cost.
    standalone_latency_seconds: float
    standalone_compute_cost: float
    standalone_cost_usd: float

    @property
    def is_revision(self) -> bool:
        return self.revision_target_arrival_id is not None

    @property
    def is_full_cancellation(self) -> bool:
        return (
            self.revision_invalidation_ratio is not None
            and self.revision_invalidation_ratio >= 0.999
        )


@dataclass(frozen=True)
class EpisodeWorkload:
    """Complete pre-sampled arrival stream shared across all strategies in one CRN trial."""

    episode_seed: int
    initial_history_tokens: int
    arrivals: tuple[TaskArrival, ...]
    empirical_pairwise_conflict_rate: float

    def arrival_by_id(self, arrival_id: int) -> TaskArrival:
        return self.arrivals[arrival_id]


def generate_episode_workload(
    config: SimulationExperimentConfig,
    episode_seed: int,
) -> EpisodeWorkload:
    """Sample a reproducible continuous EpisodeWorkload using an isolated numpy RNG stream."""
    config.validate()
    rng = np.random.default_rng(episode_seed)

    arrivals: list[TaskArrival] = []
    revised_target_ids: set[int] = set()
    current_time = 0.0

    for arrival_id in range(config.arrival_stream.arrival_count):
        if arrival_id > 0:
            gap_seconds = max(0.0, config.arrival_stream.inter_arrival_seconds.sample_float(rng))
            current_time += gap_seconds

        # Any prior independent task with remaining active execution window at `current_time`
        # is continuously eligible for revision, weighted by its remaining active duration.
        candidates: list[TaskArrival] = []
        candidate_weights: list[float] = []
        for prior in arrivals:
            if prior.is_revision or prior.arrival_id in revised_target_ids:
                continue
            # Require at least 1 tool step or >5s remaining window to represent an in-flight task.
            end_time = prior.arrival_time_seconds + prior.standalone_latency_seconds
            remaining = end_time - current_time
            if prior.arrival_time_seconds < current_time and remaining > 1.0:
                weight = remaining * (1.0 + 0.5 * prior.tool_call_count)
                candidates.append(prior)
                candidate_weights.append(weight)

        should_revise = (
            bool(candidates)
            and config.arrival_stream.mid_flight_revision_probability > 0.0
            and float(rng.random()) < config.arrival_stream.mid_flight_revision_probability
        )

        if should_revise:
            probs = np.asarray(candidate_weights, dtype=np.float64)
            probs /= np.sum(probs)
            chosen_idx = int(rng.choice(len(candidates), p=probs))
            target = candidates[chosen_idx]
            revision_arrival, updated_target = _build_revision_arrival_and_bind_target(
                arrival_id=arrival_id,
                arrival_time_seconds=current_time,
                target_arrival=target,
                config=config,
                rng=rng,
            )
            arrivals[target.arrival_id] = updated_target
            revised_target_ids.add(target.arrival_id)
            arrivals.append(revision_arrival)
        else:
            arrivals.append(
                _build_independent_arrival(
                    arrival_id=arrival_id,
                    arrival_time_seconds=current_time,
                    config=config,
                    rng=rng,
                )
            )

    empirical_conflict = _compute_empirical_pairwise_conflict_rate(arrivals)
    return EpisodeWorkload(
        episode_seed=episode_seed,
        initial_history_tokens=config.pricing.initial_history_tokens,
        arrivals=tuple(arrivals),
        empirical_pairwise_conflict_rate=empirical_conflict,
    )


# ============================================================================
# Continuous ReAct Task & Revision Builders
# ============================================================================


def _sample_coupled_output_tokens(
    thinking_seconds: float,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> int:
    """Couple generated reasoning + output tokens physically to LLM generation duration."""
    sigma = config.pricing.output_token_rate_jitter_sigma
    if sigma > 0.0:
        jitter = math.exp(sigma * float(rng.standard_normal()) - 0.5 * sigma * sigma)
    else:
        jitter = 1.0
    expected_tokens = thinking_seconds * config.pricing.decode_tokens_per_second * jitter
    return max(16, int(round(expected_tokens)))


def _positional_immediate_probabilities(
    tool_step_count: int,
    mean_immediate_fraction: float,
    tilt_kappa: float,
) -> list[float]:
    """Compute smooth per-tool-step immediate-write probabilities preserving mean `p_imm`."""
    if tool_step_count <= 0 or mean_immediate_fraction <= 0.0:
        return [0.0] * max(0, tool_step_count)
    if mean_immediate_fraction >= 1.0:
        return [1.0] * tool_step_count
    if abs(tilt_kappa) < 1e-9 or tool_step_count == 1:
        return [mean_immediate_fraction] * tool_step_count

    raw_weights: list[float] = []
    for idx in range(tool_step_count):
        u = (idx + 0.5) / tool_step_count
        if tilt_kappa >= 0.0:
            raw_weights.append(u**tilt_kappa)
        else:
            raw_weights.append((1.0 - u) ** abs(tilt_kappa))

    # Iterative water-filling normalization so probabilities lie in [0, 1] with exact mean `p_imm`.
    target_sum = mean_immediate_fraction * tool_step_count
    probs = [0.0] * tool_step_count
    active = list(range(tool_step_count))
    remaining_mass = target_sum

    while active and remaining_mass > 1e-12:
        weight_sum = sum(raw_weights[i] for i in active)
        if weight_sum <= 0.0:
            share = min(1.0, remaining_mass / len(active))
            for i in active:
                probs[i] = share
            break
        scale = remaining_mass / weight_sum
        clipped_any = False
        next_active: list[int] = []
        for i in active:
            candidate = raw_weights[i] * scale
            if candidate >= 1.0:
                probs[i] = 1.0
                remaining_mass -= 1.0
                clipped_any = True
            else:
                probs[i] = candidate
                next_active.append(i)
        if not clipped_any:
            break
        active = next_active

    return [min(1.0, max(0.0, p)) for p in probs]


def _build_independent_arrival(
    arrival_id: int,
    arrival_time_seconds: float,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> TaskArrival:
    task_cfg = config.task
    arrival_input_tokens = config.pricing.arrival_input_tokens.sample_int(rng, minimum=8)

    # Latent Gaussian complexity score z_task ~ N(0, 1) drives tool-call count M and (via alpha)
    # smoothly correlates per-step reasoning depth while keeping exact marginal distributions.
    z_task = float(rng.standard_normal())
    tool_calls = sample_int_from_normal_copula(
        task_cfg.tool_call_count,
        standard_normal_z=z_task,
        rng=rng,
        minimum=0,
    )
    alpha = task_cfg.complexity_thinking_correlation
    orth_scale = math.sqrt(max(0.0, 1.0 - alpha * alpha))

    imm_probs = _positional_immediate_probabilities(
        tool_step_count=tool_calls,
        mean_immediate_fraction=task_cfg.immediate_write_fraction,
        tilt_kappa=task_cfg.immediate_positional_tilt,
    )

    # Sample coherent task-level resource working set once per task from the Zipfian pool
    # so a multi-step task operates on its target topic/module rather than spraying random slots.
    task_read_pool, task_write_pool = _sample_task_working_set_slots(
        arrival_id=arrival_id,
        has_tools=tool_calls > 0,
        config=config,
        rng=rng,
    )

    steps: list[StepBlueprint] = []

    # 1. Execute `tool_calls` tool-invoking ReAct steps (Think -> Invoke Tool -> Observe).
    for step_idx in range(tool_calls):
        z_think = alpha * z_task + orth_scale * float(rng.standard_normal())
        think_s = max(
            0.05,
            sample_float_from_normal_copula(task_cfg.step_thinking_seconds, z_think, rng),
        )
        out_tokens = _sample_coupled_output_tokens(think_s, config, rng)
        tool_s = max(0.0, task_cfg.tool_execution_seconds.sample_float(rng))
        obs_tokens = task_cfg.tool_observation_tokens.sample_int(rng, minimum=16)

        if float(rng.random()) < task_cfg.write_effect_probability:
            effect_timing = (
                EffectTiming.IMMEDIATE
                if float(rng.random()) < imm_probs[step_idx]
                else EffectTiming.DEFERRABLE
            )
        else:
            effect_timing = EffectTiming.READ_ONLY

        exp_r, imp_r, exp_w, imp_w = _partition_step_working_set_slots(
            task_read_pool=task_read_pool,
            task_write_pool=task_write_pool,
            effect_timing=effect_timing,
            implicit_probability=config.state_contention.implicit_dependency_probability,
            rng=rng,
        )
        steps.append(
            StepBlueprint(
                step_index=step_idx,
                thinking_duration_seconds=think_s,
                input_observation_tokens=obs_tokens,
                output_generation_tokens=out_tokens,
                tool_duration_seconds=tool_s,
                effect_timing=effect_timing,
                explicit_read_slots=exp_r,
                explicit_write_slots=exp_w,
                implicit_read_slots=imp_r,
                implicit_write_slots=imp_w,
            )
        )

    # 2. Final tool-free ReAct synthesis / reply step (step_index == tool_calls).
    # For M == 0 tasks, this is the sole step (can still draw deep reasoning up to 600s!).
    z_final = alpha * z_task + orth_scale * float(rng.standard_normal())
    final_think_s = max(
        0.05,
        sample_float_from_normal_copula(task_cfg.step_thinking_seconds, z_final, rng),
    )
    final_out_tokens = _sample_coupled_output_tokens(final_think_s, config, rng)
    steps.append(
        StepBlueprint(
            step_index=tool_calls,
            thinking_duration_seconds=final_think_s,
            input_observation_tokens=0,
            output_generation_tokens=final_out_tokens,
            tool_duration_seconds=0.0,
            effect_timing=EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset(),
            explicit_write_slots=frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
        )
    )

    standalone_lat, standalone_units, standalone_usd = compute_standalone_reference(
        pricing_config=config.pricing,
        arrival_input_tokens=arrival_input_tokens,
        step_quadruples=[
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in steps
        ],
    )

    return TaskArrival(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        arrival_input_tokens=arrival_input_tokens,
        tool_call_count=tool_calls,
        revision_invalidation_ratio=None,
        revision_target_arrival_id=None,
        revision_policy_slot=None,
        steps=tuple(steps),
        coalesced_suffix_steps=(),
        standalone_latency_seconds=standalone_lat,
        standalone_compute_cost=standalone_units,
        standalone_cost_usd=standalone_usd,
    )


def _build_revision_arrival_and_bind_target(
    arrival_id: int,
    arrival_time_seconds: float,
    target_arrival: TaskArrival,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> tuple[TaskArrival, TaskArrival]:
    """Build a continuous-severity mid-flight revision `beta in (0, 1]` and bind `target_arrival`."""
    policy_slot = _REVISION_POLICY_SLOT_OFFSET + target_arrival.arrival_id

    # Target task implicitly depends on `policy_slot` so Definition 1 detects uncoalesced ordering!
    updated_target_steps = tuple(
        replace(step, implicit_read_slots=step.implicit_read_slots | frozenset({policy_slot}))
        for step in target_arrival.steps
    )
    updated_target = replace(target_arrival, steps=updated_target_steps)

    invalidation_beta = min(
        1.0,
        max(0.05, config.arrival_stream.revision_invalidation_ratio.sample_float(rng)),
    )
    is_cancel = invalidation_beta >= 0.999
    arrival_input_tokens = config.pricing.arrival_input_tokens.sample_int(rng, minimum=8)

    # Quick acknowledgment / adaptation thinking draw (drawn from lower quantile of unified model).
    ack_think_s = max(
        0.2,
        sample_float_from_normal_copula(config.task.step_thinking_seconds, -0.75, rng),
    )
    ack_out_tokens = _sample_coupled_output_tokens(ack_think_s, config, rng)

    coalesced_suffix: list[StepBlueprint] = []
    standalone_steps: list[StepBlueprint] = []

    if is_cancel:
        # Full cancellation (beta == 1.0): 1 brief confirmation step updating `policy_slot`.
        cancel_step = StepBlueprint(
            step_index=0,
            thinking_duration_seconds=ack_think_s,
            input_observation_tokens=0,
            output_generation_tokens=ack_out_tokens,
            tool_duration_seconds=0.0,
            effect_timing=EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset(),
            explicit_write_slots=frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset({policy_slot}),
        )
        coalesced_suffix.append(cancel_step)
        standalone_steps.append(replace(cancel_step, effect_timing=EffectTiming.DEFERRABLE))
    else:
        # Partial/major intent modification (0 < beta < 1):
        target_exp_w = frozenset().union(*(s.explicit_write_slots for s in target_arrival.steps))
        target_imp_w = frozenset().union(*(s.implicit_write_slots for s in target_arrival.steps))
        adapt_tools = config.arrival_stream.revision_adaptation_tool_calls.sample_int(
            rng, minimum=0
        )

        for idx in range(adapt_tools):
            t_think = max(
                0.2,
                sample_float_from_normal_copula(config.task.step_thinking_seconds, -0.4, rng),
            )
            t_out = _sample_coupled_output_tokens(t_think, config, rng)
            t_tool = max(0.0, config.task.tool_execution_seconds.sample_float(rng))
            t_obs = config.task.tool_observation_tokens.sample_int(rng, minimum=16)
            coalesced_suffix.append(
                StepBlueprint(
                    step_index=idx,
                    thinking_duration_seconds=t_think,
                    input_observation_tokens=t_obs,
                    output_generation_tokens=t_out,
                    tool_duration_seconds=t_tool,
                    effect_timing=EffectTiming.DEFERRABLE,
                    explicit_read_slots=frozenset(),
                    explicit_write_slots=target_exp_w,
                    implicit_read_slots=frozenset(),
                    implicit_write_slots=target_imp_w | frozenset({policy_slot}),
                )
            )

        # Final synthesis/update turn of the coalesced revision:
        coalesced_suffix.append(
            StepBlueprint(
                step_index=adapt_tools,
                thinking_duration_seconds=ack_think_s,
                input_observation_tokens=0,
                output_generation_tokens=ack_out_tokens,
                tool_duration_seconds=0.0,
                effect_timing=EffectTiming.DEFERRABLE
                if (target_exp_w or target_imp_w)
                else EffectTiming.READ_ONLY,
                explicit_read_slots=frozenset(),
                explicit_write_slots=target_exp_w,
                implicit_read_slots=frozenset(),
                implicit_write_slots=target_imp_w | frozenset({policy_slot}),
            )
        )

        # If NOT coalesced into `target_arrival`, a standalone revision must perform the
        # modified work itself on the target's state slots plus `policy_slot` (work conservation).
        for idx, orig in enumerate(target_arrival.steps):
            standalone_steps.append(
                StepBlueprint(
                    step_index=idx,
                    thinking_duration_seconds=orig.thinking_duration_seconds,
                    input_observation_tokens=orig.input_observation_tokens,
                    output_generation_tokens=orig.output_generation_tokens,
                    tool_duration_seconds=orig.tool_duration_seconds,
                    effect_timing=(
                        EffectTiming.DEFERRABLE
                        if orig.effect_timing == EffectTiming.IMMEDIATE
                        else orig.effect_timing
                    ),
                    explicit_read_slots=orig.explicit_read_slots,
                    explicit_write_slots=orig.explicit_write_slots,
                    implicit_read_slots=orig.implicit_read_slots,
                    implicit_write_slots=orig.implicit_write_slots | frozenset({policy_slot}),
                )
            )

    standalone_lat, standalone_units, standalone_usd = compute_standalone_reference(
        pricing_config=config.pricing,
        arrival_input_tokens=arrival_input_tokens,
        step_quadruples=[
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in standalone_steps
        ],
    )

    revision_arrival = TaskArrival(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        arrival_input_tokens=arrival_input_tokens,
        tool_call_count=len(coalesced_suffix) - 1,
        revision_invalidation_ratio=invalidation_beta,
        revision_target_arrival_id=target_arrival.arrival_id,
        revision_policy_slot=policy_slot,
        steps=tuple(standalone_steps),
        coalesced_suffix_steps=tuple(coalesced_suffix),
        standalone_latency_seconds=standalone_lat,
        standalone_compute_cost=standalone_units,
        standalone_cost_usd=standalone_usd,
    )
    return revision_arrival, updated_target


def _sample_task_working_set_slots(
    arrival_id: int,
    has_tools: bool,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> tuple[tuple[int, ...], tuple[int, ...]]:
    """Sample a coherent task-level working set of state slots from the Zipfian resource pool."""
    if not has_tools:
        return (), ()
    read_count = config.task.read_slots_per_tool_step.sample_int(rng, minimum=0)
    write_count = config.task.write_slots_per_write_step.sample_int(rng, minimum=1)
    pool_size = max(read_count, write_count)
    if pool_size <= 0:
        return (), ()

    if config.state_contention.force_disjoint_private_slots:
        private_slot = _PRIVATE_SLOT_NAMESPACE_OFFSET + arrival_id
        return ((private_slot,) if read_count > 0 else ()), (
            (private_slot,) if write_count > 0 else ()
        )

    sampled = sample_unique_slot_indices(
        rng=rng,
        total_slots=config.state_contention.total_state_slots,
        sample_count=pool_size,
        zipf_exponent=config.state_contention.slot_access_skew_zipf_exponent,
    )
    return sampled[:read_count], sampled[:write_count]


def _partition_step_working_set_slots(
    task_read_pool: tuple[int, ...],
    task_write_pool: tuple[int, ...],
    effect_timing: EffectTiming,
    implicit_probability: float,
    rng: np.random.Generator,
) -> tuple[frozenset[int], frozenset[int], frozenset[int], frozenset[int]]:
    """Partition a step's working-set reads and writes into explicit vs. implicit dependencies."""
    raw_reads = task_read_pool
    raw_writes = () if effect_timing == EffectTiming.READ_ONLY else task_write_pool
    exp_reads, imp_reads = _partition_explicit_vs_implicit(raw_reads, implicit_probability, rng)
    exp_writes, imp_writes = _partition_explicit_vs_implicit(raw_writes, implicit_probability, rng)
    return exp_reads, imp_reads, exp_writes, imp_writes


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


def _compute_empirical_pairwise_conflict_rate(arrivals: list[TaskArrival]) -> float:
    """Compute exact ground-truth pairwise state-conflict fraction among independent tasks."""
    independent = [a for a in arrivals if not a.is_revision]
    if len(independent) < 2:
        return 0.0

    footprints: list[tuple[frozenset[int], frozenset[int]]] = []
    for arr in independent:
        reads = frozenset().union(*(s.all_read_slots for s in arr.steps))
        writes = frozenset().union(*(s.all_write_slots for s in arr.steps))
        footprints.append((reads, writes))

    conflict_pairs = 0
    total_pairs = 0
    for i in range(len(footprints)):
        r_i, w_i = footprints[i]
        rw_i = r_i | w_i
        for j in range(i + 1, len(footprints)):
            r_j, w_j = footprints[j]
            total_pairs += 1
            if (w_i & (r_j | w_j)) or (w_j & rw_i):
                conflict_pairs += 1

    return conflict_pairs / max(1, total_pairs)
