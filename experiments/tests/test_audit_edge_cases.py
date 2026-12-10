"""Adversarial regression tests covering continuous revisions, cancellation retraction, and bounds."""

from __future__ import annotations

from pathlib import Path

import pytest

from omachine_experiments.config import (
    ConcurrencyStrategy,
    PrefixCachePricingConfig,
    ProtocolRuntimeConfig,
    SimulationExperimentConfig,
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


def test_cancelled_task_retracts_write_footprint_without_polluting_world_state() -> None:
    """When x_0 is cancelled mid-flight (beta=1.0), its pruned writes must not cause false conflicts."""
    pricing = PrefixCachePricingConfig(initial_history_tokens=ConstantDist(16_000.0))
    cfg = SimulationExperimentConfig(
        pricing=pricing,
        validator=ValidatorPredicateConfig(
            perfect_oracle_mode=True,
            tier2_latency_seconds=ConstantDist(1.0),
        ),
        protocol=ProtocolRuntimeConfig(strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE),
    )

    policy_slot = 1_000_000
    target_steps = tuple(
        StepBlueprint(
            step_index=idx,
            thinking_duration_seconds=12.0,
            input_observation_tokens=300 if idx < 5 else 0,
            output_generation_tokens=720,
            tool_duration_seconds=2.0 if idx < 5 else 0.0,
            effect_timing=EffectTiming.DEFERRABLE if idx < 5 else EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset({0}),
            explicit_write_slots=frozenset({0}) if idx < 5 else frozenset(),
            implicit_read_slots=frozenset({policy_slot}),
            implicit_write_slots=frozenset(),
        )
        for idx in range(6)
    )
    t_lat, t_u, t_usd = compute_standalone_reference(
        pricing,
        100,
        [
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in target_steps
        ],
    )
    v0 = (1.0,) + (0.0,) * 15
    arr0 = TaskArrival(0, 0.0, 100, 5, v0, None, None, None, target_steps, (), t_lat, t_u, t_usd)

    # Concurrent writer on slot 0 arriving at t = 10s, finishing around t ~ 45s:
    writer_steps = tuple(
        StepBlueprint(
            step_index=idx,
            thinking_duration_seconds=15.0,
            input_observation_tokens=200 if idx == 0 else 0,
            output_generation_tokens=900,
            tool_duration_seconds=2.0 if idx == 0 else 0.0,
            effect_timing=EffectTiming.DEFERRABLE if idx == 0 else EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset({0}),
            explicit_write_slots=frozenset({0}) if idx == 0 else frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
        )
        for idx in range(2)
    )
    w_lat, w_u, w_usd = compute_standalone_reference(
        pricing,
        100,
        [
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in writer_steps
        ],
    )
    arr1 = TaskArrival(1, 10.0, 100, 1, v0, None, None, None, writer_steps, (), w_lat, w_u, w_usd)

    # Full cancellation (beta = 1.0) of arr0 arriving at t = 25s:
    cancel_ack = StepBlueprint(
        step_index=0,
        thinking_duration_seconds=2.0,
        input_observation_tokens=0,
        output_generation_tokens=120,
        tool_duration_seconds=0.0,
        effect_timing=EffectTiming.READ_ONLY,
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset({policy_slot}),
    )
    c_lat, c_u, c_usd = compute_standalone_reference(pricing, 60, [(0, 120, 2.0, 0.0)])
    arr2 = TaskArrival(
        2,
        25.0,
        60,
        0,
        v0,
        1.0,
        0,
        policy_slot,
        (cancel_ack,),
        (cancel_ack,),
        c_lat,
        c_u,
        c_usd,
    )

    workload = EpisodeWorkload(
        episode_seed=101,
        initial_history_tokens=int(round(pricing.initial_history_tokens.expected_value())),
        initial_resource_count=4,
        evolved_resource_count=4,
        arrivals=(arr0, arr1, arr2),
        empirical_pairwise_conflict_rate=1.0,
    )
    metrics = run_single_episode(cfg, workload, trial_index=0, validator_seed=1)
    assert metrics.leaked_effect_count == 0
    assert metrics.serializability_violation_rate == 0.0
    assert metrics.rebranch_count == 0
    assert metrics.unretracted_superseded_effect_count == 0


def test_continuous_partial_revision_conserves_work_and_saves_usd_vs_uncoalesced() -> None:
    """Partial revision (beta=0.25) reuses 75% of completed draft steps and beats uncoalesced rebase."""
    pricing = PrefixCachePricingConfig(initial_history_tokens=ConstantDist(64_000.0))
    cfg = SimulationExperimentConfig(
        pricing=pricing,
        validator=ValidatorPredicateConfig(
            perfect_oracle_mode=True,
            tier2_latency_seconds=ConstantDist(1.0),
        ),
        protocol=ProtocolRuntimeConfig(strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE),
    )

    policy_slot = 1_000_000
    target_steps = tuple(
        StepBlueprint(
            step_index=idx,
            thinking_duration_seconds=10.0,
            input_observation_tokens=300 if idx < 7 else 0,
            output_generation_tokens=600,
            tool_duration_seconds=2.0 if idx < 7 else 0.0,
            effect_timing=EffectTiming.DEFERRABLE if idx < 7 else EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset({3}),
            explicit_write_slots=frozenset({3}) if idx < 7 else frozenset(),
            implicit_read_slots=frozenset({policy_slot}),
            implicit_write_slots=frozenset(),
        )
        for idx in range(8)
    )
    t_lat, t_u, t_usd = compute_standalone_reference(
        pricing,
        120,
        [
            (
                s.input_observation_tokens,
                s.output_generation_tokens,
                s.thinking_duration_seconds,
                s.tool_duration_seconds,
            )
            for s in target_steps
        ],
    )
    v0 = (1.0,) + (0.0,) * 15
    arr0 = TaskArrival(0, 0.0, 120, 7, v0, None, None, None, target_steps, (), t_lat, t_u, t_usd)

    rev_suffix = StepBlueprint(
        step_index=0,
        thinking_duration_seconds=3.0,
        input_observation_tokens=0,
        output_generation_tokens=180,
        tool_duration_seconds=0.0,
        effect_timing=EffectTiming.DEFERRABLE,
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset({3}),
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
        for s in target_steps
    )
    r_lat, r_u, r_usd = compute_standalone_reference(
        pricing,
        80,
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
    arr1 = TaskArrival(
        1,
        55.0,
        80,
        0,
        v0,
        0.25,
        0,
        policy_slot,
        standalone_rev_steps,
        (rev_suffix,),
        r_lat,
        r_u,
        r_usd,
    )

    workload = EpisodeWorkload(
        episode_seed=303,
        initial_history_tokens=int(round(pricing.initial_history_tokens.expected_value())),
        initial_resource_count=4,
        evolved_resource_count=4,
        arrivals=(arr0, arr1),
        empirical_pairwise_conflict_rate=0.0,
    )

    coalesced = run_single_episode(cfg, workload, trial_index=0, validator_seed=1)
    uncoalesced = run_single_episode(
        cfg.with_override("protocol.override_enable_arrival_coalescing", False),
        workload,
        trial_index=0,
        validator_seed=1,
    )

    assert coalesced.total_cost_usd >= arr0.standalone_cost_usd
    assert coalesced.total_cost_usd < uncoalesced.total_cost_usd
    assert coalesced.makespan_seconds < uncoalesced.makespan_seconds
    assert coalesced.rebranch_count == 0
    assert uncoalesced.rebranch_count >= 1
    assert coalesced.unretracted_superseded_effect_count == 0
    assert uncoalesced.unretracted_superseded_effect_count > 0


def test_asymmetric_arrival_and_commit_thresholds_prevent_false_coalescing_stall() -> None:
    """Relaxed theta_arr + strict fail-closed theta_val achieves ~0 inconsistency without serializing."""
    base = build_preset_config("threshold_theta_sweep", trials=15).with_override(
        "validator.commutativity_threshold", 0.01
    )
    symmetric_cfg = base.with_override("validator.arrival_commutativity_threshold", 0.01)
    asymmetric_cfg = base.with_override("validator.arrival_commutativity_threshold", 0.80)

    sym_reports, _ = run_experiment_suite(symmetric_cfg)
    asym_reports, _ = run_experiment_suite(asymmetric_cfg)

    sym = sym_reports[0]
    asym = asym_reports[0]
    assert sym.serializability_violation_rate.mean == pytest.approx(0.0, abs=0.01)
    assert asym.serializability_violation_rate.mean == pytest.approx(0.0, abs=0.01)
    assert asym.mean_extra_wait_seconds.mean < sym.mean_extra_wait_seconds.mean


def test_randomized_ensemble_and_bounded_queue_coalescing(tmp_path: Path) -> None:
    """Verify 15-D LHS ensemble YAML round-trip and zero leaks across 8K-1M context & 600s thinking."""
    ensemble_cfg = build_preset_config("randomized_ensemble", trials=12)
    yaml_path = tmp_path / "ensemble.yaml"
    ensemble_cfg.to_yaml(yaml_path)
    reloaded = SimulationExperimentConfig.from_yaml(yaml_path)
    assert reloaded.randomized_ensemble is not None and reloaded.randomized_ensemble.enabled

    reports, _ = run_experiment_suite(reloaded)
    by_strategy = {r.strategy_label: r for r in reports}
    assert by_strategy["staged_commutative"].leaked_effect_count.mean == 0.0
    assert (
        by_strategy["staged_commutative"].mean_extra_wait_seconds.mean
        < by_strategy["intra_session_queueing"].mean_extra_wait_seconds.mean
    )

    bounded_cfg = build_preset_config("canonical_mixed_stream", trials=8).with_override(
        "protocol.max_concurrent_trajectories", 2
    )
    bounded_reports, _ = run_experiment_suite(bounded_cfg)
    ours_bounded = next(r for r in bounded_reports if r.strategy_label == "staged_commutative")
    assert ours_bounded.leaked_effect_count.mean == 0.0


def test_compact_footprint_cuts_tier2_judge_usd_cost_dramatically_vs_full_history() -> None:
    """Disabling compact footprints F_u inflates Tier 2 judge billing over 100K+ histories."""
    compact_cfg = build_preset_config("canonical_mixed_stream", trials=6).with_override(
        "validator.judge_usd_per_million_input_tokens", 2.50
    )
    full_hist_cfg = compact_cfg.with_override(
        "validator.use_compact_footprint", False
    ).with_override("validator.full_history_judge_cache_discount", 1.0)

    compact_reports, _ = run_experiment_suite(compact_cfg)
    full_reports, _ = run_experiment_suite(full_hist_cfg)

    ours_compact = next(r for r in compact_reports if r.strategy_label == "staged_commutative")
    ours_full = next(r for r in full_reports if r.strategy_label == "staged_commutative")
    assert ours_full.validator_cost_usd.mean > ours_compact.validator_cost_usd.mean * 20.0
