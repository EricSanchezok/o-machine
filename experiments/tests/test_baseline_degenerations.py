"""Behavioral verification of all six Table 1 concurrency strategies and Section 5.3 ablations."""

from __future__ import annotations

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    ImmediateStepPlacement,
    ProtocolRuntimeConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    TaskProfileConfig,
    ValidatorErrorMode,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import ConstantDist
from omachine_experiments.simulation.engine import run_single_episode
from omachine_experiments.simulation.presets import build_preset_config
from omachine_experiments.simulation.runner import run_experiment_suite
from omachine_experiments.simulation.workload import generate_episode_workload


def _build_motivating_example_config() -> SimulationExperimentConfig:
    """Deterministic Section 2.2 scenario: long email write task + brief orthogonal query + mid-flight revision."""
    return SimulationExperimentConfig(
        experiment_name="motivating_example_check",
        arrival_stream=ArrivalStreamConfig(
            arrival_count=3,
            # Extra brief orthogonal query arrives at t = 10s while long task runs [0, 48s],
            # and mid-flight revision arrives at f = 0.50 -> t = 24s!
            inter_arrival_seconds=ConstantDist(10.0),
            full_cancellation_probability=0.0,
            revision_arrival_progress_ratio=ConstantDist(0.50),
            coalesced_revision_suffix_steps=ConstantDist(2.0),
            standalone_revision_steps=ConstantDist(1.0),
            force_single_target_revision_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=ConstantDist(2.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=0.0,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(8.0),
            thinking_duration_seconds=ConstantDist(5.0),
            tool_duration_seconds=ConstantDist(1.0),
            write_step_ratio=1.0,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=32,
            implicit_dependency_probability=0.0,
        ),
        validator=ValidatorPredicateConfig(
            tier2_latency_seconds=ConstantDist(0.2),
            tier2_cost_tokens=40.0,
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.0,
            false_positive_rate=0.0,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )


def test_motivating_example_separates_all_six_table1_strategies() -> None:
    cfg = _build_motivating_example_config()
    workload = generate_episode_workload(cfg, episode_seed=2026)

    results = {
        strategy: run_single_episode(
            cfg.with_strategy(strategy), workload, trial_index=0, validator_seed=7
        )
        for strategy in ConcurrencyStrategy
    }

    # 1. Intra-session queueing: severe head-of-line blocking + all target writes escape before revision runs!
    queue_res = results[ConcurrencyStrategy.INTRA_SESSION_QUEUEING]
    assert queue_res.mean_latency_amplification > 7.0
    assert queue_res.leaked_effect_count == 0
    assert queue_res.unretracted_superseded_effect_count == 8

    # 2. Preemption: aborts active long task after eager early replies -> leaks effects into A_leak
    # and wastes aborted compute compared to O-Machine!
    preempt_res = results[ConcurrencyStrategy.PREEMPTION]
    ours_res = results[ConcurrencyStrategy.STAGED_COMMUTATIVE]
    assert preempt_res.leaked_effect_count > 0
    assert preempt_res.compute_cost_amplification > ours_res.compute_cost_amplification
    assert preempt_res.makespan_seconds > ours_res.makespan_seconds

    # 3. Step-boundary steering: merges revision into active run, but early eager writes violate serializability!
    steer_res = results[ConcurrencyStrategy.STEP_BOUNDARY_STEERING]
    assert steer_res.serializability_violation_rate > 0.0
    assert steer_res.unretracted_superseded_effect_count > 0

    # 4. Forked sessions: ignores mid-flight revision committed separately -> stale commit violation!
    forked_res = results[ConcurrencyStrategy.FORKED_SESSIONS]
    assert forked_res.serializability_violation_rate > 0.0
    assert forked_res.unretracted_superseded_effect_count == 8

    # 5. Buffered strict OCC: safe (0 leak, 0 inconsistency), but suffers false-conflict rollback from brief query!
    occ_res = results[ConcurrencyStrategy.BUFFERED_STRICT_OCC]
    assert occ_res.leaked_effect_count == 0
    assert occ_res.serializability_violation_rate == 0.0
    assert occ_res.rebranch_count >= 1

    # 6. Staged Commutative (Ours): zero leak, zero inconsistency, zero escaped superseded effects, zero rollbacks!
    ours_res = results[ConcurrencyStrategy.STAGED_COMMUTATIVE]
    assert ours_res.leaked_effect_count == 0
    assert ours_res.serializability_violation_rate == 0.0
    assert ours_res.unretracted_superseded_effect_count == 0
    assert ours_res.rebranch_count == 0
    assert ours_res.mean_latency_amplification < queue_res.mean_latency_amplification
    assert ours_res.compute_cost_amplification < occ_res.compute_cost_amplification


def test_early_immediate_barrier_preserves_orthogonal_speculative_work() -> None:
    """Verify disabling early-barrier validation causes unnecessary rebase on orthogonal immediate step."""
    cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=3,
            inter_arrival_seconds=ConstantDist(6.0),
            force_orthogonal_interleaving_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=ConstantDist(2.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=0.0,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(6.0),
            thinking_duration_seconds=ConstantDist(4.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=1.0,
            immediate_fraction_of_writes=1.0,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        validator=ValidatorPredicateConfig(
            tier2_latency_seconds=ConstantDist(0.1),
            false_negative_rate=0.0,
            false_positive_rate=0.0,
        ),
        protocol=ProtocolRuntimeConfig(strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE),
    )
    workload = generate_episode_workload(cfg, episode_seed=55)

    with_barrier = run_single_episode(cfg, workload, trial_index=0, validator_seed=1)
    without_barrier = run_single_episode(
        cfg.with_override("protocol.override_enable_early_immediate_barrier", False),
        workload,
        trial_index=0,
        validator_seed=1,
    )

    assert with_barrier.rebranch_count == 0
    assert without_barrier.rebranch_count == 1
    assert with_barrier.compute_cost_amplification < without_barrier.compute_cost_amplification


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
