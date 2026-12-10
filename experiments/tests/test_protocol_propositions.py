"""Analytical verification tests for Propositions 1, 2, and 3 in Section 4."""

from __future__ import annotations

import numpy as np
import pytest

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    PrefixCacheCostConfig,
    ProtocolRuntimeConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    TaskProfileConfig,
    ValidatorErrorMode,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import ConstantDist, ExponentialDist, TruncatedNormalDist
from omachine_experiments.simulation.engine import run_single_episode
from omachine_experiments.simulation.validator import (
    CompactFootprint,
    TwoTierValidator,
    theoretical_gaussian_roc_error_rates,
)
from omachine_experiments.simulation.workload import generate_episode_workload


def test_proposition_1_safety_liveness_and_bounded_validation_calls() -> None:
    """Proposition 1: Even under adversarial validator noise, A_leak == 0, liveness holds, Q_val <= r_max * N."""
    cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=16,
            inter_arrival_seconds=ExponentialDist(mean=3.5, low=0.2, high=15.0),
            long_task_probability=0.5,
            mid_flight_revision_probability=0.2,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(2.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.0, std=0.5, low=0.5, high=5.0),
            tool_duration_seconds=ConstantDist(0.2),
            write_step_ratio=0.7,
            immediate_fraction_of_writes=0.3,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(6.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=5.0, std=1.5, low=1.5, high=12.0),
            tool_duration_seconds=ConstantDist(0.5),
            write_step_ratio=0.8,
            immediate_fraction_of_writes=0.35,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=6,
            slot_access_skew_zipf_exponent=1.2,
            implicit_dependency_probability=0.5,
        ),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            # Adversarial high error rates — Proposition 1 does not depend on predicate accuracy!
            false_negative_rate=0.5,
            false_positive_rate=0.8,
        ),
        protocol=ProtocolRuntimeConfig(
            strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE,
            max_rebranch_attempts=2,
        ),
    )

    for trial in range(25):
        workload = generate_episode_workload(cfg, episode_seed=1000 + trial)
        metrics = run_single_episode(cfg, workload, trial_index=trial, validator_seed=2000 + trial)
        assert metrics.leaked_effect_count == 0
        assert metrics.total_arrivals == 16
        assert metrics.total_commits >= 1
        assert metrics.makespan_seconds < float("inf")
        assert metrics.commit_validation_call_count <= cfg.protocol.max_rebranch_attempts * 16


def test_proposition_2_sound_validator_achieves_zero_inconsistency_and_bounded_fn() -> None:
    """Proposition 2: p_fn == 0 guarantees eps_incons == 0 regardless of p_fp; p_fn > 0 obeys E[M*eps] <= r_max*p_fn*N."""
    base_cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=14,
            inter_arrival_seconds=ExponentialDist(mean=4.0, low=0.3, high=15.0),
            long_task_probability=0.45,
            mid_flight_revision_probability=0.0,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(2.0),
            thinking_duration_seconds=ConstantDist(2.0),
            tool_duration_seconds=ConstantDist(0.2),
            write_step_ratio=0.8,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(5.0),
            thinking_duration_seconds=ConstantDist(4.0),
            tool_duration_seconds=ConstantDist(0.5),
            write_step_ratio=0.9,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            explicit_pairwise_conflict_probability=0.6,
            implicit_dependency_probability=0.7,
        ),
        protocol=ProtocolRuntimeConfig(
            strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE,
            max_rebranch_attempts=2,
        ),
    )

    # Part A: Sound validator (p_fn = 0.0, high p_fp = 0.6) -> exact 0 inconsistency on every trial!
    sound_cfg = base_cfg.with_override("validator.false_negative_rate", 0.0).with_override(
        "validator.false_positive_rate", 0.6
    )
    for trial in range(20):
        workload = generate_episode_workload(sound_cfg, episode_seed=3000 + trial)
        metrics = run_single_episode(
            sound_cfg, workload, trial_index=trial, validator_seed=4000 + trial
        )
        assert metrics.serializability_violation_rate == 0.0
        assert metrics.leaked_effect_count == 0

    # Part B: Non-zero p_fn = 0.15 -> E[M * eps_incons] <= p_fn * E[Q_val] <= r_max * p_fn * N.
    noisy_cfg = base_cfg.with_override("validator.false_negative_rate", 0.15).with_override(
        "validator.false_positive_rate", 0.05
    )
    inconsistent_counts = []
    for trial in range(40):
        workload = generate_episode_workload(noisy_cfg, episode_seed=5000 + trial)
        metrics = run_single_episode(
            noisy_cfg, workload, trial_index=trial, validator_seed=6000 + trial
        )
        inconsistent_counts.append(metrics.inconsistent_commit_count)
    mean_inconsistent = float(np.mean(inconsistent_counts))
    upper_bound = (
        noisy_cfg.protocol.max_rebranch_attempts
        * noisy_cfg.validator.false_negative_rate
        * noisy_cfg.arrival_stream.arrival_count
    )
    assert mean_inconsistent <= upper_bound


def test_proposition_3_exact_analytical_efficiency_separation() -> None:
    """Proposition 3: Exact match against Appendix closed-form formulas on orthogonal interleaving."""
    num_brief = 4  # K = 4
    delta_gap = 7.5  # Delta = 7.5s
    tau_long = 40.0  # 8 steps * 5.0s
    tau_short = 2.0  # 1 step * 2.0s
    tau_chk = 0.25
    c_chk = 50.0

    # Verify Proposition 3 timing preconditions:
    assert tau_short + tau_chk < delta_gap
    assert num_brief * delta_gap + tau_short + tau_chk < tau_long

    cfg = SimulationExperimentConfig(
        arrival_stream=ArrivalStreamConfig(
            arrival_count=1 + num_brief,
            inter_arrival_seconds=ConstantDist(delta_gap),
            force_orthogonal_interleaving_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=ConstantDist(tau_short),
            step_input_tokens=ConstantDist(100.0),
            step_output_tokens=ConstantDist(100.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=0.0,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(8.0),
            thinking_duration_seconds=ConstantDist(5.0),
            step_input_tokens=ConstantDist(200.0),
            step_output_tokens=ConstantDist(200.0),
            tool_duration_seconds=ConstantDist(0.0),
            write_step_ratio=1.0,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=32,
            implicit_dependency_probability=0.0,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(
            initial_history_tokens=4000,
            initial_history_prewarmed=True,
            arrival_input_tokens=ConstantDist(100.0),
            cached_prefill_discount=0.1,
            output_token_cost_weight=4.0,
        ),
        validator=ValidatorPredicateConfig(
            tier2_latency_seconds=ConstantDist(tau_chk),
            tier2_cost_tokens=c_chk,
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.0,
            false_positive_rate=0.0,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )

    workload = generate_episode_workload(cfg, episode_seed=777)
    assert workload.arrivals[0].standalone_latency_seconds == pytest.approx(tau_long)
    assert all(
        arr.standalone_latency_seconds == pytest.approx(tau_short) for arr in workload.arrivals[1:]
    )

    # 1. Intra-session queueing exact formula from Appendix lines 72-75:
    queue_cfg = cfg.with_strategy(ConcurrencyStrategy.INTRA_SESSION_QUEUEING)
    queue_metrics = run_single_episode(queue_cfg, workload, trial_index=0, validator_seed=1)
    expected_queue_rho = (
        1.0
        + (num_brief * tau_long - 0.5 * num_brief * (num_brief + 1) * delta_gap) / tau_short
        + 0.5 * num_brief * (num_brief + 1)
    ) / (num_brief + 1)
    assert queue_metrics.mean_latency_amplification == pytest.approx(expected_queue_rho, rel=1e-9)

    # 2. Pure Buffered strict OCC (without arrival coalescing delay) matches Proposition 3(2):
    occ_cfg = cfg.with_strategy(ConcurrencyStrategy.BUFFERED_STRICT_OCC).with_override(
        "protocol.override_enable_arrival_coalescing", False
    )
    occ_metrics = run_single_episode(occ_cfg, workload, trial_index=0, validator_seed=1)
    assert occ_metrics.rebranch_count == 1
    assert occ_metrics.makespan_seconds == pytest.approx(2.0 * tau_long, rel=1e-9)
    assert occ_metrics.mean_latency_amplification == pytest.approx(
        (2.0 + num_brief * 1.0) / (num_brief + 1), rel=1e-9
    )

    # 3. Algorithm 1 (disabling Tier 1 so every check pays tau_chk & c_chk, matching Prop 3(3)):
    alg_tier2_cfg = cfg.with_strategy(ConcurrencyStrategy.STAGED_COMMUTATIVE).with_override(
        "protocol.override_enable_tier1_filter", False
    )
    alg_metrics = run_single_episode(alg_tier2_cfg, workload, trial_index=0, validator_seed=1)
    expected_alg_rho = ((1.0 + tau_chk / tau_long) + num_brief * (1.0 + tau_chk / tau_short)) / (
        num_brief + 1
    )
    assert alg_metrics.rebranch_count == 0
    assert alg_metrics.mean_latency_amplification == pytest.approx(expected_alg_rho, rel=1e-9)
    assert alg_metrics.validator_compute_cost == pytest.approx((num_brief + 1) * c_chk, rel=1e-9)

    # 4. Algorithm 1 WITH Tier 1 enabled strictly improves over Tier 2-only by skipping TryCommit Tier 2!
    alg_full_cfg = cfg.with_strategy(ConcurrencyStrategy.STAGED_COMMUTATIVE)
    alg_full_metrics = run_single_episode(alg_full_cfg, workload, trial_index=0, validator_seed=1)
    assert alg_full_metrics.tier1_resolved_check_count == 1
    assert alg_full_metrics.mean_latency_amplification < alg_metrics.mean_latency_amplification
    assert alg_full_metrics.compute_cost_amplification < alg_metrics.compute_cost_amplification


def test_gaussian_roc_judge_matches_theoretical_error_rates() -> None:
    """Verify empirical Tier 2 ROC rates match analytic Gaussian CDF formulas as theta varies."""
    contention = StateContentionConfig()
    conflicting_suffix = CompactFootprint(
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset({1}),
        is_structured_read_only=False,
    )
    commuting_suffix = CompactFootprint(
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset({9}),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset(),
        is_structured_read_only=False,
    )
    traj_fp = CompactFootprint(
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset({1}),
        implicit_write_slots=frozenset(),
        is_structured_read_only=False,
    )

    for theta in (0.05, 0.25, 0.70):
        v_cfg = ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.GAUSSIAN_ROC,
            discriminability_d_prime=2.5,
            commutativity_threshold=theta,
            roc_prior_conflict_probability=0.5,
        )
        expected_fn, expected_fp = theoretical_gaussian_roc_error_rates(2.5, theta, 0.5)
        validator = TwoTierValidator(v_cfg, contention, rng=np.random.default_rng(999))

        n_samples = 2000
        fn_hits = sum(
            1
            for _ in range(n_samples)
            if validator.validate_against_committed_suffix(
                conflicting_suffix, traj_fp, enable_tier1_filter=False
            ).decision.value
            == "commute"
        )
        fp_hits = sum(
            1
            for _ in range(n_samples)
            if validator.validate_against_committed_suffix(
                commuting_suffix, traj_fp, enable_tier1_filter=False
            ).decision.value
            == "conflict"
        )
        assert abs(fn_hits / n_samples - expected_fn) < 0.03
        assert abs(fp_hits / n_samples - expected_fp) < 0.03
