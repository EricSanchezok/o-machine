"""Unified continuous preset configurations for Main Comparisons, Scaling Laws, and Ablations.

Organized into three orthogonal, zero-redundancy groups:
  1. Group 1 — End-to-End Main Comparison (`canonical_mixed_stream`, `randomized_ensemble`)
  2. Group 2 — Four Core Physical Scaling & Boundary Laws (`arrival_load_sweep`,
     `deep_thinking_tail_sweep`, `zipf_contention_sweep`, `immediate_barrier_sweep`)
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
    IntegerDist,
    LogNormalDist,
    WeibullDist,
)


@dataclass(frozen=True)
class NamedAblationVariant:
    """One named protocol configuration evaluated inside the Section 5.3 component ablation suite."""

    variant_label: str
    protocol: ProtocolRuntimeConfig


# ============================================================================
# Group 1: End-to-End Main Comparison (`canonical_mixed_stream` & `randomized_ensemble`)
# ============================================================================


def build_canonical_mixed_stream_preset(trials: int = 500) -> SimulationExperimentConfig:
    """Canonical frontier persistent-agent stream (128K context, up to 600s thinking & 3000s tools)."""
    return SimulationExperimentConfig(
        experiment_name="canonical_mixed_stream",
        description=(
            "Group 1 Main Comparison: Continuous ReAct stream (N=28, 128K persistent context, "
            "1s-600s thinking, 0.2s-3000s tools, 1s-10s judge, continuous beta revisions, Zipf skew 1.05)."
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
            mid_flight_revision_probability=0.18,
            revision_invalidation_ratio=BetaInvalidationDist(
                cancel_probability=0.30, alpha=2.0, beta=3.0
            ),
        ),
        state_contention=StateContentionConfig(
            total_state_slots=64,
            slot_access_skew_zipf_exponent=1.05,
            implicit_dependency_probability=0.35,
        ),
        pricing=PrefixCachePricingConfig(
            initial_history_tokens=128_000,
            usd_per_million_uncached_input_tokens=2.50,
            cached_prefill_discount=0.10,
            output_token_cost_weight=4.00,
        ),
        validator=ValidatorPredicateConfig(
            target_judge_accuracy=0.96,
            commutativity_threshold=0.15,
            arrival_commutativity_threshold=0.80,
            tier2_latency_seconds=LogNormalDist(median=2.4, sigma=0.45, low=1.0, high=10.0),
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2, max_concurrent_trajectories=None),
    )


def build_randomized_ensemble_preset(trials: int = 2000) -> SimulationExperimentConfig:
    """2,000-World Latin-Hypercube Ensemble spanning 8K-1M context, 600s thinking, 3000s tools."""
    return replace(
        build_canonical_mixed_stream_preset(trials=trials),
        experiment_name="randomized_ensemble",
        description=(
            "Group 1 Main Comparison: 2,000-world Latin-hypercube ensemble across 15 continuous "
            "hyperparameters (8K-1M context, 1s-600s thinking, 0.2s-3000s tools, 1s-10s judge)."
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


def build_zipf_contention_sweep_preset(trials: int = 250) -> SimulationExperimentConfig:
    """Scaling Law 3: Sweeps Zipf resource hot-spot skew zeta from uniform (0.0) to extreme (2.8)."""
    base = build_canonical_mixed_stream_preset(trials=trials)
    return replace(
        base,
        experiment_name="zipf_contention_sweep",
        description=(
            "Group 2 Scaling (c): Sweeps continuous Zipf hot-spot skew exponent across [0.0, 2.8] "
            "over 24 shared state resources to trace the concurrency phase transition."
        ),
        task=replace(base.task, write_effect_probability=0.75),
        arrival_stream=replace(base.arrival_stream, mid_flight_revision_probability=0.05),
        state_contention=replace(base.state_contention, total_state_slots=24),
        sweep_axis=ParameterSweepAxis(
            parameter_path="state_contention.slot_access_skew_zipf_exponent",
            display_label="Zipf hot-spot skew exponent",
            values=(0.0, 0.9, 1.4, 1.9, 2.5, 3.5),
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
        arrival_stream=replace(base.arrival_stream, mid_flight_revision_probability=0.25),
        state_contention=replace(
            base.state_contention,
            total_state_slots=36,
            slot_access_skew_zipf_exponent=1.20,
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
            total_state_slots=32,
            slot_access_skew_zipf_exponent=1.35,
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
    "zipf_contention_sweep": build_zipf_contention_sweep_preset,
    "immediate_barrier_sweep": build_immediate_barrier_sweep_preset,
    "component_ablations": build_component_ablations_preset,
    "threshold_theta_sweep": build_threshold_theta_sweep_preset,
    "threshold_theta_coupled_sweep": build_threshold_theta_coupled_sweep_preset,
    "judge_accuracy_sweep": build_judge_accuracy_sweep_preset,
    "judge_accuracy_slow10s_sweep": build_judge_accuracy_slow10s_sweep_preset,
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
