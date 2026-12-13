"""Unified continuous preset configurations for Main Comparisons, Scaling Laws, and Ablations.

Organized into three orthogonal, zero-redundancy groups:
  1. Group 1 — End-to-End Main Comparison (`canonical_mixed_stream`, `randomized_ensemble`)
  2. Group 2 — Four Core Physical Scaling & Boundary Laws (`arrival_load_sweep`,
     `deep_thinking_tail_sweep`, `resource_contention_sweep`, `immediate_barrier_sweep`)
  3. Group 3 — Component Ablations & Judge Robustness (`component_ablations`,
     `threshold_theta_sweep`, `threshold_theta_coupled_sweep`,
     `judge_accuracy_sweep`, `judge_accuracy_slow10s_sweep`)
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, replace

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    ParameterSweepAxis,
    PrefixCachePricingConfig,
    ProtocolRuntimeConfig,
    RandomizedEnsembleConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    UnifiedTaskConfig,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import (
    BetaInvalidationDist,
    ConstantDist,
    IntegerDist,
    LogNormalDist,
    WeibullDist,
)


@dataclass(frozen=True)
class NamedAblationVariant:
    """One named protocol configuration evaluated inside the Section 5.3 component ablation suite."""

    variant_label: str
    protocol: ProtocolRuntimeConfig


@dataclass(frozen=True)
class NamedJudgeCostVariant:
    """One named judge pricing / footprint configuration for Appendix C cost-boundary analysis."""

    variant_label: str
    strategy: ConcurrencyStrategy
    validator: ValidatorPredicateConfig | None = None


# ============================================================================
# Group 1: End-to-End Main Comparison (`canonical_mixed_stream` & `randomized_ensemble`)
# ============================================================================


def build_canonical_mixed_stream_preset(trials: int = 500) -> SimulationExperimentConfig:
    """Canonical frontier persistent-agent stream on an evolving Pitman-Yor semantic hypersphere."""
    return SimulationExperimentConfig(
        experiment_name="canonical_mixed_stream",
        description=(
            "Group 1 Main Comparison: Evolving ReAct stream (N=28, sampled 8K-1M context, "
            "1s-600s thinking, 0.2s-3000s tools, Pitman-Yor + recency resources on S^15, "
            "exposure-driven continuous beta revisions, 1s-10s Tier 2 judge)."
        ),
        num_monte_carlo_trials=trials,
        task=UnifiedTaskConfig(
            tool_call_count=IntegerDist(
                LogNormalDist(median=2.0, sigma=1.05, low=0.0, high=24.0),
                min_value=0,
                max_value=24,
            ),
            step_thinking_seconds=LogNormalDist(median=12.0, sigma=1.15, low=1.0, high=600.0),
            complexity_thinking_correlation=0.35,
            tool_execution_seconds=LogNormalDist(median=6.0, sigma=1.45, low=0.2, high=3000.0),
            tool_observation_tokens=LogNormalDist(median=1200.0, sigma=1.0, low=64.0, high=32768.0),
            write_effect_probability=0.55,
            immediate_write_fraction=0.18,
            immediate_positional_tilt=2.20,
        ),
        arrival_stream=ArrivalStreamConfig(
            arrival_count=28,
            inter_arrival_seconds=WeibullDist(mean=75.0, shape=0.72, low=2.0, high=900.0),
            revision_hazard_rate=0.085,
            revision_invalidation_ratio=BetaInvalidationDist(
                cancel_probability=0.30, alpha=2.0, beta=3.0
            ),
        ),
        state_contention=StateContentionConfig(
            crp_innovation_concentration=4.5,
            pitman_yor_discount=0.35,
            temporal_recency_weight=2.5,
            temporal_recency_half_life_seconds=180.0,
            working_set_complexity_scale=0.45,
            semantic_embedding_dim=16,
            topic_cluster_concentration=0.72,
            implicit_dependency_probability=0.35,
        ),
        pricing=PrefixCachePricingConfig(
            usd_per_million_uncached_input_tokens=2.50,
            cached_prefill_discount=0.10,
            output_token_cost_weight=4.00,
        ),
        validator=ValidatorPredicateConfig(
            target_judge_accuracy=0.96,
            semantic_boundary_cosine=0.70,
            commutativity_threshold=0.15,
            arrival_commutativity_threshold=0.80,
            tier2_latency_seconds=LogNormalDist(median=2.4, sigma=0.45, low=1.0, high=10.0),
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2, max_concurrent_trajectories=None),
    )


def build_randomized_ensemble_preset(trials: int = 2000) -> SimulationExperimentConfig:
    """2,000-World 17-D Latin-Hypercube Ensemble spanning evolving frontier persistent-agent worlds."""
    return replace(
        build_canonical_mixed_stream_preset(trials=trials),
        experiment_name="randomized_ensemble",
        description=(
            "Group 1 Main Comparison: 2,000-world 17-D Latin-hypercube ensemble across evolving "
            "Pitman-Yor resources, 8K-1M context, 1s-600s thinking, 0.2s-3000s tools, 1s-10s judge."
        ),
        randomized_ensemble=RandomizedEnsembleConfig(enabled=True),
    )


# ============================================================================
# Group 2: Four Core Physical Scaling & Boundary Sweeps (Figure 3)
# ============================================================================


def build_arrival_load_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Scaling Law 1: Sweeps incoming event traffic rate from 10 to 160 messages/hour."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    mean_gaps_seconds = (360.0, 180.0, 90.0, 45.0, 22.5)
    return replace(
        base,
        experiment_name="arrival_load_sweep",
        description=(
            "Group 2 Scaling (a): Sweeps bursty inter-arrival mean gap from 360s (10 msgs/hr) "
            "down to 22.5s (160 msgs/hr)."
        ),
        sweep_axis=ParameterSweepAxis(
            parameter_path="arrival_stream.inter_arrival_seconds",
            display_label="Mean inter-arrival gap (seconds)",
            values=tuple(
                WeibullDist(mean=g, shape=0.72, low=1.5, high=g * 8.0) for g in mean_gaps_seconds
            ),
        ),
    )


def build_deep_thinking_tail_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Scaling Law 2: Sweeps per-step reasoning depth up to heavy 600s deep-thinking workloads."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    medians = (4.0, 12.0, 30.0, 75.0, 150.0)
    return replace(
        base,
        experiment_name="deep_thinking_tail_sweep",
        description=(
            "Group 2 Scaling (b): Sweeps per-step reasoning duration median from 4s to 150s "
            "(with heavy tails reaching 600s deep-thinking turns)."
        ),
        sweep_axis=ParameterSweepAxis(
            parameter_path="task.step_thinking_seconds",
            display_label="Step thinking median (seconds)",
            values=tuple(LogNormalDist(median=m, sigma=1.15, low=1.0, high=600.0) for m in medians),
        ),
    )


def build_resource_contention_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Scaling Law 3: Sweeps CRP innovation rate theta_crp from wide-open (32) to hot-spot (0.05)."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="resource_contention_sweep",
        description=(
            "Group 2 Scaling (c): Sweeps CRP resource innovation concentration theta_crp "
            "across [32.0, 0.05] to trace the emergent state-conflict phase transition."
        ),
        task=replace(base.task, write_effect_probability=0.75),
        arrival_stream=replace(base.arrival_stream, revision_hazard_rate=0.025),
        state_contention=replace(base.state_contention, pitman_yor_discount=0.0),
        sweep_axis=ParameterSweepAxis(
            parameter_path="state_contention.crp_innovation_concentration",
            display_label="CRP resource innovation concentration",
            values=(32.0, 10.0, 3.5, 1.2, 0.35, 0.05),
        ),
    )


def build_immediate_barrier_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Scaling Law 4: Sweeps non-deferrable immediate write fraction p_imm across [0.0, 1.0]."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="immediate_barrier_sweep",
        description=(
            "Group 2 Scaling (d): Sweeps immediate_write_fraction p_imm from 0% (fully stageable) "
            "to 100% (all external writes require immediate live barriers)."
        ),
        task=replace(base.task, immediate_positional_tilt=0.0, write_effect_probability=0.65),
        sweep_axis=ParameterSweepAxis(
            parameter_path="task.immediate_write_fraction",
            display_label="Immediate write fraction p_imm",
            values=(0.0, 0.2, 0.4, 0.6, 0.8, 1.0),
        ),
    )


# ============================================================================
# Group 3: Component Ablations (Table 3) & Judge Robustness (Figure 4)
# ============================================================================


def build_component_ablations_preset(trials: int = 500) -> SimulationExperimentConfig:
    """Section 5.3 Component Ablation Table workload (rich revisions, contention, and barriers)."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="component_ablations",
        description=(
            "Group 3 Table: Isolates effect staging, arrival coalescing, Tier 1 structural "
            "filtering, and early semantic barriers in seconds, USD ($), violation %, and leaks."
        ),
        compared_strategies=(ConcurrencyStrategy.STAGED_COMMUTATIVE,),
        task=replace(
            base.task,
            write_effect_probability=0.65,
            immediate_write_fraction=0.30,
            immediate_positional_tilt=0.25,
        ),
        arrival_stream=replace(base.arrival_stream, revision_hazard_rate=0.13),
        state_contention=replace(
            base.state_contention,
            crp_innovation_concentration=2.4,
            implicit_dependency_probability=0.35,
        ),
    )


def build_threshold_theta_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Group 3 Sensitivity (a): Sweeps commit fail-closed threshold theta_val (decoupled arrival)."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="threshold_theta_sweep",
        description=(
            "Group 3 Sensitivity (a): Sweeps commit fail-closed threshold theta_val across "
            "[0.01, 0.90] with decoupled arrival gate (theta_arr=0.80) at 93% judge accuracy."
        ),
        compared_strategies=(ConcurrencyStrategy.STAGED_COMMUTATIVE,),
        state_contention=replace(
            base.state_contention,
            crp_innovation_concentration=2.0,
            topic_cluster_concentration=0.80,
            implicit_dependency_probability=0.65,
        ),
        validator=replace(
            base.validator,
            target_judge_accuracy=0.93,
            arrival_commutativity_threshold=0.80,
        ),
        sweep_axis=ParameterSweepAxis(
            parameter_path="validator.commutativity_threshold",
            display_label="Commit fail-closed threshold theta_val",
            values=(0.01, 0.05, 0.15, 0.30, 0.50, 0.75, 0.90),
        ),
    )


def build_threshold_theta_coupled_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Companion sweep coupling theta_arr == theta_val to demonstrate asymmetric gate necessity."""
    base = build_threshold_theta_sweep_preset(trials=trials)
    return replace(
        base,
        experiment_name="threshold_theta_coupled_sweep",
        description="Companion coupled threshold sweep (theta_arr == theta_val).",
        validator=replace(base.validator, arrival_commutativity_threshold=None),
    )


def build_judge_accuracy_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Group 3 Sensitivity (b): Sweeps lightweight judge accuracy from 75% to 99% (median 2.4s)."""
    base = build_threshold_theta_sweep_preset(trials=trials)
    return replace(
        base,
        experiment_name="judge_accuracy_sweep",
        description=(
            "Group 3 Sensitivity (b): Sweeps Tier 2 lightweight judge accuracy across "
            "[75%, 99%] at fixed fail-closed threshold theta_val=0.15 (median 2.4s judge latency)."
        ),
        validator=replace(base.validator, commutativity_threshold=0.15),
        sweep_axis=ParameterSweepAxis(
            parameter_path="validator.target_judge_accuracy",
            display_label="Lightweight judge accuracy",
            values=(0.75, 0.82, 0.88, 0.93, 0.96, 0.99),
        ),
    )


def build_judge_accuracy_slow10s_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Companion judge accuracy sweep under heavy 7.5s-10s judge network/reasoning latency."""
    base = build_judge_accuracy_sweep_preset(trials=trials)
    return replace(
        base,
        experiment_name="judge_accuracy_slow10s_sweep",
        description="Companion judge accuracy sweep under slow 7.5s-median (up to 10s) judge delay.",
        validator=replace(
            base.validator,
            tier2_latency_seconds=LogNormalDist(median=7.5, sigma=0.25, low=4.0, high=10.0),
        ),
    )


def build_judge_latency_boundary_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Appendix C (a): Sweeps extreme Tier 2 judge latency from 1s up to 120s past arrival gap."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="judge_latency_boundary_sweep",
        description=(
            "Appendix C (a): Sweeps Tier 2 judge latency across [1s, 120s] to expose the "
            "commit-gate saturation boundary when judge delay exceeds mean arrival spacing (75s)."
        ),
        compared_strategies=(
            ConcurrencyStrategy.INTRA_SESSION_QUEUEING,
            ConcurrencyStrategy.BUFFERED_STRICT_OCC,
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
        ),
        sweep_axis=ParameterSweepAxis(
            parameter_path="validator.tier2_latency_seconds",
            display_label="Tier 2 judge latency (seconds)",
            values=tuple(ConstantDist(d) for d in (1.0, 2.4, 10.0, 30.0, 60.0, 120.0)),
        ),
    )


def build_judge_cost_footprint_ablation_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Appendix C (b): Contrasts compact footprints F_u vs. full-history Tier 2 judge USD costs."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="judge_cost_footprint_ablation",
        description=(
            "Appendix C (b): Evaluates Flash, Frontier, and 100x Opus-class judges with compact "
            "footprints F_u versus full-history raw context judging."
        ),
        compared_strategies=(ConcurrencyStrategy.STAGED_COMMUTATIVE,),
    )


def judge_cost_footprint_variants(
    base_validator: ValidatorPredicateConfig,
) -> tuple[NamedJudgeCostVariant, ...]:
    """Return reference baselines and 7 judge-price / footprint configurations for Appendix C."""
    return (
        NamedJudgeCostVariant("queue_ref", ConcurrencyStrategy.INTRA_SESSION_QUEUEING, None),
        NamedJudgeCostVariant("strict_occ_ref", ConcurrencyStrategy.BUFFERED_STRICT_OCC, None),
        NamedJudgeCostVariant(
            "flash_compact",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=True,
                judge_usd_per_million_input_tokens=0.15,
                judge_usd_per_million_output_tokens=0.60,
            ),
        ),
        NamedJudgeCostVariant(
            "frontier_compact",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=True,
                judge_usd_per_million_input_tokens=2.50,
                judge_usd_per_million_output_tokens=10.00,
            ),
        ),
        NamedJudgeCostVariant(
            "opus_compact",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=True,
                judge_usd_per_million_input_tokens=15.00,
                judge_usd_per_million_output_tokens=75.00,
            ),
        ),
        NamedJudgeCostVariant(
            "flash_full_cached",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=False,
                full_history_judge_cache_discount=0.10,
                judge_usd_per_million_input_tokens=0.15,
                judge_usd_per_million_output_tokens=0.60,
            ),
        ),
        NamedJudgeCostVariant(
            "flash_full_uncached",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=False,
                full_history_judge_cache_discount=1.00,
                judge_usd_per_million_input_tokens=0.15,
                judge_usd_per_million_output_tokens=0.60,
            ),
        ),
        NamedJudgeCostVariant(
            "frontier_full_cached",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=False,
                full_history_judge_cache_discount=0.10,
                judge_usd_per_million_input_tokens=2.50,
                judge_usd_per_million_output_tokens=10.00,
            ),
        ),
        NamedJudgeCostVariant(
            "frontier_full_uncached",
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
            replace(
                base_validator,
                use_compact_footprint=False,
                full_history_judge_cache_discount=1.00,
                judge_usd_per_million_input_tokens=2.50,
                judge_usd_per_million_output_tokens=10.00,
            ),
        ),
    )


def component_ablation_variants(
    base_protocol: ProtocolRuntimeConfig,
) -> tuple[NamedAblationVariant, ...]:
    """Return the five named protocol configurations compared in Table 3."""
    full = replace(base_protocol, strategy=ConcurrencyStrategy.STAGED_COMMUTATIVE)
    return (
        NamedAblationVariant("full_method", full),
        NamedAblationVariant(
            "no_effect_staging",
            replace(full, override_enable_effect_staging=False),
        ),
        NamedAblationVariant(
            "no_arrival_coalescing",
            replace(full, override_enable_arrival_coalescing=False),
        ),
        NamedAblationVariant(
            "no_tier1_filter",
            replace(full, override_enable_tier1_filter=False),
        ),
        NamedAblationVariant(
            "no_early_barrier",
            replace(full, override_enable_early_immediate_barrier=False),
        ),
    )


PresetBuilder = Callable[[int], SimulationExperimentConfig]

PRESET_REGISTRY: dict[str, PresetBuilder] = {
    "canonical_mixed_stream": build_canonical_mixed_stream_preset,
    "randomized_ensemble": build_randomized_ensemble_preset,
    "arrival_load_sweep": build_arrival_load_sweep_preset,
    "deep_thinking_tail_sweep": build_deep_thinking_tail_sweep_preset,
    "resource_contention_sweep": build_resource_contention_sweep_preset,
    "immediate_barrier_sweep": build_immediate_barrier_sweep_preset,
    "component_ablations": build_component_ablations_preset,
    "threshold_theta_sweep": build_threshold_theta_sweep_preset,
    "threshold_theta_coupled_sweep": build_threshold_theta_coupled_sweep_preset,
    "judge_accuracy_sweep": build_judge_accuracy_sweep_preset,
    "judge_accuracy_slow10s_sweep": build_judge_accuracy_slow10s_sweep_preset,
    "judge_latency_boundary_sweep": build_judge_latency_boundary_sweep_preset,
    "judge_cost_footprint_ablation": build_judge_cost_footprint_ablation_preset,
}


def list_preset_names() -> tuple[str, ...]:
    return tuple(PRESET_REGISTRY.keys())


def build_preset_config(preset_name: str, trials: int | None = None) -> SimulationExperimentConfig:
    if preset_name not in PRESET_REGISTRY:
        available = ", ".join(list_preset_names())
        raise KeyError(f"Unknown preset {preset_name!r}. Available presets: {available}")
    if trials is None:
        return PRESET_REGISTRY[preset_name]()  # type: ignore[call-arg]
    return PRESET_REGISTRY[preset_name](trials)
