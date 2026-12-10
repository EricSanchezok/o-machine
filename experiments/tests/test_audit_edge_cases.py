"""Adversarial regression tests covering subtle discrete-event protocol edge cases."""

from __future__ import annotations

from pathlib import Path

import pytest

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    ProtocolRuntimeConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    TaskProfileConfig,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import ConstantDist
from omachine_experiments.simulation.engine import run_single_episode
from omachine_experiments.simulation.presets import build_preset_config
from omachine_experiments.simulation.runner import run_experiment_suite
from omachine_experiments.simulation.workload import generate_episode_workload


def test_cancelled_task_retracts_write_footprint_without_polluting_world_state() -> None:
    """When x_0 is cancelled mid-flight, its pruned write footprint must not cause false conflicts."""
    cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=3,
            # Arrival 0: long write task on shared slot 0 [0, 40s]
            # Arrival 1 (sorted after reindex): revision cancelling Arrival 0 at f=0.40 -> t=16s
            # Arrival 2: another write task on shared slot 0 arriving at t=10s, finishing at t=30s!
            inter_arrival_seconds=ConstantDist(10.0),
            full_cancellation_probability=1.0,
            revision_arrival_progress_ratio=ConstantDist(0.40),
            force_single_target_revision_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(2.0),
            thinking_duration_seconds=ConstantDist(10.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=1.0,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(8.0),
            thinking_duration_seconds=ConstantDist(5.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=1.0,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            explicit_pairwise_conflict_probability=1.0,
            implicit_dependency_probability=0.0,
        ),
        validator=ValidatorPredicateConfig(
            tier2_latency_seconds=ConstantDist(0.1),
            false_negative_rate=0.0,
            false_positive_rate=0.0,
        ),
        protocol=ProtocolRuntimeConfig(strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE),
    )

    workload = generate_episode_workload(cfg, episode_seed=101)
    # Force arrival 0 and the concurrent task to share explicit write slot 0 so any leaked
    # write footprint from cancelled arrival 0 would trigger a Tier 1 conflict!
    from dataclasses import replace

    patched_arrivals = list(workload.arrivals)
    for idx, arr in enumerate(patched_arrivals):
        if not arr.is_revision:
            patched_steps = tuple(
                replace(
                    s,
                    explicit_read_slots=frozenset({0}),
                    explicit_write_slots=frozenset({0}),
                )
                for s in arr.steps
            )
            patched_arrivals[idx] = replace(arr, steps=patched_steps)
    patched_workload = replace(workload, arrivals=tuple(patched_arrivals))

    metrics = run_single_episode(cfg, patched_workload, trial_index=0, validator_seed=1)
    # Cancelled arrival 0 retracted its write footprint on slot 0, so the concurrent writer
    # commits at t~30s with ZERO conflict rebase and ZERO inconsistency!
    assert metrics.leaked_effect_count == 0
    assert metrics.serializability_violation_rate == 0.0
    assert metrics.rebranch_count == 0
    assert metrics.unretracted_superseded_effect_count == 0


def test_modify_in_place_obeys_work_conservation_and_beats_uncoalesced_rebase() -> None:
    """In-place modification must conserve remaining work (cost >= 1.0) while saving draft rework."""
    cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=2,
            full_cancellation_probability=0.0,  # Pure modification, zero cancellation!
            revision_arrival_progress_ratio=ConstantDist(0.60),
            coalesced_draft_reuse_ratio=0.85,
            coalesced_revision_suffix_steps=ConstantDist(1.0),
            standalone_revision_steps=ConstantDist(1.0),
            force_single_target_revision_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=ConstantDist(2.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=1.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(10.0),
            thinking_duration_seconds=ConstantDist(5.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=1.0,
        ),
        validator=ValidatorPredicateConfig(
            tier2_latency_seconds=ConstantDist(0.1),
            tier2_cost_tokens=10.0,
            false_negative_rate=0.0,
            false_positive_rate=0.0,
        ),
        protocol=ProtocolRuntimeConfig(strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE),
    )
    workload = generate_episode_workload(cfg, episode_seed=303)

    coalesced_metrics = run_single_episode(cfg, workload, trial_index=0, validator_seed=1)
    uncoalesced_metrics = run_single_episode(
        cfg.with_override("protocol.override_enable_arrival_coalescing", False),
        workload,
        trial_index=0,
        validator_seed=1,
    )

    # Work conservation: raw total compute of executing a modified 10-step task is at least 1 full task!
    assert coalesced_metrics.total_compute_cost >= workload.arrivals[0].standalone_compute_cost
    # And coalescing strictly beats uncoalesced execution across latency, compute, makespan,
    # rollbacks, AND preventing old-intent effects from winning the commit race!
    assert (
        coalesced_metrics.mean_latency_amplification
        < uncoalesced_metrics.mean_latency_amplification
    )
    assert (
        coalesced_metrics.compute_cost_amplification
        < uncoalesced_metrics.compute_cost_amplification
    )
    assert coalesced_metrics.makespan_seconds < uncoalesced_metrics.makespan_seconds
    assert coalesced_metrics.rebranch_count == 0
    assert uncoalesced_metrics.rebranch_count >= 1
    assert coalesced_metrics.leaked_effect_count == 0
    assert uncoalesced_metrics.leaked_effect_count == 0
    assert coalesced_metrics.unretracted_superseded_effect_count == 0
    assert uncoalesced_metrics.unretracted_superseded_effect_count > 0


def test_proposition_2_sound_validator_holds_even_with_early_immediate_actions() -> None:
    """When p_fn == 0, Proposition 2 guarantees 0 inconsistency even when early steps are IMMEDIATE."""
    from omachine_experiments.config import ImmediateStepPlacement
    from omachine_experiments.distributions import ExponentialDist

    cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=14,
            inter_arrival_seconds=ExponentialDist(mean=3.5, low=0.2, high=12.0),
            long_task_probability=0.6,
            mid_flight_revision_probability=0.1,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(2.0),
            thinking_duration_seconds=ConstantDist(2.0),
            tool_duration_seconds=ConstantDist(0.1),
            write_step_ratio=0.8,
            immediate_fraction_of_writes=0.5,
            immediate_step_placement=ImmediateStepPlacement.EARLY_STEPS,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(6.0),
            thinking_duration_seconds=ConstantDist(4.0),
            tool_duration_seconds=ConstantDist(0.2),
            write_step_ratio=0.9,
            immediate_fraction_of_writes=0.5,
            immediate_step_placement=ImmediateStepPlacement.EARLY_STEPS,
        ),
        state_contention=StateContentionConfig(
            explicit_pairwise_conflict_probability=0.65,
            implicit_dependency_probability=0.60,
        ),
        validator=ValidatorPredicateConfig(
            false_negative_rate=0.0,
            false_positive_rate=0.25,
        ),
        protocol=ProtocolRuntimeConfig(
            strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE,
            max_rebranch_attempts=2,
        ),
    )

    for trial in range(25):
        workload = generate_episode_workload(cfg, episode_seed=9000 + trial)
        metrics = run_single_episode(cfg, workload, trial_index=trial, validator_seed=9500 + trial)
        assert metrics.serializability_violation_rate == 0.0
        assert metrics.leaked_effect_count == 0


def test_asymmetric_arrival_and_commit_thresholds_prevent_false_coalescing_stall() -> None:
    """Relaxed theta_arr + strict fail-closed theta_val achieves 0 inconsistency without serializing."""
    base = build_preset_config("threshold_theta_sweep", trials=15).with_override(
        "validator.commutativity_threshold", 0.01
    )
    # Symmetric ultra-conservative (both arrival & commit use theta = 0.01)
    symmetric_cfg = base.with_override("validator.arrival_commutativity_threshold", 0.01)
    # Asymmetric (commit uses strict 0.01, arrival uses relaxed 0.45)
    asymmetric_cfg = base.with_override("validator.arrival_commutativity_threshold", 0.45)

    sym_reports, _ = run_experiment_suite(symmetric_cfg)
    asym_reports, _ = run_experiment_suite(asymmetric_cfg)

    sym = sym_reports[0]
    asym = asym_reports[0]
    assert sym.serializability_violation_rate.mean == pytest.approx(0.0, abs=0.01)
    assert asym.serializability_violation_rate.mean == pytest.approx(0.0, abs=0.01)
    # Asymmetric threshold eliminates false arrival coalescing -> much lower latency amplification!
    assert asym.mean_latency_amplification.mean < sym.mean_latency_amplification.mean * 0.65


def test_randomized_ensemble_and_bounded_queue_coalescing(tmp_path: Path) -> None:
    """Verify W4 randomized ensemble YAML round-trip and zero leaks across mixed distribution families."""
    ensemble_cfg = build_preset_config("main_w4_randomized_ensemble", trials=12)
    yaml_path = tmp_path / "ensemble.yaml"
    ensemble_cfg.to_yaml(yaml_path)
    reloaded = SimulationExperimentConfig.from_yaml(yaml_path)
    assert reloaded.randomized_ensemble is not None and reloaded.randomized_ensemble.enabled

    reports, _ = run_experiment_suite(reloaded)
    by_strategy = {r.strategy_label: r for r in reports}
    assert by_strategy["staged_commutative"].leaked_effect_count.mean == 0.0
    assert (
        by_strategy["staged_commutative"].mean_latency_amplification.mean
        < by_strategy["intra_session_queueing"].mean_latency_amplification.mean
    )

    # Also test bounded concurrency cap (`max_concurrent_trajectories = 2`) with revisions!
    bounded_cfg = build_preset_config("main_w2_revision_heavy", trials=8).with_override(
        "protocol.max_concurrent_trajectories", 2
    )
    bounded_reports, _ = run_experiment_suite(bounded_cfg)
    ours_bounded = next(r for r in bounded_reports if r.strategy_label == "staged_commutative")
    assert ours_bounded.leaked_effect_count.mean == 0.0
