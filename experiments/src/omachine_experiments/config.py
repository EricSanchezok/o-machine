"""Centralized Parameter Registry for O-Machine Experiments.

ALL tunable parameters for the discrete-event simulator live in this single file.
Every environment quantity evolves organically from continuous stochastic processes:
  1. Enums: ConcurrencyStrategy, CommitValidationMode
  2. UnifiedTaskConfig: Continuous tool-call count M >= 0, correlated 1s-600s thinking, 0.2s-3000s tools
  3. ArrivalStreamConfig: Bursty Weibull arrivals, exposure-driven revision hazard, continuous beta
  4. StateContentionConfig: Pitman-Yor / CRP growing resource universe + temporal recency on S^(d-1)
  5. PrefixCachePricingConfig: Sampled 8K-1M persistent history, TTFT/decode physics, USD ($) billing
  6. ValidatorPredicateConfig: Geometry-driven S^(d-1) Tier 2 judge, content-scaled footprints, 1s-10s delay
  7. ProtocolRuntimeConfig: Table 1 baseline selectors, retry caps, and ablation switches
  8. SimulationExperimentConfig: Master container with YAML & dot-path sweep helpers
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field, fields, is_dataclass, replace
from enum import Enum, StrEnum
from pathlib import Path
from typing import Any

import yaml
from scipy.stats import norm

from omachine_experiments.distributions import (
    BetaInvalidationDist,
    ConstantDist,
    DistributionSpec,
    IntegerDist,
    LogNormalDist,
    TruncatedNormalDist,
    WeibullDist,
    distribution_from_dict,
)

# ============================================================================
# 1. Core Strategy & Commit Validation Enums
# ============================================================================


class ConcurrencyStrategy(StrEnum):
    """All six shared-history concurrency strategies defined in Table 1 (Section 5.1)."""

    INTRA_SESSION_QUEUEING = "intra_session_queueing"
    PREEMPTION = "preemption"
    STEP_BOUNDARY_STEERING = "step_boundary_steering"
    FORKED_SESSIONS = "forked_sessions"
    BUFFERED_STRICT_OCC = "buffered_strict_occ"
    STAGED_COMMUTATIVE = "staged_commutative"


class CommitValidationMode(StrEnum):
    """Effective commit validation behavior resolved from strategy + ablation overrides."""

    ALWAYS_COMMUTE = "always_commute"
    STRICT_VERSION_MATCH = "strict_version_match"
    TWO_TIER_SEMANTIC = "two_tier_semantic"


# ============================================================================
# 2. Unified Continuous ReAct Task Execution Model
# ============================================================================


@dataclass(frozen=True)
class UnifiedTaskConfig:
    """Unified continuous generative model for every arriving ReAct task.

    Each request draws `M >= 0` tool invocations (`M` tool-calling turns + `1` final
    tool-free synthesis turn). Working-set resource fan-out grows naturally with `M`.
    """

    tool_call_count: DistributionSpec = field(
        default_factory=lambda: IntegerDist(
            LogNormalDist(median=2.0, sigma=1.05, low=0.0, high=24.0),
            min_value=0,
            max_value=24,
        )
    )

    step_thinking_seconds: DistributionSpec = field(
        default_factory=lambda: LogNormalDist(median=12.0, sigma=1.15, low=1.0, high=600.0)
    )

    complexity_thinking_correlation: float = 0.35

    tool_execution_seconds: DistributionSpec = field(
        default_factory=lambda: LogNormalDist(median=6.0, sigma=1.45, low=0.2, high=3000.0)
    )

    tool_observation_tokens: DistributionSpec = field(
        default_factory=lambda: LogNormalDist(median=1200.0, sigma=1.0, low=64.0, high=32768.0)
    )

    write_effect_probability: float = 0.55
    immediate_write_fraction: float = 0.18
    immediate_positional_tilt: float = 2.00

    def validate(self) -> None:
        for name, value in (
            ("complexity_thinking_correlation", self.complexity_thinking_correlation),
            ("write_effect_probability", self.write_effect_probability),
            ("immediate_write_fraction", self.immediate_write_fraction),
        ):
            if not 0.0 <= value <= 1.0:
                raise ValueError(f"task.{name} must be in [0.0, 1.0], got {value}")
        if not -3.0 <= self.immediate_positional_tilt <= 3.0:
            raise ValueError(
                f"task.immediate_positional_tilt must be in [-3.0, 3.0], "
                f"got {self.immediate_positional_tilt}"
            )


# ============================================================================
# 3. Bursty Asynchronous Arrival Stream & Exposure-Driven Revision Hazard
# ============================================================================


@dataclass(frozen=True)
class ArrivalStreamConfig:
    """Controls the multi-source arrival stream {(x_i, t_i)} and hazard-driven revisions."""

    arrival_count: int = 28

    inter_arrival_seconds: DistributionSpec = field(
        default_factory=lambda: WeibullDist(mean=75.0, shape=0.72, low=2.0, high=900.0)
    )

    # Continuous revision hazard rate lambda_rev >= 0:
    # Given active in-flight work exposure W(t_i), revision probability is
    #   p_rev(t_i) = 1 - exp(-revision_hazard_rate * W(t_i)),
    # vanishing smoothly when nothing is running and scaling naturally with active exposure.
    revision_hazard_rate: float = 0.085

    # Continuous invalidation severity beta in (0, 1] (1.0 = full cancellation).
    revision_invalidation_ratio: DistributionSpec = field(
        default_factory=lambda: BetaInvalidationDist(cancel_probability=0.30, alpha=2.0, beta=3.0)
    )

    revision_adaptation_tool_calls: DistributionSpec = field(
        default_factory=lambda: IntegerDist(ConstantDist(0.0), min_value=0, max_value=2)
    )

    def validate(self) -> None:
        if self.arrival_count < 1:
            raise ValueError(f"arrival_stream.arrival_count must be >= 1, got {self.arrival_count}")
        if self.revision_hazard_rate < 0.0:
            raise ValueError("arrival_stream.revision_hazard_rate must be >= 0.0")


# ============================================================================
# 4. Evolving Pitman-Yor Resource Universe & Semantic Hypersphere S^(d-1)
# ============================================================================


@dataclass(frozen=True)
class StateContentionConfig:
    """Organically growing external resource universe on a continuous semantic hypersphere."""

    # Initial number of pre-existing world resources S(0) before new resources are created.
    initial_seed_resources: DistributionSpec = field(
        default_factory=lambda: IntegerDist(
            LogNormalDist(median=16.0, sigma=0.50, low=4.0, high=96.0),
            min_value=4,
            max_value=96,
        )
    )

    # Chinese Restaurant / Pitman-Yor innovation concentration theta_crp > 0:
    # Smaller values concentrate work onto existing hot resources; larger values spawn new resources.
    crp_innovation_concentration: float = 4.5

    # Pitman-Yor power-law discount sigma_py in [0.0, 0.95): generates emergent Zipfian tails.
    pitman_yor_discount: float = 0.35

    # Exponential temporal-recency boost for recently touched resources (temporal locality):
    temporal_recency_weight: float = 2.5
    temporal_recency_half_life_seconds: float = 180.0

    # Scales task working-set resource fan-out with tool count M: 1 + Poisson(scale * ln(1 + M)).
    working_set_complexity_scale: float = 0.45

    # Dimension d of the unit semantic hypersphere S^(d-1) embedding resources and task intents.
    semantic_embedding_dim: int = 16

    # Probability/tightness that a newly created resource clusters near an existing topic neighborhood
    # on S^(d-1) (creating realistic semantic near-misses) rather than starting an orthogonal topic.
    topic_cluster_concentration: float = 0.72

    # Fraction of resource dependencies omitted from explicit tool keys (requiring Tier 2 judging).
    implicit_dependency_probability: float = 0.35

    free_text_arrivals_hide_resource_keys: bool = True
    force_disjoint_private_slots: bool = False

    def validate(self) -> None:
        if self.crp_innovation_concentration <= 0.0:
            raise ValueError("state_contention.crp_innovation_concentration must be > 0.0")
        if not 0.0 <= self.pitman_yor_discount < 0.95:
            raise ValueError("state_contention.pitman_yor_discount must be in [0.0, 0.95)")
        if self.temporal_recency_weight < 0.0:
            raise ValueError("state_contention.temporal_recency_weight must be >= 0.0")
        if self.temporal_recency_half_life_seconds <= 0.0:
            raise ValueError("state_contention.temporal_recency_half_life_seconds must be > 0.0")
        if self.working_set_complexity_scale < 0.0:
            raise ValueError("state_contention.working_set_complexity_scale must be >= 0.0")
        if self.semantic_embedding_dim < 4:
            raise ValueError("state_contention.semantic_embedding_dim must be >= 4")
        if not 0.0 <= self.topic_cluster_concentration <= 1.0:
            raise ValueError("state_contention.topic_cluster_concentration must be in [0.0, 1.0]")
        if not 0.0 <= self.implicit_dependency_probability <= 1.0:
            raise ValueError(
                "state_contention.implicit_dependency_probability must be in [0.0, 1.0]"
            )


# ============================================================================
# 5. Sampled Persistent Context (8K-1M), Coupled Throughput & USD Pricing
# ============================================================================


@dataclass(frozen=True)
class PrefixCachePricingConfig:
    """Couples 8K-1M shared prefix caching, prefill TTFT, decode tokens, and USD ($) billing."""

    # Persistent history age H_0 sampled per episode across 8K-1M tokens (or ConstantDist in tests).
    initial_history_tokens: DistributionSpec = field(
        default_factory=lambda: IntegerDist(
            LogNormalDist(median=128_000.0, sigma=0.80, low=8_192.0, high=1_000_000.0),
            min_value=0,
            max_value=1_000_000,
        )
    )

    initial_history_prewarmed: bool = True

    arrival_input_tokens: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=180.0, std=70.0, low=24.0, high=2048.0)
    )

    revocation_note_tokens: int = 48

    usd_per_million_uncached_input_tokens: float = 2.50
    cached_prefill_discount: float = 0.10
    output_token_cost_weight: float = 4.00

    uncached_prefill_tokens_per_second: float = 15_000.0
    cached_prefill_tokens_per_second: float = 150_000.0
    decode_tokens_per_second: float = 60.0
    output_token_rate_jitter_sigma: float = 0.12

    @property
    def usd_per_million_cached_input_tokens(self) -> float:
        return self.usd_per_million_uncached_input_tokens * self.cached_prefill_discount

    @property
    def usd_per_million_output_tokens(self) -> float:
        return self.usd_per_million_uncached_input_tokens * self.output_token_cost_weight

    def token_units_to_usd(self, weighted_uncached_token_units: float) -> float:
        """Convert Equation (1) weighted token units directly into US Dollars ($)."""
        return (
            weighted_uncached_token_units * self.usd_per_million_uncached_input_tokens / 1_000_000.0
        )

    def validate(self) -> None:
        if self.revocation_note_tokens < 0:
            raise ValueError("pricing.revocation_note_tokens must be >= 0")
        if self.usd_per_million_uncached_input_tokens <= 0.0:
            raise ValueError("pricing.usd_per_million_uncached_input_tokens must be > 0.0")
        if not 0.0 < self.cached_prefill_discount <= 1.0:
            raise ValueError("pricing.cached_prefill_discount must be in (0.0, 1.0]")
        if self.output_token_cost_weight <= 0.0:
            raise ValueError("pricing.output_token_cost_weight must be > 0.0")
        for name, rate in (
            ("uncached_prefill_tokens_per_second", self.uncached_prefill_tokens_per_second),
            ("cached_prefill_tokens_per_second", self.cached_prefill_tokens_per_second),
            ("decode_tokens_per_second", self.decode_tokens_per_second),
        ):
            if rate <= 0.0:
                raise ValueError(f"pricing.{name} must be > 0.0")
        if self.output_token_rate_jitter_sigma < 0.0:
            raise ValueError("pricing.output_token_rate_jitter_sigma must be >= 0.0")


# ============================================================================
# 6. Geometry-Driven Two-Tier Semantic Validator (Zero Static Prior Hacks)
# ============================================================================


@dataclass(frozen=True)
class ValidatorPredicateConfig:
    """Controls Tier 1 structural filtering and geometry-driven Tier 2 semantic judging."""

    perfect_oracle_mode: bool = False

    # Symmetric boundary judge accuracy in (0.50, 0.9999) on semantically adjacent tasks,
    # mapped to observation noise sigma_judge = 1 / d' where d' = 2 * Phi^{-1}(accuracy).
    target_judge_accuracy: float = 0.96

    # Cosine similarity level on S^(d-1) where non-conflicting same-cluster neighbors sit
    # on the hard-negative decision boundary (mu = 0), while orthogonal cross-domain pairs
    # (cos ~ 0) sit at mu = -semantic_boundary_cosine far inside the safe interior.
    semantic_boundary_cosine: float = 0.70

    # Fail-closed commit threshold theta_val in (0, 1) (Section 3.2).
    commutativity_threshold: float = 0.15

    # Decoupled threshold theta_arr in (0, 1) for OnArrive classifier D_arr (or None to couple).
    arrival_commutativity_threshold: float | None = 0.80

    tier1_latency_seconds: float = 0.0

    tier2_latency_seconds: DistributionSpec = field(
        default_factory=lambda: LogNormalDist(median=2.4, sigma=0.45, low=1.0, high=10.0)
    )

    # Content-proportional compact footprint sizing (evolves with actual prompt & step tokens):
    use_compact_footprint: bool = True
    full_history_judge_cache_discount: float = 0.10
    footprint_base_tokens: int = 160
    footprint_token_compression_ratio: float = 0.06
    footprint_max_tokens_per_step: int = 256
    judge_output_tokens: int = 48

    judge_usd_per_million_input_tokens: float = 0.15
    judge_usd_per_million_output_tokens: float = 0.60

    @property
    def discriminability_d_prime(self) -> float:
        """Analytic boundary separation d' = 1 / sigma_judge corresponding to `target_judge_accuracy`."""
        clamped = min(0.9999, max(0.5001, self.target_judge_accuracy))
        return max(0.05, 2.0 * float(norm.ppf(clamped)))

    def estimate_tier2_call_usd(self, content_footprint_tokens: int) -> float:
        """Compute exact USD API cost of one Tier 2 check over `content_footprint_tokens`."""
        input_tokens = self.footprint_base_tokens + max(32, int(content_footprint_tokens))
        return (
            input_tokens * self.judge_usd_per_million_input_tokens
            + self.judge_output_tokens * self.judge_usd_per_million_output_tokens
        ) / 1_000_000.0

    def validate(self) -> None:
        if not 0.50 < self.target_judge_accuracy < 1.0:
            raise ValueError(
                f"validator.target_judge_accuracy must be in (0.50, 1.0), "
                f"got {self.target_judge_accuracy}"
            )
        if not 0.10 <= self.semantic_boundary_cosine <= 0.95:
            raise ValueError("validator.semantic_boundary_cosine must be in [0.10, 0.95]")
        if not 0.0 < self.commutativity_threshold < 1.0:
            raise ValueError("validator.commutativity_threshold must be strictly inside (0.0, 1.0)")
        if self.arrival_commutativity_threshold is not None and not (
            0.0 < self.arrival_commutativity_threshold < 1.0
        ):
            raise ValueError(
                "validator.arrival_commutativity_threshold must be strictly inside (0.0, 1.0)"
            )
        if self.tier1_latency_seconds < 0.0:
            raise ValueError("validator.tier1_latency_seconds must be >= 0.0")
        if not 0.0 < self.full_history_judge_cache_discount <= 1.0:
            raise ValueError("validator.full_history_judge_cache_discount must be in (0.0, 1.0]")
        if (
            self.footprint_base_tokens < 0
            or self.footprint_token_compression_ratio < 0.0
            or self.footprint_max_tokens_per_step < 16
            or self.judge_output_tokens < 0
        ):
            raise ValueError("Invalid validator footprint token sizing parameters")
        if (
            self.judge_usd_per_million_input_tokens < 0.0
            or self.judge_usd_per_million_output_tokens < 0.0
        ):
            raise ValueError("Validator USD token rates must be >= 0.0")


# ============================================================================
# 7. Protocol Runtime & Component Ablation Switches (Table 1 & Section 5.3)
# ============================================================================


@dataclass(frozen=True)
class ProtocolRuntimeConfig:
    """Selects a concurrency strategy and exposes clean ablation overrides for Section 5.3."""

    strategy: ConcurrencyStrategy = ConcurrencyStrategy.STAGED_COMMUTATIVE
    max_rebranch_attempts: int = 2
    max_concurrent_trajectories: int | None = None

    override_enable_effect_staging: bool | None = None
    override_enable_arrival_coalescing: bool | None = None
    override_enable_tier1_filter: bool | None = None
    override_enable_early_immediate_barrier: bool | None = None

    max_simulation_events: int = 250_000

    def resolved_max_concurrent_trajectories(self) -> int | None:
        if self.strategy in (
            ConcurrencyStrategy.INTRA_SESSION_QUEUEING,
            ConcurrencyStrategy.PREEMPTION,
            ConcurrencyStrategy.STEP_BOUNDARY_STEERING,
        ):
            return 1
        return self.max_concurrent_trajectories

    def resolved_effect_staging_enabled(self) -> bool:
        if self.override_enable_effect_staging is not None:
            return self.override_enable_effect_staging
        return self.strategy in (
            ConcurrencyStrategy.BUFFERED_STRICT_OCC,
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
        )

    def resolved_arrival_coalescing_enabled(self) -> bool:
        if self.override_enable_arrival_coalescing is not None:
            return self.override_enable_arrival_coalescing
        return self.strategy in (
            ConcurrencyStrategy.BUFFERED_STRICT_OCC,
            ConcurrencyStrategy.STAGED_COMMUTATIVE,
        )

    def resolved_tier1_filter_enabled(self) -> bool:
        if self.override_enable_tier1_filter is not None:
            return self.override_enable_tier1_filter
        return self.strategy == ConcurrencyStrategy.STAGED_COMMUTATIVE

    def resolved_early_immediate_barrier_enabled(self) -> bool:
        if self.override_enable_early_immediate_barrier is not None:
            return self.override_enable_early_immediate_barrier
        return self.strategy == ConcurrencyStrategy.STAGED_COMMUTATIVE

    def resolved_commit_validation_mode(self) -> CommitValidationMode:
        if self.strategy == ConcurrencyStrategy.FORKED_SESSIONS:
            return CommitValidationMode.ALWAYS_COMMUTE
        if self.strategy == ConcurrencyStrategy.BUFFERED_STRICT_OCC:
            return CommitValidationMode.STRICT_VERSION_MATCH
        return CommitValidationMode.TWO_TIER_SEMANTIC

    def validate(self) -> None:
        if self.max_rebranch_attempts < 1:
            raise ValueError(
                f"protocol.max_rebranch_attempts must be >= 1, got {self.max_rebranch_attempts}"
            )
        if self.max_concurrent_trajectories is not None and self.max_concurrent_trajectories < 1:
            raise ValueError("protocol.max_concurrent_trajectories must be >= 1 when set")
        if self.max_simulation_events < 100:
            raise ValueError("protocol.max_simulation_events must be >= 100")


# ============================================================================
# 8. 16-D Randomized Ensemble Bounds & Master Experiment Container
# ============================================================================


@dataclass(frozen=True)
class RandomizedEnsembleConfig:
    """2,000-World 16-D Latin-Hypercube space spanning evolving frontier persistent-agent worlds."""

    enabled: bool = False
    arrival_count_range: tuple[int, int] = (18, 48)
    mean_inter_arrival_seconds_range: tuple[float, float] = (15.0, 360.0)
    tool_call_median_range: tuple[float, float] = (1.0, 6.5)
    step_thinking_median_seconds_range: tuple[float, float] = (4.0, 75.0)
    complexity_correlation_range: tuple[float, float] = (0.0, 0.65)
    tool_execution_median_seconds_range: tuple[float, float] = (1.5, 60.0)
    initial_history_tokens_range: tuple[int, int] = (8_192, 1_000_000)
    decode_tokens_per_second_range: tuple[float, float] = (40.0, 95.0)
    crp_innovation_concentration_range: tuple[float, float] = (0.30, 24.0)
    pitman_yor_discount_range: tuple[float, float] = (0.0, 0.70)
    temporal_recency_weight_range: tuple[float, float] = (0.5, 5.0)
    implicit_dependency_probability_range: tuple[float, float] = (0.15, 0.70)
    revision_hazard_rate_range: tuple[float, float] = (0.0, 0.16)
    write_effect_probability_range: tuple[float, float] = (0.20, 0.85)
    immediate_write_fraction_range: tuple[float, float] = (0.0, 0.50)
    tier2_median_latency_seconds_range: tuple[float, float] = (1.2, 8.0)
    target_judge_accuracy_range: tuple[float, float] = (0.92, 0.985)
    thinking_distribution_families: tuple[str, ...] = (
        "log_normal",
        "bimodal",
        "truncated_normal",
    )

    def validate(self) -> None:
        if (
            self.arrival_count_range[0] < 2
            or self.arrival_count_range[0] > self.arrival_count_range[1]
        ):
            raise ValueError(f"Invalid arrival_count_range: {self.arrival_count_range}")
        if (
            self.initial_history_tokens_range[0] < 1024
            or self.initial_history_tokens_range[0] > self.initial_history_tokens_range[1]
        ):
            raise ValueError(
                f"Invalid initial_history_tokens_range: {self.initial_history_tokens_range}"
            )
        for name, (low, high) in (
            ("mean_inter_arrival_seconds_range", self.mean_inter_arrival_seconds_range),
            ("tool_call_median_range", self.tool_call_median_range),
            ("step_thinking_median_seconds_range", self.step_thinking_median_seconds_range),
            ("complexity_correlation_range", self.complexity_correlation_range),
            ("tool_execution_median_seconds_range", self.tool_execution_median_seconds_range),
            ("decode_tokens_per_second_range", self.decode_tokens_per_second_range),
            ("crp_innovation_concentration_range", self.crp_innovation_concentration_range),
            ("pitman_yor_discount_range", self.pitman_yor_discount_range),
            ("temporal_recency_weight_range", self.temporal_recency_weight_range),
            ("implicit_dependency_probability_range", self.implicit_dependency_probability_range),
            ("revision_hazard_rate_range", self.revision_hazard_rate_range),
            ("write_effect_probability_range", self.write_effect_probability_range),
            ("immediate_write_fraction_range", self.immediate_write_fraction_range),
            ("tier2_median_latency_seconds_range", self.tier2_median_latency_seconds_range),
            ("target_judge_accuracy_range", self.target_judge_accuracy_range),
        ):
            if low > high:
                raise ValueError(
                    f"randomized_ensemble.{name} requires low <= high, got {(low, high)}"
                )
        valid_families = {"truncated_normal", "log_normal", "bimodal"}
        if not self.thinking_distribution_families or not set(
            self.thinking_distribution_families
        ).issubset(valid_families):
            raise ValueError(f"thinking_distribution_families must be subset of {valid_families}")


@dataclass(frozen=True)
class ParameterSweepAxis:
    """Defines a 1D parameter sweep over any dot-separated field in SimulationExperimentConfig."""

    parameter_path: str
    display_label: str
    values: tuple[Any, ...]


@dataclass(frozen=True)
class SimulationExperimentConfig:
    """Master configuration container combining every parameter group for a simulation study."""

    experiment_name: str = "default_simulation"
    description: str = "Evolving semantic-hypersphere concurrent agent execution experiment."

    base_random_seed: int = 20261210
    num_monte_carlo_trials: int = 100

    compared_strategies: tuple[ConcurrencyStrategy, ...] = (
        ConcurrencyStrategy.INTRA_SESSION_QUEUEING,
        ConcurrencyStrategy.PREEMPTION,
        ConcurrencyStrategy.STEP_BOUNDARY_STEERING,
        ConcurrencyStrategy.FORKED_SESSIONS,
        ConcurrencyStrategy.BUFFERED_STRICT_OCC,
        ConcurrencyStrategy.STAGED_COMMUTATIVE,
    )

    task: UnifiedTaskConfig = field(default_factory=UnifiedTaskConfig)
    arrival_stream: ArrivalStreamConfig = field(default_factory=ArrivalStreamConfig)
    state_contention: StateContentionConfig = field(default_factory=StateContentionConfig)
    pricing: PrefixCachePricingConfig = field(default_factory=PrefixCachePricingConfig)
    validator: ValidatorPredicateConfig = field(default_factory=ValidatorPredicateConfig)
    protocol: ProtocolRuntimeConfig = field(default_factory=ProtocolRuntimeConfig)

    sweep_axis: ParameterSweepAxis | None = None
    randomized_ensemble: RandomizedEnsembleConfig | None = None

    def validate(self) -> None:
        if self.num_monte_carlo_trials < 1:
            raise ValueError("num_monte_carlo_trials must be >= 1")
        if not self.compared_strategies:
            raise ValueError("compared_strategies must contain at least one strategy")
        self.task.validate()
        self.arrival_stream.validate()
        self.state_contention.validate()
        self.pricing.validate()
        self.validator.validate()
        self.protocol.validate()
        if self.randomized_ensemble is not None:
            self.randomized_ensemble.validate()
        if self.sweep_axis is not None and not self.sweep_axis.values:
            raise ValueError("sweep_axis.values must not be empty")
        if not math.isfinite(float(self.base_random_seed)):
            raise ValueError("base_random_seed must be finite")

    def with_strategy(self, strategy: ConcurrencyStrategy) -> SimulationExperimentConfig:
        """Return a copy targeting a specific ConcurrencyStrategy while preserving overrides."""
        return replace(self, protocol=replace(self.protocol, strategy=strategy))

    def with_override(self, dot_path: str, value: Any) -> SimulationExperimentConfig:
        """Return a validated copy with one nested field updated via dot-separated path."""
        segments = dot_path.split(".")
        updated = _replace_nested_field(self, segments, value)
        updated.validate()
        return updated

    def to_dict(self) -> dict[str, Any]:
        """Serialize the entire configuration tree into plain YAML/JSON primitives."""
        return _serialize_value(self)

    def to_yaml(self, path: Path) -> None:
        """Write this configuration snapshot to a human-readable YAML file."""
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            yaml.safe_dump(self.to_dict(), sort_keys=False, allow_unicode=True),
            encoding="utf-8",
        )

    @classmethod
    def from_yaml(cls, path: Path) -> SimulationExperimentConfig:
        """Load a SimulationExperimentConfig from a YAML file."""
        raw = yaml.safe_load(path.read_text(encoding="utf-8"))
        return cls.from_dict(raw)

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> SimulationExperimentConfig:
        """Reconstruct a SimulationExperimentConfig from a plain dictionary."""
        strategies = tuple(
            ConcurrencyStrategy(item)
            for item in raw.get(
                "compared_strategies",
                [s.value for s in cls().compared_strategies],
            )
        )
        sweep_raw = raw.get("sweep_axis")
        sweep_axis = (
            ParameterSweepAxis(
                parameter_path=str(sweep_raw["parameter_path"]),
                display_label=str(sweep_raw["display_label"]),
                values=tuple(
                    distribution_from_dict(v) if isinstance(v, dict) and "kind" in v else v
                    for v in sweep_raw["values"]
                ),
            )
            if sweep_raw is not None
            else None
        )
        ensemble_raw = raw.get("randomized_ensemble")
        randomized_ensemble = (
            _deserialize_randomized_ensemble(ensemble_raw) if ensemble_raw is not None else None
        )
        cfg = cls(
            experiment_name=str(raw.get("experiment_name", "custom_simulation")),
            description=str(raw.get("description", "")),
            base_random_seed=int(raw.get("base_random_seed", 20261210)),
            num_monte_carlo_trials=int(raw.get("num_monte_carlo_trials", 100)),
            compared_strategies=strategies,
            task=_deserialize_task(raw.get("task", {})),
            arrival_stream=_deserialize_arrival_stream(raw.get("arrival_stream", {})),
            state_contention=_deserialize_state_contention(raw.get("state_contention", {})),
            pricing=_deserialize_pricing(raw.get("pricing", {})),
            validator=_deserialize_validator(raw.get("validator", {})),
            protocol=_deserialize_protocol(raw.get("protocol", {})),
            sweep_axis=sweep_axis,
            randomized_ensemble=randomized_ensemble,
        )
        cfg.validate()
        return cfg


# ============================================================================
# Internal Serialization & Nested Override Helpers
# ============================================================================


def _replace_nested_field(obj: Any, segments: list[str], value: Any) -> Any:
    if not is_dataclass(obj):
        raise ValueError(f"Cannot traverse into non-dataclass object along {segments!r}")
    field_name = segments[0]
    valid_names = {f.name for f in fields(obj)}
    if field_name not in valid_names:
        raise KeyError(f"Unknown config parameter {field_name!r} on {type(obj).__name__}")
    if len(segments) == 1:
        return replace(obj, **{field_name: value})
    nested_current = getattr(obj, field_name)
    nested_updated = _replace_nested_field(nested_current, segments[1:], value)
    return replace(obj, **{field_name: nested_updated})


def _serialize_value(value: Any) -> Any:
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, DistributionSpec):
        return value.to_dict()
    if is_dataclass(value):
        return {f.name: _serialize_value(getattr(value, f.name)) for f in fields(value)}
    if isinstance(value, (list, tuple)):
        return [_serialize_value(item) for item in value]
    if isinstance(value, dict):
        return {str(k): _serialize_value(v) for k, v in value.items()}
    return value


def _maybe_dist(payload: Any, default: DistributionSpec) -> DistributionSpec:
    if payload is None:
        return default
    if isinstance(payload, DistributionSpec):
        return payload
    if isinstance(payload, (int, float)):
        return ConstantDist(float(payload))
    return distribution_from_dict(payload)


def _deserialize_task(raw: dict[str, Any]) -> UnifiedTaskConfig:
    d = UnifiedTaskConfig()
    return UnifiedTaskConfig(
        tool_call_count=_maybe_dist(raw.get("tool_call_count"), d.tool_call_count),
        step_thinking_seconds=_maybe_dist(
            raw.get("step_thinking_seconds"), d.step_thinking_seconds
        ),
        complexity_thinking_correlation=float(
            raw.get("complexity_thinking_correlation", d.complexity_thinking_correlation)
        ),
        tool_execution_seconds=_maybe_dist(
            raw.get("tool_execution_seconds"), d.tool_execution_seconds
        ),
        tool_observation_tokens=_maybe_dist(
            raw.get("tool_observation_tokens"), d.tool_observation_tokens
        ),
        write_effect_probability=float(
            raw.get("write_effect_probability", d.write_effect_probability)
        ),
        immediate_write_fraction=float(
            raw.get("immediate_write_fraction", d.immediate_write_fraction)
        ),
        immediate_positional_tilt=float(
            raw.get("immediate_positional_tilt", d.immediate_positional_tilt)
        ),
    )


def _deserialize_arrival_stream(raw: dict[str, Any]) -> ArrivalStreamConfig:
    d = ArrivalStreamConfig()
    return ArrivalStreamConfig(
        arrival_count=int(raw.get("arrival_count", d.arrival_count)),
        inter_arrival_seconds=_maybe_dist(
            raw.get("inter_arrival_seconds"), d.inter_arrival_seconds
        ),
        revision_hazard_rate=float(raw.get("revision_hazard_rate", d.revision_hazard_rate)),
        revision_invalidation_ratio=_maybe_dist(
            raw.get("revision_invalidation_ratio"), d.revision_invalidation_ratio
        ),
        revision_adaptation_tool_calls=_maybe_dist(
            raw.get("revision_adaptation_tool_calls"), d.revision_adaptation_tool_calls
        ),
    )


def _deserialize_state_contention(raw: dict[str, Any]) -> StateContentionConfig:
    d = StateContentionConfig()
    return StateContentionConfig(
        initial_seed_resources=_maybe_dist(
            raw.get("initial_seed_resources"), d.initial_seed_resources
        ),
        crp_innovation_concentration=float(
            raw.get("crp_innovation_concentration", d.crp_innovation_concentration)
        ),
        pitman_yor_discount=float(raw.get("pitman_yor_discount", d.pitman_yor_discount)),
        temporal_recency_weight=float(
            raw.get("temporal_recency_weight", d.temporal_recency_weight)
        ),
        temporal_recency_half_life_seconds=float(
            raw.get(
                "temporal_recency_half_life_seconds",
                d.temporal_recency_half_life_seconds,
            )
        ),
        working_set_complexity_scale=float(
            raw.get("working_set_complexity_scale", d.working_set_complexity_scale)
        ),
        semantic_embedding_dim=int(raw.get("semantic_embedding_dim", d.semantic_embedding_dim)),
        topic_cluster_concentration=float(
            raw.get("topic_cluster_concentration", d.topic_cluster_concentration)
        ),
        implicit_dependency_probability=float(
            raw.get("implicit_dependency_probability", d.implicit_dependency_probability)
        ),
        free_text_arrivals_hide_resource_keys=bool(
            raw.get(
                "free_text_arrivals_hide_resource_keys",
                d.free_text_arrivals_hide_resource_keys,
            )
        ),
        force_disjoint_private_slots=bool(
            raw.get("force_disjoint_private_slots", d.force_disjoint_private_slots)
        ),
    )


def _deserialize_pricing(raw: dict[str, Any]) -> PrefixCachePricingConfig:
    d = PrefixCachePricingConfig()
    return PrefixCachePricingConfig(
        initial_history_tokens=_maybe_dist(
            raw.get("initial_history_tokens"), d.initial_history_tokens
        ),
        initial_history_prewarmed=bool(
            raw.get("initial_history_prewarmed", d.initial_history_prewarmed)
        ),
        arrival_input_tokens=_maybe_dist(raw.get("arrival_input_tokens"), d.arrival_input_tokens),
        revocation_note_tokens=int(raw.get("revocation_note_tokens", d.revocation_note_tokens)),
        usd_per_million_uncached_input_tokens=float(
            raw.get(
                "usd_per_million_uncached_input_tokens",
                d.usd_per_million_uncached_input_tokens,
            )
        ),
        cached_prefill_discount=float(
            raw.get("cached_prefill_discount", d.cached_prefill_discount)
        ),
        output_token_cost_weight=float(
            raw.get("output_token_cost_weight", d.output_token_cost_weight)
        ),
        uncached_prefill_tokens_per_second=float(
            raw.get(
                "uncached_prefill_tokens_per_second",
                d.uncached_prefill_tokens_per_second,
            )
        ),
        cached_prefill_tokens_per_second=float(
            raw.get("cached_prefill_tokens_per_second", d.cached_prefill_tokens_per_second)
        ),
        decode_tokens_per_second=float(
            raw.get("decode_tokens_per_second", d.decode_tokens_per_second)
        ),
        output_token_rate_jitter_sigma=float(
            raw.get("output_token_rate_jitter_sigma", d.output_token_rate_jitter_sigma)
        ),
    )


def _deserialize_validator(raw: dict[str, Any]) -> ValidatorPredicateConfig:
    d = ValidatorPredicateConfig()
    arr_theta = raw.get("arrival_commutativity_threshold", d.arrival_commutativity_threshold)
    return ValidatorPredicateConfig(
        perfect_oracle_mode=bool(raw.get("perfect_oracle_mode", d.perfect_oracle_mode)),
        target_judge_accuracy=float(raw.get("target_judge_accuracy", d.target_judge_accuracy)),
        semantic_boundary_cosine=float(
            raw.get("semantic_boundary_cosine", d.semantic_boundary_cosine)
        ),
        commutativity_threshold=float(
            raw.get("commutativity_threshold", d.commutativity_threshold)
        ),
        arrival_commutativity_threshold=None if arr_theta is None else float(arr_theta),
        tier1_latency_seconds=float(raw.get("tier1_latency_seconds", d.tier1_latency_seconds)),
        tier2_latency_seconds=_maybe_dist(
            raw.get("tier2_latency_seconds"), d.tier2_latency_seconds
        ),
        use_compact_footprint=bool(raw.get("use_compact_footprint", d.use_compact_footprint)),
        full_history_judge_cache_discount=float(
            raw.get("full_history_judge_cache_discount", d.full_history_judge_cache_discount)
        ),
        footprint_base_tokens=int(raw.get("footprint_base_tokens", d.footprint_base_tokens)),
        footprint_token_compression_ratio=float(
            raw.get(
                "footprint_token_compression_ratio",
                d.footprint_token_compression_ratio,
            )
        ),
        footprint_max_tokens_per_step=int(
            raw.get("footprint_max_tokens_per_step", d.footprint_max_tokens_per_step)
        ),
        judge_output_tokens=int(raw.get("judge_output_tokens", d.judge_output_tokens)),
        judge_usd_per_million_input_tokens=float(
            raw.get("judge_usd_per_million_input_tokens", d.judge_usd_per_million_input_tokens)
        ),
        judge_usd_per_million_output_tokens=float(
            raw.get("judge_usd_per_million_output_tokens", d.judge_usd_per_million_output_tokens)
        ),
    )


def _deserialize_protocol(raw: dict[str, Any]) -> ProtocolRuntimeConfig:
    d = ProtocolRuntimeConfig()
    max_conc = raw.get("max_concurrent_trajectories", d.max_concurrent_trajectories)
    return ProtocolRuntimeConfig(
        strategy=ConcurrencyStrategy(raw.get("strategy", d.strategy.value)),
        max_rebranch_attempts=int(raw.get("max_rebranch_attempts", d.max_rebranch_attempts)),
        max_concurrent_trajectories=None if max_conc is None else int(max_conc),
        override_enable_effect_staging=raw.get(
            "override_enable_effect_staging", d.override_enable_effect_staging
        ),
        override_enable_arrival_coalescing=raw.get(
            "override_enable_arrival_coalescing", d.override_enable_arrival_coalescing
        ),
        override_enable_tier1_filter=raw.get(
            "override_enable_tier1_filter", d.override_enable_tier1_filter
        ),
        override_enable_early_immediate_barrier=raw.get(
            "override_enable_early_immediate_barrier",
            d.override_enable_early_immediate_barrier,
        ),
        max_simulation_events=int(raw.get("max_simulation_events", d.max_simulation_events)),
    )


def _pair_floats(values: Any) -> tuple[float, float]:
    return (float(values[0]), float(values[1]))


def _pair_ints(values: Any) -> tuple[int, int]:
    return (int(values[0]), int(values[1]))


def _deserialize_randomized_ensemble(raw: dict[str, Any]) -> RandomizedEnsembleConfig:
    d = RandomizedEnsembleConfig()
    return RandomizedEnsembleConfig(
        enabled=bool(raw.get("enabled", d.enabled)),
        arrival_count_range=_pair_ints(raw.get("arrival_count_range", d.arrival_count_range)),
        mean_inter_arrival_seconds_range=_pair_floats(
            raw.get("mean_inter_arrival_seconds_range", d.mean_inter_arrival_seconds_range)
        ),
        tool_call_median_range=_pair_floats(
            raw.get("tool_call_median_range", d.tool_call_median_range)
        ),
        step_thinking_median_seconds_range=_pair_floats(
            raw.get("step_thinking_median_seconds_range", d.step_thinking_median_seconds_range)
        ),
        complexity_correlation_range=_pair_floats(
            raw.get("complexity_correlation_range", d.complexity_correlation_range)
        ),
        tool_execution_median_seconds_range=_pair_floats(
            raw.get("tool_execution_median_seconds_range", d.tool_execution_median_seconds_range)
        ),
        initial_history_tokens_range=_pair_ints(
            raw.get("initial_history_tokens_range", d.initial_history_tokens_range)
        ),
        decode_tokens_per_second_range=_pair_floats(
            raw.get("decode_tokens_per_second_range", d.decode_tokens_per_second_range)
        ),
        crp_innovation_concentration_range=_pair_floats(
            raw.get("crp_innovation_concentration_range", d.crp_innovation_concentration_range)
        ),
        pitman_yor_discount_range=_pair_floats(
            raw.get("pitman_yor_discount_range", d.pitman_yor_discount_range)
        ),
        temporal_recency_weight_range=_pair_floats(
            raw.get("temporal_recency_weight_range", d.temporal_recency_weight_range)
        ),
        implicit_dependency_probability_range=_pair_floats(
            raw.get(
                "implicit_dependency_probability_range",
                d.implicit_dependency_probability_range,
            )
        ),
        revision_hazard_rate_range=_pair_floats(
            raw.get("revision_hazard_rate_range", d.revision_hazard_rate_range)
        ),
        write_effect_probability_range=_pair_floats(
            raw.get("write_effect_probability_range", d.write_effect_probability_range)
        ),
        immediate_write_fraction_range=_pair_floats(
            raw.get("immediate_write_fraction_range", d.immediate_write_fraction_range)
        ),
        tier2_median_latency_seconds_range=_pair_floats(
            raw.get("tier2_median_latency_seconds_range", d.tier2_median_latency_seconds_range)
        ),
        target_judge_accuracy_range=_pair_floats(
            raw.get("target_judge_accuracy_range", d.target_judge_accuracy_range)
        ),
        thinking_distribution_families=tuple(
            str(x)
            for x in raw.get("thinking_distribution_families", d.thinking_distribution_families)
        ),
    )
