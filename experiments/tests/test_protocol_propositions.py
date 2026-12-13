"""Analytical verification tests for Propositions 1, 2, 3, and 4 in Section 4."""

from __future__ import annotations

import numpy as np
import pytest

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    PrefixCachePricingConfig,
    ProtocolRuntimeConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    UnifiedTaskConfig,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import (
    ConstantDist,
    IntegerDist,
    LogNormalDist,
    WeibullDist,
)
from omachine_experiments.simulation.engine import run_single_episode
from omachine_experiments.simulation.prefix_cache import compute_standalone_reference
from omachine_experiments.simulation.validator import (
    CompactFootprint,
    TwoTierValidator,
    theoretical_gaussian_roc_error_rates,
)
from omachine_experiments.simulation.workload import (
    EffectTiming,
    EpisodeWorkload,
    StepBlueprint,
    TaskArrival,
    generate_episode_workload,
)


def test_proposition_1_safety_liveness_and_bounded_validation_calls() -> None:
    """Proposition 1: Even under noisy low-accuracy judge, A_leak == 0, liveness holds, Q_val <= r_max * N."""
    cfg = SimulationExperimentConfig(
        task=UnifiedTaskConfig(
            tool_call_count=IntegerDist(LogNormalDist(2.5, 0.9, 0.0, 12.0), 0, 12),
            step_thinking_seconds=LogNormalDist(15.0, 1.1, 1.0, 600.0),
            tool_execution_seconds=LogNormalDist(8.0, 1.2, 0.2, 3000.0),
            write_effect_probability=0.75,
            immediate_write_fraction=0.35,
        ),
        arrival_stream=ArrivalStreamConfig(
            arrival_count=16,
            inter_arrival_seconds=WeibullDist(mean=25.0, shape=0.7, low=1.0, high=300.0),
            revision_hazard_rate=0.14,
        ),
        state_contention=StateContentionConfig(
            crp_innovation_concentration=1.2,
            implicit_dependency_probability=0.55,
        ),
        validator=ValidatorPredicateConfig(
            # Very noisy weak judge (55% accuracy!) — Proposition 1 safety NEVER depends on judge accuracy!
            target_judge_accuracy=0.55,
            commutativity_threshold=0.50,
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
    """Proposition 2: p_fn == 0 guarantees eps_incons == 0; non-zero p_fn obeys E[M*eps] <= r_max*p_fn*N."""
    base_cfg = SimulationExperimentConfig(
        task=UnifiedTaskConfig(
            tool_call_count=IntegerDist(ConstantDist(3.0), 1, 6),
            step_thinking_seconds=ConstantDist(12.0),
            tool_execution_seconds=ConstantDist(3.0),
            write_effect_probability=0.85,
            immediate_write_fraction=0.25,
            immediate_positional_tilt=-1.0,
        ),
        arrival_stream=ArrivalStreamConfig(
            arrival_count=14,
            inter_arrival_seconds=ConstantDist(10.0),
            revision_hazard_rate=0.0,
        ),
        state_contention=StateContentionConfig(
            crp_innovation_concentration=0.9,
            implicit_dependency_probability=0.75,
        ),
        protocol=ProtocolRuntimeConfig(
            strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE,
            max_rebranch_attempts=2,
        ),
    )

    # Part A: Exact sound oracle (p_fn == 0) -> 0 inconsistency across every single trial,
    # even with front-loaded early immediate actions!
    sound_cfg = base_cfg.with_override("validator.perfect_oracle_mode", True)
    for trial in range(20):
        workload = generate_episode_workload(sound_cfg, episode_seed=3000 + trial)
        metrics = run_single_episode(
            sound_cfg, workload, trial_index=trial, validator_seed=4000 + trial
        )
        assert metrics.serializability_violation_rate == 0.0
        assert metrics.leaked_effect_count == 0

    # Part B: Stochastic ROC judge obeys analytic Proposition 2 upper bound E[M*eps] <= r_max * p_fn * N.
    noisy_cfg = base_cfg.with_override("validator.target_judge_accuracy", 0.85).with_override(
        "validator.commutativity_threshold", 0.35
    )
    p_fn, _ = theoretical_gaussian_roc_error_rates(
        noisy_cfg.validator.discriminability_d_prime,
        noisy_cfg.validator.commutativity_threshold,
    )
    inconsistent_counts = [
        run_single_episode(
            noisy_cfg,
            generate_episode_workload(noisy_cfg, episode_seed=5000 + trial),
            trial_index=trial,
            validator_seed=6000 + trial,
        ).inconsistent_commit_count
        for trial in range(35)
    ]
    upper_bound = (
        noisy_cfg.protocol.max_rebranch_attempts * p_fn * noisy_cfg.arrival_stream.arrival_count
    )
    assert float(np.mean(inconsistent_counts)) <= upper_bound


def test_proposition_3_exact_analytical_efficiency_separation() -> None:
    """Proposition 3: Exact match against Appendix closed-form formulas on orthogonal interleaving."""
    num_brief = 4
    delta_gap = 20.0
    tau_chk = 1.5

    pricing = PrefixCachePricingConfig(
        initial_history_tokens=ConstantDist(0.0),
        initial_history_prewarmed=True,
        arrival_input_tokens=ConstantDist(100.0),
        usd_per_million_uncached_input_tokens=2.50,
        cached_prefill_discount=0.10,
        output_token_cost_weight=4.0,
        # Very fast prefill so step duration equals exact generation duration for closed-form check:
        uncached_prefill_tokens_per_second=1e12,
        cached_prefill_tokens_per_second=1e12,
    )
    cfg = SimulationExperimentConfig(
        pricing=pricing,
        state_contention=StateContentionConfig(implicit_dependency_probability=0.0),
        validator=ValidatorPredicateConfig(
            perfect_oracle_mode=True,
            tier2_latency_seconds=ConstantDist(tau_chk),
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2, max_concurrent_trajectories=None),
    )

    # Construct 1 long deferrable task (8 steps * 25s = 200s) + K=4 brief 0-tool tasks (1 step * 4s).
    long_steps = tuple(
        StepBlueprint(
            step_index=idx,
            thinking_duration_seconds=25.0,
            input_observation_tokens=100 if idx < 7 else 0,
            output_generation_tokens=200,
            tool_duration_seconds=0.0,
            effect_timing=EffectTiming.DEFERRABLE if idx < 7 else EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset({101}),
            explicit_write_slots=frozenset({101}) if idx < 7 else frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
        )
        for idx in range(8)
    )
    tau_long, units_long, usd_long = compute_standalone_reference(
        pricing,
        100,
        [(s.input_observation_tokens, s.output_generation_tokens, 25.0, 0.0) for s in long_steps],
    )
    arrivals: list[TaskArrival] = [
        TaskArrival(
            arrival_id=0,
            arrival_time_seconds=0.0,
            arrival_input_tokens=100,
            tool_call_count=7,
            semantic_vector=(1.0,) + (0.0,) * 15,
            revision_invalidation_ratio=None,
            revision_target_arrival_id=None,
            revision_policy_slot=None,
            steps=long_steps,
            coalesced_suffix_steps=(),
            standalone_latency_seconds=tau_long,
            standalone_compute_cost=units_long,
            standalone_cost_usd=usd_long,
        )
    ]

    tau_short = 4.0
    for k in range(1, num_brief + 1):
        short_step = StepBlueprint(
            step_index=0,
            thinking_duration_seconds=tau_short,
            input_observation_tokens=0,
            output_generation_tokens=100,
            tool_duration_seconds=0.0,
            effect_timing=EffectTiming.READ_ONLY,
            explicit_read_slots=frozenset(),
            explicit_write_slots=frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
        )
        s_lat, s_units, s_usd = compute_standalone_reference(
            pricing, 100, [(0, 100, tau_short, 0.0)]
        )
        orth_vec = [0.0] * 16
        orth_vec[k] = 1.0
        arrivals.append(
            TaskArrival(
                arrival_id=k,
                arrival_time_seconds=k * delta_gap,
                arrival_input_tokens=100,
                tool_call_count=0,
                semantic_vector=tuple(orth_vec),
                revision_invalidation_ratio=None,
                revision_target_arrival_id=None,
                revision_policy_slot=None,
                steps=(short_step,),
                coalesced_suffix_steps=(),
                standalone_latency_seconds=s_lat,
                standalone_compute_cost=s_units,
                standalone_cost_usd=s_usd,
            )
        )

    workload = EpisodeWorkload(
        episode_seed=777,
        initial_history_tokens=0,
        initial_resource_count=8,
        evolved_resource_count=8,
        arrivals=tuple(arrivals),
        empirical_pairwise_conflict_rate=0.0,
    )

    assert tau_short + tau_chk < delta_gap
    assert num_brief * delta_gap + tau_short + tau_chk < tau_long

    # 1. Queueing exact formula:
    queue_metrics = run_single_episode(
        cfg.with_strategy(ConcurrencyStrategy.INTRA_SESSION_QUEUEING), workload, 0, 1
    )
    expected_queue_rho = (
        1.0
        + (num_brief * tau_long - 0.5 * num_brief * (num_brief + 1) * delta_gap) / tau_short
        + 0.5 * num_brief * (num_brief + 1)
    ) / (num_brief + 1)
    assert queue_metrics.mean_latency_amplification == pytest.approx(expected_queue_rho, rel=1e-7)

    # 2. Pure Buffered strict OCC (without arrival delay) matches Proposition 3(2):
    occ_metrics = run_single_episode(
        cfg.with_strategy(ConcurrencyStrategy.BUFFERED_STRICT_OCC).with_override(
            "protocol.override_enable_arrival_coalescing", False
        ),
        workload,
        0,
        1,
    )
    assert occ_metrics.rebranch_count == 1
    assert occ_metrics.makespan_seconds == pytest.approx(2.0 * tau_long, rel=1e-7)

    # 3. O-Machine (Tier 2 only vs Full Tier 1 + Tier 2):
    alg_tier2 = run_single_episode(
        cfg.with_strategy(ConcurrencyStrategy.STAGED_COMMUTATIVE).with_override(
            "protocol.override_enable_tier1_filter", False
        ),
        workload,
        0,
        1,
    )
    expected_alg_rho = ((1.0 + tau_chk / tau_long) + num_brief * (1.0 + tau_chk / tau_short)) / (
        num_brief + 1
    )
    assert alg_tier2.rebranch_count == 0
    assert alg_tier2.mean_latency_amplification == pytest.approx(expected_alg_rho, rel=1e-7)

    alg_full = run_single_episode(
        cfg.with_strategy(ConcurrencyStrategy.STAGED_COMMUTATIVE), workload, 0, 1
    )
    assert alg_full.tier1_resolved_check_count == 1
    assert alg_full.mean_latency_amplification < alg_tier2.mean_latency_amplification
    assert alg_full.total_cost_usd < occ_metrics.total_cost_usd


def test_gaussian_roc_judge_matches_theoretical_error_rates_and_cross_domain_invariance() -> None:
    """Verify boundary ROC accuracy AND K-invariance of orthogonal cross-domain OnArrive checks."""
    contention = StateContentionConfig()
    pricing = PrefixCachePricingConfig()
    conflicting_suffix = CompactFootprint(
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset({1}),
        is_structured_read_only=False,
        summarized_step_count=4,
    )
    commuting_suffix = CompactFootprint(
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset({9}),
        implicit_read_slots=frozenset(),
        implicit_write_slots=frozenset(),
        is_structured_read_only=False,
        summarized_step_count=4,
    )
    traj_fp = CompactFootprint(
        explicit_read_slots=frozenset(),
        explicit_write_slots=frozenset(),
        implicit_read_slots=frozenset({1}),
        implicit_write_slots=frozenset(),
        is_structured_read_only=False,
        summarized_step_count=6,
    )

    for theta in (0.05, 0.25, 0.70):
        v_cfg = ValidatorPredicateConfig(
            target_judge_accuracy=0.90,
            commutativity_threshold=theta,
        )
        expected_fn, expected_fp = theoretical_gaussian_roc_error_rates(
            v_cfg.discriminability_d_prime, theta, negative_latent_mu=0.0
        )
        validator = TwoTierValidator(v_cfg, contention, pricing, rng=np.random.default_rng(999))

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

    # Verify cross-domain orthogonal OnArrive checks do not suffer compound false-merge blowup
    # even when K = 14 unrelated background branches are active simultaneously:
    v_arr_cfg = ValidatorPredicateConfig(
        target_judge_accuracy=0.96,
        semantic_boundary_cosine=0.70,
        commutativity_threshold=0.15,
        arrival_commutativity_threshold=0.80,
    )
    rng = np.random.default_rng(2026)
    validator = TwoTierValidator(v_arr_cfg, contention, pricing, rng=rng)
    basis = np.eye(16, dtype=np.float64)
    incoming_step = StepBlueprint(
        0,
        2.0,
        0,
        100,
        0.0,
        EffectTiming.READ_ONLY,
        frozenset(),
        frozenset(),
        frozenset(),
        frozenset(),
    )
    incoming = TaskArrival(
        arrival_id=99,
        arrival_time_seconds=10.0,
        arrival_input_tokens=80,
        tool_call_count=0,
        semantic_vector=tuple(float(x) for x in basis[0]),
        revision_invalidation_ratio=None,
        revision_target_arrival_id=None,
        revision_policy_slot=None,
        steps=(incoming_step,),
        coalesced_suffix_steps=(),
        standalone_latency_seconds=2.0,
        standalone_compute_cost=500.0,
        standalone_cost_usd=0.001,
    )
    bg_footprints = [
        CompactFootprint(
            explicit_read_slots=frozenset({b}),
            explicit_write_slots=frozenset({b}),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
            is_structured_read_only=False,
            summarized_step_count=3,
            summarized_content_tokens=400,
            intent_vectors=(tuple(float(x) for x in basis[b]),),
        )
        for b in range(1, 15)
    ]
    false_merges_across_14_branches = 0
    trials = 500
    for _ in range(trials):
        hit_any = any(
            validator.classify_arrival(
                incoming_arrival=incoming,
                active_batch_arrival_ids=frozenset({idx}),
                active_footprint=fp,
                enable_tier1_filter=True,
            ).decision.value
            == "coalesce"
            for idx, fp in enumerate(bg_footprints, start=1)
        )
        if hit_any:
            false_merges_across_14_branches += 1
    assert false_merges_across_14_branches / trials < 0.01
