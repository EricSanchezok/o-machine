"""Standard preset configurations for Main Comparisons, Controlled Regimes, and Ablations.

Organized into three clear groups:
  1. Main End-to-End Comparison Suites (`main_w1_*` .. `main_w4_randomized_ensemble`)
  2. Controlled Single-Axis Operating Regimes (`orthogonal_interleaving`, `mid_flight_revision`,
     `shared_state_conflict`, `immediate_barrier_mix`)
  3. Section 5.3 Ablation & Sensitivity Suites (`component_ablations`, `threshold_theta_sweep`,
     `judge_discriminability_sweep`, `rebranch_cap_sweep`)
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, replace

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    ImmediateStepPlacement,
    ParameterSweepAxis,
    PrefixCacheCostConfig,
    ProtocolRuntimeConfig,
    RandomizedEnsembleConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    TaskProfileConfig,
    ValidatorErrorMode,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import (
    ConstantDist,
    ExponentialDist,
    IntegerDist,
    TruncatedNormalDist,
)


@dataclass(frozen=True)
class NamedAblationVariant:
    """One named protocol configuration evaluated inside the Section 5.3 component ablation suite."""

    variant_label: str
    protocol: ProtocolRuntimeConfig


# ============================================================================
# Group 1: Main End-to-End Comparison Workloads (W1 - W4)
# ============================================================================


def build_main_w1_low_contention_preset(trials: int = 100) -> SimulationExperimentConfig:
    """W1: Daily persistent-agent mix (long background tasks + frequent orthogonal short queries)."""
    return SimulationExperimentConfig(
        experiment_name="main_w1_low_contention",
        description=(
            "Main Comparison W1: Low-contention mixed arrival stream (N=24) combining multi-step "
            "background tasks with frequent orthogonal brief queries and occasional revisions."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=24,
            inter_arrival_seconds=ExponentialDist(mean=7.5, low=0.4, high=40.0),
            long_task_probability=0.25,
            mid_flight_revision_probability=0.10,
            full_cancellation_probability=0.30,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.2, std=0.6, low=0.8, high=5.0),
            tool_duration_seconds=TruncatedNormalDist(mean=0.3, std=0.1, low=0.05, high=1.2),
            write_step_ratio=0.15,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(
                TruncatedNormalDist(mean=8.0, std=2.0, low=5.0, high=14.0),
                min_value=5,
                max_value=14,
            ),
            thinking_duration_seconds=TruncatedNormalDist(mean=7.5, std=2.5, low=2.5, high=25.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.4, std=0.5, low=0.2, high=5.0),
            write_step_ratio=0.75,
            immediate_fraction_of_writes=0.05,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=64,
            explicit_pairwise_conflict_probability=0.05,
            implicit_dependency_probability=0.25,
        ),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.04,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )


def build_main_w2_revision_heavy_preset(trials: int = 100) -> SimulationExperimentConfig:
    """W2: Interactive collaboration stream with frequent mid-flight revisions and retractions."""
    return SimulationExperimentConfig(
        experiment_name="main_w2_revision_heavy",
        description=(
            "Main Comparison W2: Revision-heavy interactive stream (N=24) with frequent mid-flight "
            "modifications and cancellations overlapping ongoing multi-step write workflows."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=24,
            inter_arrival_seconds=ExponentialDist(mean=6.5, low=0.4, high=35.0),
            long_task_probability=0.35,
            mid_flight_revision_probability=0.35,
            full_cancellation_probability=0.35,
            coalesced_draft_reuse_ratio=0.85,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.4, std=0.6, low=0.8, high=5.5),
            tool_duration_seconds=TruncatedNormalDist(mean=0.3, std=0.1, low=0.05, high=1.2),
            write_step_ratio=0.20,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(
                TruncatedNormalDist(mean=8.0, std=1.8, low=5.0, high=14.0),
                min_value=5,
                max_value=14,
            ),
            thinking_duration_seconds=TruncatedNormalDist(mean=7.0, std=2.0, low=2.5, high=22.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.4, std=0.5, low=0.2, high=5.0),
            write_step_ratio=0.85,
            immediate_fraction_of_writes=0.05,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=48,
            explicit_pairwise_conflict_probability=0.12,
            implicit_dependency_probability=0.30,
        ),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.04,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )


def build_main_w3_contended_stateful_preset(trials: int = 100) -> SimulationExperimentConfig:
    """W3: High-contention stateful stream with Zipf hot-spots, implicit dependencies, and barriers."""
    return SimulationExperimentConfig(
        experiment_name="main_w3_contended_stateful",
        description=(
            "Main Comparison W3: Contended stateful stream (N=24) featuring Zipf hot-spot state "
            "slots, 40% implicit semantic dependencies, and 25% immediate external actions."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=24,
            inter_arrival_seconds=ExponentialDist(mean=6.0, low=0.4, high=30.0),
            long_task_probability=0.35,
            mid_flight_revision_probability=0.15,
            full_cancellation_probability=0.30,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(2.0), min_value=1, max_value=3),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.8, std=0.8, low=1.0, high=6.5),
            tool_duration_seconds=TruncatedNormalDist(mean=0.4, std=0.15, low=0.05, high=1.8),
            write_step_ratio=0.45,
            immediate_fraction_of_writes=0.10,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(
                TruncatedNormalDist(mean=7.0, std=1.8, low=4.0, high=12.0),
                min_value=4,
                max_value=12,
            ),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.5, std=2.0, low=2.0, high=20.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.3, std=0.4, low=0.2, high=4.5),
            write_step_ratio=0.80,
            immediate_fraction_of_writes=0.25,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=16,
            slot_access_skew_zipf_exponent=1.15,
            explicit_pairwise_conflict_probability=None,
            implicit_dependency_probability=0.40,
        ),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.05,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )


def build_main_w4_randomized_ensemble_preset(trials: int = 200) -> SimulationExperimentConfig:
    """W4: Randomized Parameter Ensemble across Normal, heavy-tailed LogNormal, and Bimodal worlds."""
    return SimulationExperimentConfig(
        experiment_name="main_w4_randomized_ensemble",
        description=(
            "Main Comparison W4: Randomized hyperparameter ensemble sampling random operating "
            "worlds and distribution families (TruncatedNormal, LogNormal, Bimodal) per trial."
        ),
        num_monte_carlo_trials=trials,
        randomized_ensemble=RandomizedEnsembleConfig(enabled=True),
    )


# ============================================================================
# Group 2: Controlled Single-Axis Operating Regimes (Section 5.1 / Figure 3)
# ============================================================================


def build_orthogonal_interleaving_preset(trials: int = 100) -> SimulationExperimentConfig:
    """Regime 1: One long deferrable task overlapped by K=5 orthogonal brief arrivals.

    Sweeps long-task step count across {6, 10, 14, 18} (tau_1 ~ 43s..130s > K*Delta ~ 21s)
    so all K brief arrivals genuinely overlap the active long task across every sweep point.
    """
    return SimulationExperimentConfig(
        experiment_name="orthogonal_interleaving",
        description=(
            "Regime 1 (Section 5.1): Long deferrable task overlapped by K=5 orthogonal brief "
            "queries while sweeping long-task step count (latency ratio tau_1 / tau_s)."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=6,
            inter_arrival_seconds=TruncatedNormalDist(mean=4.2, std=0.8, low=2.8, high=6.5),
            force_orthogonal_interleaving_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.0, std=0.4, low=1.0, high=3.5),
            step_input_tokens=TruncatedNormalDist(mean=180.0, std=40.0, low=64.0, high=400.0),
            step_output_tokens=TruncatedNormalDist(mean=120.0, std=30.0, low=32.0, high=300.0),
            tool_duration_seconds=TruncatedNormalDist(mean=0.25, std=0.08, low=0.05, high=0.6),
            read_slots_per_step=ConstantDist(1.0),
            write_slots_per_step=ConstantDist(1.0),
            write_step_ratio=0.0,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(10.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.0, std=1.2, low=3.5, high=12.0),
            step_input_tokens=TruncatedNormalDist(mean=450.0, std=100.0, low=128.0, high=1200.0),
            step_output_tokens=TruncatedNormalDist(mean=300.0, std=80.0, low=64.0, high=900.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.2, std=0.3, low=0.3, high=3.0),
            read_slots_per_step=ConstantDist(2.0),
            write_slots_per_step=ConstantDist(1.0),
            write_step_ratio=0.75,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=64,
            implicit_dependency_probability=0.0,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.03,
            arrival_false_negative_rate=0.02,
            arrival_false_positive_rate=0.02,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
        sweep_axis=ParameterSweepAxis(
            parameter_path="long_task_profile.step_count",
            display_label="Long-task step count",
            values=(ConstantDist(6.0), ConstantDist(10.0), ConstantDist(14.0), ConstantDist(18.0)),
        ),
    )


def build_mid_flight_revision_preset(trials: int = 100) -> SimulationExperimentConfig:
    """Regime 2: Long deferrable write task interrupted by a revision/cancellation at progress f."""
    return SimulationExperimentConfig(
        experiment_name="mid_flight_revision",
        description=(
            "Regime 2 (Section 5.1): Long deferrable write task interrupted at progress fraction "
            "f in {0.25, 0.50, 0.75} by a conflicting modification or cancellation, plus brief queries."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=4,
            inter_arrival_seconds=TruncatedNormalDist(mean=14.0, std=3.0, low=6.0, high=24.0),
            full_cancellation_probability=0.35,
            revision_arrival_progress_ratio=ConstantDist(0.50),
            coalesced_draft_reuse_ratio=0.85,
            coalesced_revision_suffix_steps=IntegerDist(
                ConstantDist(1.0), min_value=1, max_value=2
            ),
            standalone_revision_steps=IntegerDist(ConstantDist(1.0), min_value=1, max_value=2),
            force_single_target_revision_pattern=True,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.5, std=0.6, low=1.0, high=5.0),
            step_input_tokens=TruncatedNormalDist(mean=200.0, std=50.0, low=64.0, high=500.0),
            step_output_tokens=TruncatedNormalDist(mean=140.0, std=40.0, low=32.0, high=350.0),
            tool_duration_seconds=TruncatedNormalDist(mean=0.3, std=0.1, low=0.05, high=1.0),
            write_step_ratio=0.0,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=ConstantDist(8.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=7.0, std=1.5, low=3.5, high=14.0),
            step_input_tokens=TruncatedNormalDist(mean=480.0, std=120.0, low=128.0, high=1200.0),
            step_output_tokens=TruncatedNormalDist(mean=320.0, std=90.0, low=64.0, high=900.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.5, std=0.4, low=0.3, high=4.0),
            write_step_ratio=0.90,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=64,
            implicit_dependency_probability=0.2,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.04,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
        sweep_axis=ParameterSweepAxis(
            parameter_path="arrival_stream.revision_arrival_progress_ratio",
            display_label="Revision progress fraction f",
            values=(ConstantDist(0.25), ConstantDist(0.50), ConstantDist(0.75)),
        ),
    )


def build_shared_state_conflict_preset(trials: int = 100) -> SimulationExperimentConfig:
    """Regime 3: Concurrent arrival stream sweeping pairwise semantic conflict probability p_conf."""
    return SimulationExperimentConfig(
        experiment_name="shared_state_conflict",
        description=(
            "Regime 3 (Section 5.1): Concurrent multi-step arrivals sweeping calibrated pairwise "
            "semantic conflict probability p_conf across [0.0, 1.0]."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=16,
            inter_arrival_seconds=ExponentialDist(mean=6.0, low=0.5, high=30.0),
            long_task_probability=0.35,
            mid_flight_revision_probability=0.0,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(2.0), min_value=1, max_value=3),
            thinking_duration_seconds=TruncatedNormalDist(mean=3.0, std=0.8, low=1.0, high=7.0),
            step_input_tokens=TruncatedNormalDist(mean=260.0, std=70.0, low=64.0, high=700.0),
            step_output_tokens=TruncatedNormalDist(mean=180.0, std=50.0, low=32.0, high=500.0),
            tool_duration_seconds=TruncatedNormalDist(mean=0.5, std=0.2, low=0.1, high=2.0),
            write_step_ratio=0.50,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(
                TruncatedNormalDist(mean=6.0, std=1.5, low=4.0, high=10.0),
                min_value=4,
                max_value=10,
            ),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.0, std=2.0, low=2.0, high=16.0),
            step_input_tokens=TruncatedNormalDist(mean=450.0, std=120.0, low=128.0, high=1200.0),
            step_output_tokens=TruncatedNormalDist(mean=280.0, std=80.0, low=64.0, high=800.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.2, std=0.4, low=0.2, high=4.0),
            write_step_ratio=0.70,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=32,
            explicit_pairwise_conflict_probability=0.25,
            implicit_dependency_probability=0.35,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.05,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
        sweep_axis=ParameterSweepAxis(
            parameter_path="state_contention.explicit_pairwise_conflict_probability",
            display_label="Pairwise conflict probability p_conf",
            values=(0.0, 0.1, 0.25, 0.5, 0.75, 1.0),
        ),
    )


def build_immediate_barrier_mix_preset(trials: int = 100) -> SimulationExperimentConfig:
    """Regime 4: Mixed orthogonal & conflicting stream varying immediate-write ratio p_imm."""
    return SimulationExperimentConfig(
        experiment_name="immediate_barrier_mix",
        description=(
            "Regime 4 (Section 5.1): Mixed stream sweeping immediate_fraction_of_writes (p_imm) "
            "across [0.0, 0.8] with moderate contention."
        ),
        num_monte_carlo_trials=trials,
        arrival_stream=ArrivalStreamConfig(
            arrival_count=16,
            inter_arrival_seconds=ExponentialDist(mean=6.5, low=0.5, high=30.0),
            long_task_probability=0.35,
            mid_flight_revision_probability=0.05,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.5, std=0.6, low=1.0, high=6.0),
            step_input_tokens=TruncatedNormalDist(mean=220.0, std=60.0, low=64.0, high=600.0),
            step_output_tokens=TruncatedNormalDist(mean=140.0, std=40.0, low=32.0, high=400.0),
            tool_duration_seconds=TruncatedNormalDist(mean=0.4, std=0.15, low=0.05, high=1.5),
            write_step_ratio=0.25,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(
                TruncatedNormalDist(mean=7.0, std=1.5, low=4.0, high=12.0),
                min_value=4,
                max_value=12,
            ),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.0, std=2.0, low=2.0, high=18.0),
            step_input_tokens=TruncatedNormalDist(mean=450.0, std=120.0, low=128.0, high=1200.0),
            step_output_tokens=TruncatedNormalDist(mean=280.0, std=80.0, low=64.0, high=800.0),
            tool_duration_seconds=TruncatedNormalDist(mean=1.2, std=0.4, low=0.2, high=4.0),
            write_step_ratio=0.75,
            immediate_fraction_of_writes=0.2,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=32,
            explicit_pairwise_conflict_probability=0.20,
            implicit_dependency_probability=0.30,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.05,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
        sweep_axis=ParameterSweepAxis(
            parameter_path="long_task_profile.immediate_fraction_of_writes",
            display_label="Immediate write fraction p_imm",
            values=(0.0, 0.2, 0.4, 0.6, 0.8),
        ),
    )


# ============================================================================
# Group 3: Section 5.3 Ablation & Sensitivity Suites
# ============================================================================


def build_component_ablations_base_config(trials: int = 120) -> SimulationExperimentConfig:
    """Section 5.3 Component Ablations base workload (mixes revisions, contention, and barriers)."""
    return SimulationExperimentConfig(
        experiment_name="component_ablations",
        description=(
            "Section 5.3 Component Ablations: Isolates effect staging, arrival coalescing, "
            "Tier 1 structural filtering, and early-barrier validation on a rich mixed stream."
        ),
        num_monte_carlo_trials=trials,
        compared_strategies=(ConcurrencyStrategy.STAGED_COMMUTATIVE,),
        arrival_stream=ArrivalStreamConfig(
            arrival_count=18,
            inter_arrival_seconds=ExponentialDist(mean=5.5, low=0.5, high=24.0),
            long_task_probability=0.40,
            mid_flight_revision_probability=0.25,
            full_cancellation_probability=0.35,
            coalesced_draft_reuse_ratio=0.85,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=ConstantDist(1.0),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.5, std=0.6, low=1.0, high=5.0),
            write_step_ratio=0.25,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(7.0), min_value=5, max_value=10),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.5, std=1.8, low=2.5, high=16.0),
            write_step_ratio=0.80,
            immediate_fraction_of_writes=0.35,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=24,
            explicit_pairwise_conflict_probability=0.25,
            implicit_dependency_probability=0.30,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.02,
            false_positive_rate=0.05,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
    )


def build_threshold_theta_sweep_preset(trials: int = 150) -> SimulationExperimentConfig:
    """Section 5.3 Sweep: Sweeps commit validator fail-closed threshold theta_val in (0, 1)."""
    return SimulationExperimentConfig(
        experiment_name="threshold_theta_sweep",
        description=(
            "Section 5.3 Sensitivity: Sweeps commit validator fail-closed threshold theta under a "
            "Gaussian ROC judge (d'=2.8) while keeping arrival threshold relaxed (theta_arr=0.40)."
        ),
        num_monte_carlo_trials=trials,
        compared_strategies=(ConcurrencyStrategy.STAGED_COMMUTATIVE,),
        arrival_stream=ArrivalStreamConfig(
            arrival_count=18,
            inter_arrival_seconds=ExponentialDist(mean=5.5, low=0.5, high=25.0),
            long_task_probability=0.40,
            mid_flight_revision_probability=0.10,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(2.0), min_value=1, max_value=3),
            thinking_duration_seconds=TruncatedNormalDist(mean=2.5, std=0.7, low=1.0, high=6.0),
            write_step_ratio=0.55,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(6.0), min_value=4, max_value=10),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.0, std=2.0, low=2.0, high=15.0),
            write_step_ratio=0.75,
            immediate_fraction_of_writes=0.10,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=24,
            explicit_pairwise_conflict_probability=0.35,
            implicit_dependency_probability=0.65,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.GAUSSIAN_ROC,
            discriminability_d_prime=2.8,
            commutativity_threshold=0.15,
            arrival_commutativity_threshold=0.40,
            roc_prior_conflict_probability=0.5,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
        sweep_axis=ParameterSweepAxis(
            parameter_path="validator.commutativity_threshold",
            display_label="Commit fail-closed threshold theta",
            values=(0.01, 0.05, 0.15, 0.30, 0.50, 0.75, 0.90),
        ),
    )


def build_judge_discriminability_sweep_preset(trials: int = 150) -> SimulationExperimentConfig:
    """Section 5.3 Sweep: Sweeps Tier 2 judge model strength d' in [1.5, 4.0] under theta=0.15."""
    return replace(
        build_threshold_theta_sweep_preset(trials=trials),
        experiment_name="judge_discriminability_sweep",
        description=(
            "Section 5.3 Sensitivity: Sweeps Tier 2 lightweight judge discriminability d' across "
            "[1.5, 4.0] at fixed fail-closed threshold theta=0.15."
        ),
        sweep_axis=ParameterSweepAxis(
            parameter_path="validator.discriminability_d_prime",
            display_label="Judge discriminability d'",
            values=(1.5, 2.0, 2.5, 3.0, 3.5, 4.0),
        ),
    )


def build_rebranch_cap_sweep_preset(trials: int = 150) -> SimulationExperimentConfig:
    """Section 5.3 Sweep: Sweeps retry cap r_max under high contention and non-zero p_fn."""
    return SimulationExperimentConfig(
        experiment_name="rebranch_cap_sweep",
        description=(
            "Section 5.3 Sensitivity: Sweeps starvation retry cap r_max in {1, 2, 3, 5, 8} under "
            "high state contention to verify bounded retries and consistency scaling."
        ),
        num_monte_carlo_trials=trials,
        compared_strategies=(ConcurrencyStrategy.STAGED_COMMUTATIVE,),
        arrival_stream=ArrivalStreamConfig(
            arrival_count=20,
            inter_arrival_seconds=ExponentialDist(mean=4.0, low=0.5, high=18.0),
            long_task_probability=0.50,
            mid_flight_revision_probability=0.05,
        ),
        short_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(2.0), min_value=1, max_value=3),
            thinking_duration_seconds=TruncatedNormalDist(mean=3.0, std=0.8, low=1.0, high=7.0),
            write_step_ratio=0.65,
            immediate_fraction_of_writes=0.0,
        ),
        long_task_profile=TaskProfileConfig(
            step_count=IntegerDist(ConstantDist(6.0), min_value=4, max_value=10),
            thinking_duration_seconds=TruncatedNormalDist(mean=6.0, std=2.0, low=2.0, high=15.0),
            write_step_ratio=0.80,
            immediate_fraction_of_writes=0.0,
        ),
        state_contention=StateContentionConfig(
            total_state_slots=16,
            explicit_pairwise_conflict_probability=0.60,
            implicit_dependency_probability=0.50,
        ),
        prefix_cache_cost=PrefixCacheCostConfig(),
        validator=ValidatorPredicateConfig(
            error_mode=ValidatorErrorMode.DIRECT_RATES,
            false_negative_rate=0.05,
            false_positive_rate=0.10,
        ),
        protocol=ProtocolRuntimeConfig(max_rebranch_attempts=2),
        sweep_axis=ParameterSweepAxis(
            parameter_path="protocol.max_rebranch_attempts",
            display_label="Retry cap r_max",
            values=(1, 2, 3, 5, 8),
        ),
    )


def component_ablation_variants(
    base_protocol: ProtocolRuntimeConfig,
) -> tuple[NamedAblationVariant, ...]:
    """Return the five named protocol configurations compared in Section 5.3."""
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
    "main_w1_low_contention": build_main_w1_low_contention_preset,
    "main_w2_revision_heavy": build_main_w2_revision_heavy_preset,
    "main_w3_contended_stateful": build_main_w3_contended_stateful_preset,
    "main_w4_randomized_ensemble": build_main_w4_randomized_ensemble_preset,
    "orthogonal_interleaving": build_orthogonal_interleaving_preset,
    "mid_flight_revision": build_mid_flight_revision_preset,
    "shared_state_conflict": build_shared_state_conflict_preset,
    "immediate_barrier_mix": build_immediate_barrier_mix_preset,
    "component_ablations": build_component_ablations_base_config,
    "threshold_theta_sweep": build_threshold_theta_sweep_preset,
    "judge_discriminability_sweep": build_judge_discriminability_sweep_preset,
    "rebranch_cap_sweep": build_rebranch_cap_sweep_preset,
}


def list_preset_names() -> tuple[str, ...]:
    return tuple(PRESET_REGISTRY.keys())


def build_preset_config(preset_name: str, trials: int = 100) -> SimulationExperimentConfig:
    if preset_name not in PRESET_REGISTRY:
        available = ", ".join(list_preset_names())
        raise KeyError(f"Unknown preset {preset_name!r}. Available presets: {available}")
    return PRESET_REGISTRY[preset_name](trials)
