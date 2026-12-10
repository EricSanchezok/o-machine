"""Behavioral verification of all six Table 1 concurrency strategies and Section 5.3 ablations."""

from __future__ import annotations

from omachine_experiments.config import (
    ConcurrencyStrategy,
    PrefixCachePricingConfig,
    ProtocolRuntimeConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import ConstantDist
from omachine_experiments.simulation.engine import run_single_episode
from omachine_experiments.simulation.prefix_cache import compute_standalone_reference
from omachine_experiments.simulation.presets import build_preset_config
from omachine_experiments.simulation.runner import run_experiment_suite
from omachine_experiments.simulation.workload import (
    EffectTiming,
    EpisodeWorkload,
    StepBlueprint,
    TaskArrival,
)


def _make_deterministic_motivating_workload(
    pricing: PrefixCachePricingConfig,
) -> EpisodeWorkload:
    """Section 2.2 scenario: 1 multi-step deferrable write task + 1 brief orthogonal query + 1 mid-flight revision."""
    policy_slot = 1_000_000
    long_steps = tuple(
        StepBlueprint(
            step_index=idx,
            thinking_duration_seconds=20.0,
            input_observation_tokens=500 if idx < 7 else 0,
            output_generation_tokens=1200,
            tool_duration_seconds=5.0 if idx < 7 else 0.0,
            effect_timing=EffectTiming.DEFERRABLE if idx < 7 else EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset({5}),
            explicit_write_slots=frozenset({5}) if idx < 7 else frozenset(),
            implicit_read_slots=frozenset({policy_slot}),
            implicit_write_slots=frozenset(),
        )
        for idx in range(8)
    )
    l_lat, l_units, l_usd = compute_standalone_reference(
        pricing,
        200,
        [
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in long_steps
        ],
    )
    arr0 = TaskArrival(
        arrival_id=0,
        arrival_time_seconds=0.0,
        arrival_input_tokens=200,
        tool_call_count=7,
        semantic_vector=(1.0,) + (0.0,) * 15,
        revision_invalidation_ratio=None,
        revision_target_arrival_id=None,
        revision_policy_slot=None,
        steps=long_steps,
        coalesced_suffix_steps=(),
        standalone_latency_seconds=l_lat,
        standalone_compute_cost=l_units,
        standalone_cost_usd=l_usd,
    )

    # Brief orthogonal query at t = 30s (0 tools, 3s thinking):
    q_step = StepBlueprint(
        step_index=0,
        thinking_duration_seconds=3.0,
        input_observation_tokens=0,
        output_generation_tokens=180,
        tool_duration_seconds=0.0,
        effect_timing=EffectTiming.READ_ONLY,
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset(),
    )
    q_lat, q_units, q_usd = compute_standalone_reference(pricing, 80, [(0, 180, 3.0, 0.0)])
    arr1 = TaskArrival(
        arrival_id=1,
        arrival_time_seconds=30.0,
        arrival_input_tokens=80,
        tool_call_count=0,
        semantic_vector=(0.0, 1.0) + (0.0,) * 14,
        revision_invalidation_ratio=None,
        revision_target_arrival_id=None,
        revision_policy_slot=None,
        steps=(q_step,),
        coalesced_suffix_steps=(),
        standalone_latency_seconds=q_lat,
        standalone_compute_cost=q_units,
        standalone_cost_usd=q_usd,
    )

    # Mid-flight revision (beta = 0.25 partial modification) arriving at t = 85s:
    rev_suffix = StepBlueprint(
        step_index=0,
        thinking_duration_seconds=4.0,
        input_observation_tokens=0,
        output_generation_tokens=240,
        tool_duration_seconds=0.0,
        effect_timing=EffectTiming.DEFERRABLE,
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset({5}),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset({policy_slot}),
    )
    standalone_rev_steps = tuple(
        StepBlueprint(
            step_index=s.step_index,
            thinking_duration_seconds=s.thinking_duration_seconds,
            input_observation_tokens=s.input_observation_tokens,
            output_generation_tokens=s.output_generation_tokens,
            tool_duration_seconds=s.tool_duration_seconds,
            effect_timing=s.effect_timing,
            explicit_read_slots=s.explicit_read_slots,
            explicit_write_slots=s.explicit_write_slots,
            implicit_read_slots=s.implicit_read_slots,
            implicit_write_slots=frozenset({policy_slot}),
        )
        for s in long_steps
    )
    r_lat, r_units, r_usd = compute_standalone_reference(
        pricing,
        120,
        [
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in standalone_rev_steps
        ],
    )
    arr2 = TaskArrival(
        arrival_id=2,
        arrival_time_seconds=85.0,
        arrival_input_tokens=120,
        tool_call_count=0,
        semantic_vector=(0.98, 0.0, 0.198997) + (0.0,) * 13,
        revision_invalidation_ratio=0.25,
        revision_target_arrival_id=0,
        revision_policy_slot=policy_slot,
        steps=standalone_rev_steps,
        coalesced_suffix_steps=(rev_suffix,),
        standalone_latency_seconds=r_lat,
        standalone_compute_cost=r_units,
        standalone_cost_usd=r_usd,
    )

    return EpisodeWorkload(
        episode_seed=2026,
        initial_history_tokens=int(round(pricing.initial_history_tokens.expected_value())),
        initial_resource_count=8,
        evolved_resource_count=8,
        arrivals=(arr0, arr1, arr2),
        empirical_pairwise_conflict_rate=0.0,
    )


def test_motivating_example_separates_all_six_table1_strategies() -> None:
    pricing = PrefixCachePricingConfig(initial_history_tokens=ConstantDist(64_000.0))
    cfg = SimulationExperimentConfig(
        pricing=pricing,
        state_contention=StateContentionConfig(implicit_dependency_probability=0.0),
        validator=ValidatorPredicateConfig(
            perfect_oracle_mode=True,
            tier2_latency_seconds=ConstantDist(1.5),
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )
    workload = _make_deterministic_motivating_workload(pricing)

    results = {
        strategy: run_single_episode(
            cfg.with_strategy(strategy), workload, trial_index=0, validator_seed=7
        )
        for strategy in ConcurrencyStrategy
    }

    queue_res = results[ConcurrencyStrategy.INTRA_SESSION_QUEUEING]
    preempt_res = results[ConcurrencyStrategy.PREEMPTION]
    steer_res = results[ConcurrencyStrategy.STEP_BOUNDARY_STEERING]
    forked_res = results[ConcurrencyStrategy.FORKED_SESSIONS]
    occ_res = results[ConcurrencyStrategy.BUFFERED_STRICT_OCC]
    ours_res = results[ConcurrencyStrategy.STAGED_COMMUTATIVE]

    assert queue_res.interactive_response_seconds > 150.0
    assert queue_res.leaked_effect_count == 0
    assert queue_res.unretracted_superseded_effect_count == 7

    assert preempt_res.leaked_effect_count > 0
    assert preempt_res.total_cost_usd > ours_res.total_cost_usd

    assert steer_res.serializability_violation_rate > 0.0
    assert steer_res.unretracted_superseded_effect_count > 0

    assert forked_res.serializability_violation_rate > 0.0
    assert forked_res.unretracted_superseded_effect_count == 7

    assert occ_res.leaked_effect_count == 0
    assert occ_res.serializability_violation_rate == 0.0
    assert occ_res.rebranch_count >= 1

    assert ours_res.leaked_effect_count == 0
    assert ours_res.serializability_violation_rate == 0.0
    assert ours_res.unretracted_superseded_effect_count == 0
    assert ours_res.rebranch_count == 0
    assert ours_res.interactive_response_seconds < 8.0
    assert ours_res.total_cost_usd < occ_res.total_cost_usd


def test_early_immediate_barrier_preserves_orthogonal_speculative_work() -> None:
    """Disabling early-barrier validation forces unnecessary rebase on orthogonal immediate step."""
    pricing = PrefixCachePricingConfig(initial_history_tokens=ConstantDist(32_000.0))
    cfg = SimulationExperimentConfig(
        pricing=pricing,
        validator=ValidatorPredicateConfig(
            perfect_oracle_mode=True,
            tier2_latency_seconds=ConstantDist(1.0),
        ),
        protocol=ProtocolRuntimeConfig(strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE),
    )

    long_steps = tuple(
        StepBlueprint(
            step_index=idx,
            thinking_duration_seconds=15.0,
            input_observation_tokens=300 if idx < 4 else 0,
            output_generation_tokens=900,
            tool_duration_seconds=2.0 if idx < 4 else 0.0,
            effect_timing=(
                EffectTiming.IMMEDIATE
                if idx == 3
                else (EffectTiming.DEFERRABLE if idx < 3 else EffectTiming.READ_ONLY)
            ),
            explicit_read_slots=frozenset({1}),
            explicit_write_slots=frozenset({1}) if idx < 4 else frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
        )
        for idx in range(5)
    )
    l_lat, l_u, l_usd = compute_standalone_reference(
        pricing,
        150,
        [
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in long_steps
        ],
    )
    q_step = StepBlueprint(
        step_index=0,
        thinking_duration_seconds=2.0,
        input_observation_tokens=0,
        output_generation_tokens=120,
        tool_duration_seconds=0.0,
        effect_timing=EffectTiming.READ_ONLY,
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset(),
    )
    q_lat, q_u, q_usd = compute_standalone_reference(pricing, 60, [(0, 120, 2.0, 0.0)])

    workload = EpisodeWorkload(
        episode_seed=55,
        initial_history_tokens=int(round(pricing.initial_history_tokens.expected_value())),
        initial_resource_count=8,
        evolved_resource_count=8,
        arrivals=(
            TaskArrival(
                0,
                0.0,
                150,
                4,
                (1.0,) + (0.0,) * 15,
                None,
                None,
                None,
                long_steps,
                (),
                l_lat,
                l_u,
                l_usd,
            ),
            TaskArrival(
                1,
                10.0,
                60,
                0,
                (0.0, 1.0) + (0.0,) * 14,
                None,
                None,
                None,
                (q_step,),
                (),
                q_lat,
                q_u,
                q_usd,
            ),
        ),
        empirical_pairwise_conflict_rate=0.0,
    )

    with_barrier = run_single_episode(cfg, workload, trial_index=0, validator_seed=1)
    without_barrier = run_single_episode(
        cfg.with_override("protocol.override_enable_early_immediate_barrier", False),
        workload,
        trial_index=0,
        validator_seed=1,
    )

    assert with_barrier.rebranch_count == 0
    assert without_barrier.rebranch_count == 1
    assert with_barrier.total_cost_usd < without_barrier.total_cost_usd


def test_component_ablations_runner_smoke() -> None:
    """Smoke test the full Section 5.3 component ablation suite end-to-end."""
    ablation_cfg = build_preset_config("component_ablations", trials=10)
    reports, episodes = run_experiment_suite(ablation_cfg, output_dir=None)
    by_label = {report.strategy_label: report for report in reports}

    assert set(by_label.keys()) == {
        "full_method",
        "no_effect_staging",
        "no_arrival_coalescing",
        "no_tier1_filter",
        "no_early_barrier",
    }
    assert len(episodes) == 5 * 10
    assert by_label["full_method"].leaked_effect_count.mean == 0.0
    assert by_label["no_effect_staging"].leaked_effect_count.mean >= 0.0
    assert (
        by_label["full_method"].tier1_filter_hit_ratio.mean
        >= by_label["no_tier1_filter"].tier1_filter_hit_ratio.mean
    )
