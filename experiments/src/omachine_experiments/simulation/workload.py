"""First-principles Common-Random-Numbers (CRN) ReAct workload generator.

Pre-samples an immutable `EpisodeWorkload` from an isolated RNG stream so every compared
strategy in Table 1 and every Section 5.3 ablation runs on bit-identical arrival timestamps,
sampled 8K-1M persistent context lengths, latent task complexities, coupled reasoning tokens,
organically growing Pitman-Yor / temporal-recency world resources on the semantic hypersphere
S^(d-1), and exposure-driven continuous mid-flight revisions.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, replace
from enum import StrEnum

import numpy as np

from omachine_experiments.config import SimulationExperimentConfig, StateContentionConfig
from omachine_experiments.distributions import (
    sample_float_from_normal_copula,
    sample_int_from_normal_copula,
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
    semantic_vector: tuple[float, ...]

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
    initial_resource_count: int
    evolved_resource_count: int
    arrivals: tuple[TaskArrival, ...]
    empirical_pairwise_conflict_rate: float

    def arrival_by_id(self, arrival_id: int) -> TaskArrival:
        return self.arrivals[arrival_id]


# ============================================================================
# Semantic Hypersphere S^(d-1) & Organically Evolving Pitman-Yor World
# ============================================================================


def _random_unit_vector(dim: int, rng: np.random.Generator) -> np.ndarray:
    """Draw a uniform random unit vector on the hypersphere S^(dim-1)."""
    vec = rng.standard_normal(dim)
    norm = float(np.linalg.norm(vec))
    if norm < 1e-12:
        fallback = np.zeros(dim, dtype=np.float64)
        fallback[0] = 1.0
        return fallback
    return (vec / norm).astype(np.float64)


def _rotate_unit_vector_to_cosine(
    base_vec: np.ndarray,
    target_cosine: float,
    rng: np.random.Generator,
) -> np.ndarray:
    """Rotate `base_vec` along a random orthogonal tangent direction to exact `target_cosine`."""
    c = min(1.0, max(-1.0, float(target_cosine)))
    raw = rng.standard_normal(base_vec.shape[0])
    tangent = raw - float(np.dot(raw, base_vec)) * base_vec
    t_norm = float(np.linalg.norm(tangent))
    if t_norm < 1e-12:
        return base_vec.copy()
    tangent /= t_norm
    rotated = c * base_vec + math.sqrt(max(0.0, 1.0 - c * c)) * tangent
    r_norm = float(np.linalg.norm(rotated))
    return (rotated / max(1e-12, r_norm)).astype(np.float64)


class _EvolvingResourceWorld:
    """Pitman-Yor / CRP + temporal-recency resource universe embedded on S^(d-1).

    Starts with `S(0)` pre-existing dormant workspace resources organized around latent topic
    clusters. As tasks execute, active resources accumulate Pitman-Yor preferential attachment
    plus exponential temporal recency, while innovation events either activate dormant workspace
    resources or spawn brand-new resources (`|S(t)|` grows naturally over the session).
    """

    def __init__(self, contention_cfg: StateContentionConfig, rng: np.random.Generator) -> None:
        self._cfg = contention_cfg
        self._dim = contention_cfg.semantic_embedding_dim
        seed_count = contention_cfg.initial_seed_resources.sample_int(rng, minimum=2)
        self.initial_resource_count = seed_count

        anchor_count = max(3, min(seed_count, int(round(math.sqrt(seed_count) * 1.6))))
        self._vectors: list[np.ndarray] = []
        for idx in range(seed_count):
            if (
                idx < anchor_count
                or float(rng.random()) >= contention_cfg.topic_cluster_concentration
            ):
                self._vectors.append(_random_unit_vector(self._dim, rng))
            else:
                parent_idx = int(rng.integers(0, len(self._vectors)))
                cos_sim = float(rng.uniform(0.55, 0.85))
                self._vectors.append(
                    _rotate_unit_vector_to_cosine(self._vectors[parent_idx], cos_sim, rng)
                )

        # Session access counts (0.0 = dormant pre-existing workspace resource, >0 = active in session).
        self._session_access_counts: list[float] = [0.0] * seed_count
        self._last_access_times: list[float] = [
            -contention_cfg.temporal_recency_half_life_seconds
        ] * seed_count
        self._dormant_seed_ids: list[int] = list(range(seed_count))

    @property
    def total_resource_count(self) -> int:
        return len(self._vectors)

    def sample_conversational_vector(self, rng: np.random.Generator) -> tuple[float, ...]:
        """Sample a semantic intent vector for a zero-tool conversational turn (M_i == 0)."""
        active_ids = [r for r, c in enumerate(self._session_access_counts) if c > 0.0]
        if active_ids and float(rng.random()) < 0.20 * self._cfg.topic_cluster_concentration:
            anchor_id = int(rng.choice(active_ids))
            cos_sim = float(rng.uniform(0.48, 0.74))
            vec = _rotate_unit_vector_to_cosine(self._vectors[anchor_id], cos_sim, rng)
            return tuple(float(x) for x in vec)
        return tuple(float(x) for x in _random_unit_vector(self._dim, rng))

    def _spawn_new_resource(
        self,
        arrival_time_seconds: float,
        rng: np.random.Generator,
        anchor_resource_id: int | None = None,
    ) -> int:
        new_id = len(self._vectors)
        active_ids = [r for r, c in enumerate(self._session_access_counts) if c > 0.0]
        if anchor_resource_id is not None:
            cos_sim = float(rng.uniform(0.60, 0.86))
            vec = _rotate_unit_vector_to_cosine(self._vectors[anchor_resource_id], cos_sim, rng)
        elif active_ids and float(rng.random()) < self._cfg.topic_cluster_concentration:
            parent_id = int(rng.choice(active_ids))
            cos_sim = float(rng.uniform(0.55, 0.85))
            vec = _rotate_unit_vector_to_cosine(self._vectors[parent_id], cos_sim, rng)
        else:
            vec = _random_unit_vector(self._dim, rng)

        self._vectors.append(vec)
        self._session_access_counts.append(1.0)
        self._last_access_times.append(arrival_time_seconds)
        return new_id

    def _select_or_innovate_primary_resource(
        self,
        arrival_time_seconds: float,
        rng: np.random.Generator,
    ) -> int:
        active_ids = [r for r, c in enumerate(self._session_access_counts) if c > 0.0]
        theta = self._cfg.crp_innovation_concentration
        discount = self._cfg.pitman_yor_discount
        rec_weight = self._cfg.temporal_recency_weight
        half_life = self._cfg.temporal_recency_half_life_seconds

        weights: list[float] = []
        for r in active_ids:
            dt = max(0.0, arrival_time_seconds - self._last_access_times[r])
            recency = rec_weight * math.pow(2.0, -dt / half_life)
            py_mass = max(0.05, self._session_access_counts[r] - discount)
            weights.append(py_mass + recency)

        innovation_mass = theta + len(active_ids) * discount
        total_mass = sum(weights) + innovation_mass

        if active_ids and float(rng.random()) < (sum(weights) / max(1e-12, total_mass)):
            probs = np.asarray(weights, dtype=np.float64)
            probs /= np.sum(probs)
            chosen_id = int(active_ids[int(rng.choice(len(active_ids), p=probs))])
            self._session_access_counts[chosen_id] += 1.0
            self._last_access_times[chosen_id] = arrival_time_seconds
            return chosen_id

        # Innovation event: either create a brand-new resource (`|S(t)|` grows) or activate
        # one of the untouched pre-existing workspace seed resources.
        dormant_count = len(self._dormant_seed_ids)
        create_new_prob = theta / max(1e-12, theta + dormant_count)
        if dormant_count == 0 or float(rng.random()) < create_new_prob:
            return self._spawn_new_resource(arrival_time_seconds, rng)

        pick_idx = int(rng.integers(0, dormant_count))
        activated_id = self._dormant_seed_ids.pop(pick_idx)
        self._session_access_counts[activated_id] = 1.0
        self._last_access_times[activated_id] = arrival_time_seconds
        return activated_id

    def acquire_task_working_set(
        self,
        arrival_id: int,
        arrival_time_seconds: float,
        tool_call_count: int,
        rng: np.random.Generator,
    ) -> tuple[tuple[int, ...], tuple[float, ...]]:
        """Acquire a complexity-scaled working set of resources and task semantic unit vector."""
        if tool_call_count <= 0:
            return (), self.sample_conversational_vector(rng)

        if self._cfg.force_disjoint_private_slots:
            private_slot = _PRIVATE_SLOT_NAMESPACE_OFFSET + arrival_id
            vec = _random_unit_vector(self._dim, rng)
            return (private_slot,), tuple(float(x) for x in vec)

        mean_extra = self._cfg.working_set_complexity_scale * math.log1p(tool_call_count)
        working_set_size = min(10, 1 + int(rng.poisson(mean_extra)))

        primary_id = self._select_or_innovate_primary_resource(arrival_time_seconds, rng)
        chosen: list[int] = [primary_id]
        chosen_set: set[int] = {primary_id}
        primary_vec = self._vectors[primary_id]

        while len(chosen) < working_set_size:
            candidate_ids = [r for r in range(len(self._vectors)) if r not in chosen_set]
            cand_weights: list[float] = []
            for r in candidate_ids:
                cos_sim = float(np.dot(self._vectors[r], primary_vec))
                activity_factor = 0.35 + self._session_access_counts[r]
                cand_weights.append(math.exp(3.6 * cos_sim) * activity_factor)

            companion_new_weight = (
                self._cfg.crp_innovation_concentration * math.exp(3.6 * 0.74) * 0.12
            )
            total_w = sum(cand_weights) + companion_new_weight
            if not candidate_ids or float(rng.random()) < (
                companion_new_weight / max(1e-12, total_w)
            ):
                sec_id = self._spawn_new_resource(
                    arrival_time_seconds=arrival_time_seconds,
                    rng=rng,
                    anchor_resource_id=primary_id,
                )
            else:
                probs = np.asarray(cand_weights, dtype=np.float64)
                probs /= np.sum(probs)
                sec_id = int(candidate_ids[int(rng.choice(len(candidate_ids), p=probs))])
                if sec_id in self._dormant_seed_ids:
                    self._dormant_seed_ids.remove(sec_id)
                self._session_access_counts[sec_id] += 0.5
                self._last_access_times[sec_id] = arrival_time_seconds

            chosen.append(sec_id)
            chosen_set.add(sec_id)

        # Task semantic vector = normalized weighted centroid of its working set + slight task angle.
        centroid = primary_vec.copy()
        for sec_id in chosen[1:]:
            centroid = centroid + 0.45 * self._vectors[sec_id]
        c_norm = float(np.linalg.norm(centroid))
        centroid = centroid / max(1e-12, c_norm)
        task_vec = _rotate_unit_vector_to_cosine(centroid, float(rng.uniform(0.90, 0.98)), rng)
        return tuple(chosen), tuple(float(x) for x in task_vec)


# ============================================================================
# Episode Workload Generator (Common Random Numbers)
# ============================================================================


def generate_episode_workload(
    config: SimulationExperimentConfig,
    episode_seed: int,
) -> EpisodeWorkload:
    """Sample a reproducible continuous EpisodeWorkload using an isolated numpy RNG stream."""
    config.validate()
    rng = np.random.default_rng(episode_seed)

    episode_history_tokens = config.pricing.initial_history_tokens.sample_int(rng, minimum=0)
    resource_world = _EvolvingResourceWorld(config.state_contention, rng)

    arrivals: list[TaskArrival] = []
    cancelled_target_ids: set[int] = set()
    current_time = 0.0

    for arrival_id in range(config.arrival_stream.arrival_count):
        if arrival_id > 0:
            gap_seconds = max(0.0, config.arrival_stream.inter_arrival_seconds.sample_float(rng))
            current_time += gap_seconds

        # Compute active in-flight work exposure W_active(t_i) over all prior non-cancelled
        # independent tasks still running at `current_time` (multi-round refinements allowed!).
        candidates: list[TaskArrival] = []
        exposures: list[float] = []
        for prior in arrivals:
            if prior.is_revision or prior.arrival_id in cancelled_target_ids:
                continue
            end_time = prior.arrival_time_seconds + prior.standalone_latency_seconds
            remaining_s = end_time - current_time
            if (
                prior.arrival_time_seconds < current_time
                and remaining_s > 1.0
                and (prior.tool_call_count >= 1 or prior.standalone_latency_seconds >= 15.0)
            ):
                rem_fraction = min(1.0, remaining_s / max(1e-6, prior.standalone_latency_seconds))
                exposure = rem_fraction * math.log(2.0 + prior.tool_call_count)
                candidates.append(prior)
                exposures.append(exposure)

        active_exposure = sum(exposures)
        hazard_rate = config.arrival_stream.revision_hazard_rate
        revision_prob = (
            1.0 - math.exp(-hazard_rate * active_exposure)
            if (candidates and hazard_rate > 0.0)
            else 0.0
        )

        if candidates and float(rng.random()) < revision_prob:
            probs = np.asarray(exposures, dtype=np.float64)
            probs /= np.sum(probs)
            chosen_idx = int(rng.choice(len(candidates), p=probs))
            target = candidates[chosen_idx]
            revision_arrival, updated_target = _build_revision_arrival_and_bind_target(
                arrival_id=arrival_id,
                arrival_time_seconds=current_time,
                target_arrival=target,
                episode_history_tokens=episode_history_tokens,
                config=config,
                rng=rng,
            )
            arrivals[target.arrival_id] = updated_target
            if revision_arrival.is_full_cancellation:
                cancelled_target_ids.add(target.arrival_id)
            arrivals.append(revision_arrival)
        else:
            arrivals.append(
                _build_independent_arrival(
                    arrival_id=arrival_id,
                    arrival_time_seconds=current_time,
                    episode_history_tokens=episode_history_tokens,
                    resource_world=resource_world,
                    config=config,
                    rng=rng,
                )
            )

    empirical_conflict = _compute_empirical_pairwise_conflict_rate(arrivals)
    return EpisodeWorkload(
        episode_seed=episode_seed,
        initial_history_tokens=episode_history_tokens,
        initial_resource_count=resource_world.initial_resource_count,
        evolved_resource_count=resource_world.total_resource_count,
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


def _select_step_resources_from_working_set(
    working_set: tuple[int, ...],
    step_index: int,
    effect_timing: EffectTiming,
    implicit_probability: float,
    rng: np.random.Generator,
) -> tuple[frozenset[int], frozenset[int], frozenset[int], frozenset[int]]:
    """Assign 1-2 working-set resources to a tool step and partition explicit vs. implicit keys."""
    if not working_set:
        return frozenset(), frozenset(), frozenset(), frozenset()

    focus_slot = working_set[step_index % len(working_set)]
    primary_slot = working_set[0]
    if focus_slot != primary_slot and float(rng.random()) < 0.50:
        step_read_slots: tuple[int, ...] = (focus_slot, primary_slot)
    else:
        step_read_slots = (focus_slot,)

    step_write_slots: tuple[int, ...] = (
        () if effect_timing == EffectTiming.READ_ONLY else (focus_slot,)
    )
    exp_reads, imp_reads = _partition_explicit_vs_implicit(
        step_read_slots, implicit_probability, rng
    )
    exp_writes, imp_writes = _partition_explicit_vs_implicit(
        step_write_slots, implicit_probability, rng
    )
    return exp_reads, imp_reads, exp_writes, imp_writes


def _build_independent_arrival(
    arrival_id: int,
    arrival_time_seconds: float,
    episode_history_tokens: int,
    resource_world: _EvolvingResourceWorld,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> TaskArrival:
    task_cfg = config.task
    arrival_input_tokens = config.pricing.arrival_input_tokens.sample_int(rng, minimum=8)

    # Latent Gaussian complexity z_task ~ N(0, 1) drives tool-call count M and correlates thinking.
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

    working_set, semantic_vector = resource_world.acquire_task_working_set(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        tool_call_count=tool_calls,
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

        exp_r, imp_r, exp_w, imp_w = _select_step_resources_from_working_set(
            working_set=working_set,
            step_index=step_idx,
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
        initial_history_tokens=episode_history_tokens,
    )

    return TaskArrival(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        arrival_input_tokens=arrival_input_tokens,
        tool_call_count=tool_calls,
        semantic_vector=semantic_vector,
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
    episode_history_tokens: int,
    config: SimulationExperimentConfig,
    rng: np.random.Generator,
) -> tuple[TaskArrival, TaskArrival]:
    """Build a continuous-severity mid-flight revision `beta in (0, 1]` and bind `target_arrival`."""
    policy_slot = _REVISION_POLICY_SLOT_OFFSET + arrival_id

    # Target task implicitly depends on `policy_slot` (accumulating across multi-round refinements)
    # so Definition 1 detects uncoalesced ordering!
    updated_target_steps = tuple(
        replace(step, implicit_read_slots=step.implicit_read_slots | frozenset({policy_slot}))
        for step in target_arrival.steps
    )
    updated_target = replace(target_arrival, steps=updated_target_steps)

    target_vec = np.asarray(target_arrival.semantic_vector, dtype=np.float64)
    rev_vec = _rotate_unit_vector_to_cosine(target_vec, float(rng.uniform(0.92, 0.99)), rng)
    revision_semantic_vector = tuple(float(x) for x in rev_vec)

    invalidation_beta = min(
        1.0,
        max(0.05, config.arrival_stream.revision_invalidation_ratio.sample_float(rng)),
    )
    is_cancel = invalidation_beta >= 0.999
    arrival_input_tokens = config.pricing.arrival_input_tokens.sample_int(rng, minimum=8)

    ack_think_s = max(
        0.2,
        sample_float_from_normal_copula(config.task.step_thinking_seconds, -0.75, rng),
    )
    ack_out_tokens = _sample_coupled_output_tokens(ack_think_s, config, rng)

    coalesced_suffix: list[StepBlueprint] = []
    standalone_steps: list[StepBlueprint] = []

    if is_cancel:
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
        initial_history_tokens=episode_history_tokens,
    )

    revision_arrival = TaskArrival(
        arrival_id=arrival_id,
        arrival_time_seconds=arrival_time_seconds,
        arrival_input_tokens=arrival_input_tokens,
        tool_call_count=len(coalesced_suffix) - 1,
        semantic_vector=revision_semantic_vector,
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
