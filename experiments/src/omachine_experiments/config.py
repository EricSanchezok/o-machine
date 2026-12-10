"""Centralized Parameter Registry for O-Machine Experiments.

ALL tunable parameters for the discrete-event simulator live in this single file.
No simulation module should hardcode magic numbers or hidden defaults.

Organization of this file:
  1. Enums: ConcurrencyStrategy, ImmediateStepPlacement, ValidatorErrorMode
  2. TaskProfileConfig: Per-step LLM latency, token volume, tool delay, and action effect mix
  3. ArrivalStreamConfig: Arrival stream timing, long/short mix, and mid-flight revision rules
  4. StateContentionConfig: Abstract state-slot universe, Zipf hot-spots, and implicit dependencies
  5. PrefixCacheCostConfig: Context length, KV-cache prefix discount, and token cost weights
  6. ValidatorPredicateConfig: Two-tier latency, cost, direct error rates, and Gaussian ROC model
  7. ProtocolRuntimeConfig: Table 1 baseline selectors, retry caps, and Section 5.3 ablation switches
  8. SimulationExperimentConfig: Top-level experiment container with YAML & dot-path sweep helpers
"""

from __future__ import annotations

from dataclasses import dataclass, field, fields, is_dataclass, replace
from enum import Enum, StrEnum
from pathlib import Path
from typing import Any

import yaml

from omachine_experiments.distributions import (
    ConstantDist,
    DistributionSpec,
    ExponentialDist,
    IntegerDist,
    TruncatedNormalDist,
    UniformDist,
    distribution_from_dict,
)

# ============================================================================
# 1. Core Strategy & Behavior Enums
# ============================================================================


class ConcurrencyStrategy(StrEnum):
    """All six shared-history concurrency strategies defined in Table 1 (Section 5.1)."""

    # Single active trajectory, eager effects; new arrivals wait in FIFO order.
    INTRA_SESSION_QUEUEING = "intra_session_queueing"

    # Single active trajectory, eager effects; new arrival aborts active run and restarts it later.
    PREEMPTION = "preemption"

    # Single active trajectory, eager effects; new arrival coalesces at the next step boundary.
    STEP_BOUNDARY_STEERING = "step_boundary_steering"

    # Unbounded parallel trajectories, eager effects, unchecked commits (no commutativity check).
    FORKED_SESSIONS = "forked_sessions"

    # Unbounded parallel trajectories, staged deferrable effects, strict version check (v_u == v).
    BUFFERED_STRICT_OCC = "buffered_strict_occ"

    # Full Algorithm 1: sandboxed staging + arrival coalescing + two-tier commutativity commit.
    STAGED_COMMUTATIVE = "staged_commutative"


class ImmediateStepPlacement(StrEnum):
    """Controls where immediate-effect steps (A_imm) appear along a multi-step trajectory."""

    # Any write step may be immediate with probability determined by immediate_write_ratio.
    UNIFORM = "uniform"

    # Immediate actions concentrate in the first half of a multi-step task.
    EARLY_STEPS = "early_steps"

    # Immediate actions concentrate at the final step (e.g., draft locally, commit externally at end).
    FINAL_STEP = "final_step"


class ValidatorErrorMode(StrEnum):
    """Parameterization mode for Tier 2 semantic judge classification errors."""

    # Directly specify false_negative_rate (p_fn) and false_positive_rate (p_fp).
    DIRECT_RATES = "direct_rates"

    # Gaussian signal-detection model: discriminability d' + fail-closed threshold theta in (0, 1).
    # Sweeping commutativity_threshold smoothly traces the precision-recall / ROC trade-off curve.
    GAUSSIAN_ROC = "gaussian_roc"


class CommitValidationMode(StrEnum):
    """Effective commit validation behavior resolved from strategy + ablation overrides."""

    # Commit unconditionally without calling any validator (Forked sessions).
    ALWAYS_COMMUTE = "always_commute"

    # Reject any snapshot lag v_u < v syntactically with zero judge cost (Buffered strict OCC).
    STRICT_VERSION_MATCH = "strict_version_match"

    # Run conservative two-tier commutativity checking (Algorithm 1).
    TWO_TIER_SEMANTIC = "two_tier_semantic"


# ============================================================================
# 2. Task Execution Profile Parameters (Steps, Thinking Time, Tokens, Actions)
# ============================================================================


@dataclass(frozen=True)
class TaskProfileConfig:
    """Parameterized stochastic profile describing one class of tasks (brief or multi-step).

    All durations are in seconds; all context sizes are in tokens.
    """

    # Number of ReAct reasoning-and-tool steps per task execution.
    step_count: DistributionSpec = field(default_factory=lambda: ConstantDist(1.0))

    # Per-step LLM wall-clock thinking latency (seconds) when token-coupled latency is disabled.
    # Supports any distribution, e.g., TruncatedNormalDist(mean=15.0, std=8.0, low=5.0, high=60.0).
    thinking_duration_seconds: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=4.0, std=1.5, low=1.0, high=12.0)
    )

    # New observation / prompt tokens appended to the trajectory at each step.
    step_input_tokens: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=300.0, std=100.0, low=64.0, high=1500.0)
    )

    # Output tokens generated by the model at each step: l(y) in Eq. (1).
    step_output_tokens: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=180.0, std=60.0, low=32.0, high=1000.0)
    )

    # External tool call execution latency per step (seconds).
    tool_duration_seconds: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=0.8, std=0.4, low=0.05, high=5.0)
    )

    # Number of abstract state slots read during each step.
    read_slots_per_step: DistributionSpec = field(default_factory=lambda: ConstantDist(1.0))

    # Number of abstract state slots written during each write step (ignored on read-only steps).
    write_slots_per_step: DistributionSpec = field(default_factory=lambda: ConstantDist(1.0))

    # Orthogonal action-effect parameterization (no simplex coupling during parameter sweeps):
    # - write_step_ratio: probability that a step emits an external write action (otherwise read-only).
    # - immediate_fraction_of_writes (p_imm in Section 5.1): fraction of external write actions
    #   falling into A_imm (immediate barrier under lease L); the remainder fall into A_def (staged).
    write_step_ratio: float = 0.2
    immediate_fraction_of_writes: float = 0.0

    # Placement bias for immediate actions across multi-step tasks.
    immediate_step_placement: ImmediateStepPlacement = ImmediateStepPlacement.UNIFORM

    @property
    def read_only_step_ratio(self) -> float:
        return 1.0 - self.write_step_ratio

    @property
    def deferrable_write_ratio(self) -> float:
        return self.write_step_ratio * (1.0 - self.immediate_fraction_of_writes)

    @property
    def immediate_write_ratio(self) -> float:
        return self.write_step_ratio * self.immediate_fraction_of_writes

    def validate(self, label: str = "task_profile") -> None:
        for name, value in (
            ("write_step_ratio", self.write_step_ratio),
            ("immediate_fraction_of_writes", self.immediate_fraction_of_writes),
        ):
            if not 0.0 <= value <= 1.0:
                raise ValueError(f"{label}.{name} must be in [0.0, 1.0], got {value}")


# ============================================================================
# 3. Arrival Stream & Mid-Flight Intent Revision Parameters
# ============================================================================


@dataclass(frozen=True)
class ArrivalStreamConfig:
    """Controls the asynchronous arrival stream {(x_i, t_i)} and mid-flight revisions."""

    # Total number of incoming arrivals N in each simulation episode.
    arrival_count: int = 24

    # Gap between consecutive arrivals (t_i - t_{i-1}) in seconds.
    inter_arrival_seconds: DistributionSpec = field(
        default_factory=lambda: ExponentialDist(mean=12.0, low=0.2, high=120.0)
    )

    # Probability that an independent arrival uses long_task_profile instead of short_task_profile.
    long_task_probability: float = 0.25

    # Probability that a newly generated arrival is a mid-flight revision or cancellation
    # targeting an earlier multi-step arrival rather than a fresh independent task.
    mid_flight_revision_probability: float = 0.0

    # Conditional probability that a revision arrival completely cancels its target task
    # (pruning all buffered actions) rather than modifying intent and appending revised steps.
    full_cancellation_probability: float = 0.3

    # Progress fraction f in (0, 1) along the target task's standalone duration when a
    # scheduled mid-flight revision arrives (used by Regime 2 and random revision placement).
    revision_arrival_progress_ratio: DistributionSpec = field(
        default_factory=lambda: UniformDist(low=0.25, high=0.75)
    )

    # Fraction of already-completed steps whose drafted context is preserved without rework
    # when a MODIFY_IN_PLACE revision coalesces into an active trajectory (1.0 = zero rework on
    # already-completed steps, only finish remaining steps + suffix; 0.0 = redo all completed steps).
    coalesced_draft_reuse_ratio: float = 0.85

    # Extra adaptation steps appended after in-place modification coalescing (e.g., converting
    # buffered drafts to the updated format/policy).
    coalesced_revision_suffix_steps: DistributionSpec = field(
        default_factory=lambda: IntegerDist(ConstantDist(1.0), min_value=1, max_value=3)
    )

    # Number of steps executed if a revision arrives separately (no coalescing) and commits on its own.
    standalone_revision_steps: DistributionSpec = field(
        default_factory=lambda: IntegerDist(ConstantDist(1.0), min_value=1, max_value=2)
    )

    # Optional structured orthogonal-interleaving override for Regime 1 / Proposition 3:
    # When True, arrival 0 is always a long task at t=0 followed by (arrival_count - 1) short tasks
    # spaced by inter_arrival_seconds on strictly disjoint state slots.
    force_orthogonal_interleaving_pattern: bool = False

    # Optional structured mid-flight-revision override for Regime 2:
    # When True, arrival 0 is a long deferrable task at t=0 and arrival 1 is a revision arriving at
    # exact progress fraction sampled from revision_arrival_progress_ratio.
    force_single_target_revision_pattern: bool = False

    def validate(self) -> None:
        if self.arrival_count < 1:
            raise ValueError(f"arrival_stream.arrival_count must be >= 1, got {self.arrival_count}")
        for name, value in (
            ("long_task_probability", self.long_task_probability),
            ("mid_flight_revision_probability", self.mid_flight_revision_probability),
            ("full_cancellation_probability", self.full_cancellation_probability),
            ("coalesced_draft_reuse_ratio", self.coalesced_draft_reuse_ratio),
        ):
            if not 0.0 <= value <= 1.0:
                raise ValueError(f"arrival_stream.{name} must be in [0.0, 1.0], got {value}")


# ============================================================================
# 4. Abstract State-Slot Space & Semantic Contention Parameters
# ============================================================================


@dataclass(frozen=True)
class StateContentionConfig:
    """Controls the domain-agnostic abstract state slots and structural vs implicit visibility."""

    # Number of discrete abstract state slots {0, ..., total_state_slots - 1} in the world state.
    total_state_slots: int = 32

    # Zipf skew exponent for slot popularity:
    # 0.0 = uniform low contention; 1.0..1.5 = skewed hot-spot contention.
    slot_access_skew_zipf_exponent: float = 0.0

    # Optional calibrated pairwise semantic conflict probability p_conf in [0.0, 1.0] (Regime 3).
    # When set, each task accesses a shared contention slot with probability sqrt(p_conf) and
    # otherwise accesses private disjoint slots, producing exact pairwise conflict rate p_conf.
    # When None, slots are sampled naturally from [0, total_state_slots - 1] via Zipf/Uniform.
    explicit_pairwise_conflict_probability: float | None = None

    # Probability that a state-slot dependency is purely implicit/conversational (omitted from
    # structured resource keys R_u^res / W_u^res). Implicit dependencies bypass Tier 1 structural
    # filtering and require Tier 2 semantic judging.
    implicit_dependency_probability: float = 0.25

    # Whether raw incoming arrivals x_i in OnArrive lack explicit resource keys before tool calls
    # execute (True matches Section 3.2: free-text arrivals always pass to Tier 2 in D_arr).
    free_text_arrivals_hide_resource_keys: bool = True

    def validate(self) -> None:
        if self.total_state_slots < 1:
            raise ValueError(
                f"state_contention.total_state_slots must be >= 1, got {self.total_state_slots}"
            )
        if self.slot_access_skew_zipf_exponent < 0.0:
            raise ValueError("state_contention.slot_access_skew_zipf_exponent must be >= 0.0")
        if self.explicit_pairwise_conflict_probability is not None and not (
            0.0 <= self.explicit_pairwise_conflict_probability <= 1.0
        ):
            raise ValueError(
                "state_contention.explicit_pairwise_conflict_probability must be in [0.0, 1.0]"
            )
        if not 0.0 <= self.implicit_dependency_probability <= 1.0:
            raise ValueError(
                "state_contention.implicit_dependency_probability must be in [0.0, 1.0]"
            )


# ============================================================================
# 5. Prefix-Cache Tree & Compute Cost Parameters (Equation 1)
# ============================================================================


@dataclass(frozen=True)
class PrefixCacheCostConfig:
    """Controls shared-history token accounting, KV-cache discounting, and optional token-coupled latency."""

    # Token length of initial shared history H_0 before the first arrival.
    initial_history_tokens: int = 8192

    # Whether H_0 is already warm in the inference engine's KV prefix cache at t = 0.
    initial_history_prewarmed: bool = True

    # Token length of each incoming message / trigger x_i appended to history.
    arrival_input_tokens: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=120.0, std=40.0, low=24.0, high=512.0)
    )

    # Token length of the append-only revocation note injected when in-place coalescing prunes B_u.
    revocation_note_tokens: int = 32

    # Prefix-cache discount factor gamma in (0.0, 1.0] from Eq. (1).
    # Example: 0.1 means cached prefix reads cost 10% of uncached prefill tokens.
    cached_prefill_discount: float = 0.1

    # Relative cost weight omega > 0 for generated output tokens vs uncached input tokens in Eq. (1).
    # Example: 4.0 matches standard LLM API pricing where output tokens cost 4x input tokens.
    output_token_cost_weight: float = 4.0

    # Optional token-coupled latency mode:
    # - False (default): step thinking latency is drawn directly from TaskProfileConfig.thinking_duration_seconds.
    # - True: step thinking latency is computed from cached/uncached prefill throughput + decode speed,
    #   letting long-context growth and KV-cache misses directly affect wall-clock time.
    couple_thinking_time_to_tokens: bool = False
    uncached_prefill_tokens_per_second: float = 4000.0
    cached_prefill_tokens_per_second: float = 40000.0
    decode_tokens_per_second: float = 60.0

    def validate(self) -> None:
        if self.initial_history_tokens < 0:
            raise ValueError("prefix_cache_cost.initial_history_tokens must be >= 0")
        if self.revocation_note_tokens < 0:
            raise ValueError("prefix_cache_cost.revocation_note_tokens must be >= 0")
        if not 0.0 < self.cached_prefill_discount <= 1.0:
            raise ValueError("prefix_cache_cost.cached_prefill_discount must be in (0.0, 1.0]")
        if self.output_token_cost_weight <= 0.0:
            raise ValueError("prefix_cache_cost.output_token_cost_weight must be > 0.0")
        if self.couple_thinking_time_to_tokens:
            for name, rate in (
                ("uncached_prefill_tokens_per_second", self.uncached_prefill_tokens_per_second),
                ("cached_prefill_tokens_per_second", self.cached_prefill_tokens_per_second),
                ("decode_tokens_per_second", self.decode_tokens_per_second),
            ):
                if rate <= 0.0:
                    raise ValueError(f"prefix_cache_cost.{name} must be > 0.0")


# ============================================================================
# 6. Two-Tier Commutativity Validator & ROC Error Model Parameters
# ============================================================================


@dataclass(frozen=True)
class ValidatorPredicateConfig:
    """Controls latency, compute cost, and error behavior of Tier 1 and Tier 2 predicates."""

    # Tier 1 structural resource-key intersection latency (seconds) and token cost (typically zero).
    tier1_latency_seconds: float = 0.0
    tier1_cost_tokens: float = 0.0

    # Tier 2 lightweight semantic judge wall-clock latency: tau_chk (seconds).
    tier2_latency_seconds: DistributionSpec = field(
        default_factory=lambda: TruncatedNormalDist(mean=0.25, std=0.06, low=0.08, high=0.6)
    )

    # Tier 2 semantic judge equivalent compute cost in Eq. (1) token units: c_chk.
    # Compact footprints (~300 tokens) run on a lightweight judge model (~10x cheaper than main oracle).
    tier2_cost_tokens: float = 60.0

    # Error parameterization mode: DIRECT_RATES or GAUSSIAN_ROC.
    error_mode: ValidatorErrorMode = ValidatorErrorMode.DIRECT_RATES

    # --- Parameters used when error_mode == DIRECT_RATES ---
    # Probability that Tier 2 misses a true conflict / non-commutative pair (returns COMMUTE): p_fn.
    false_negative_rate: float = 0.02

    # Probability that Tier 2 falsely flags a genuinely commuting pair as CONFLICT: p_fp.
    false_positive_rate: float = 0.05

    # Optional separate error rates for arrival classifier D_arr(x, u);
    # By default, checking whether a message explicitly revises/cancels an in-flight task has a much
    # lower false-alarm rate (0.5%) than fail-closed commit-time state-dependency checking (5%).
    # Set to None to force D_arr to share false_negative_rate / false_positive_rate identically.
    arrival_false_negative_rate: float | None = None
    arrival_false_positive_rate: float | None = 0.005

    # --- Parameters used when error_mode == GAUSSIAN_ROC ---
    # Separation d' > 0 between true-conflict score distribution N(d', 1) and commuting N(0, 1).
    # Higher d' represents a stronger Tier 2 judge model.
    discriminability_d_prime: float = 3.2

    # Fail-closed decision threshold theta in (0, 1) from Section 3.2 for commit validator D_val:
    # Tier 2 returns COMMUTE iff estimated conflict probability <= theta (confidence >= 1 - theta).
    # Smaller theta => safer (lower p_fn, higher p_fp); larger theta => faster (higher p_fn, lower p_fp).
    commutativity_threshold: float = 0.15

    # Optional separate fail-closed threshold theta_arr in (0, 1) for arrival classifier D_arr
    # under GAUSSIAN_ROC mode. When None, D_arr shares `commutativity_threshold` above.
    arrival_commutativity_threshold: float | None = None

    # Prior conflict probability assumed by the Bayesian posterior score inside GAUSSIAN_ROC mode.
    roc_prior_conflict_probability: float = 0.5

    def validate(self) -> None:
        if self.tier1_latency_seconds < 0.0 or self.tier1_cost_tokens < 0.0:
            raise ValueError("Tier 1 latency and cost must be >= 0.0")
        if self.tier2_cost_tokens < 0.0:
            raise ValueError("validator.tier2_cost_tokens must be >= 0.0")
        for name, prob in (
            ("false_negative_rate", self.false_negative_rate),
            ("false_positive_rate", self.false_positive_rate),
            ("roc_prior_conflict_probability", self.roc_prior_conflict_probability),
        ):
            if not 0.0 <= prob <= 1.0:
                raise ValueError(f"validator.{name} must be in [0.0, 1.0], got {prob}")
        for name, maybe_prob in (
            ("arrival_false_negative_rate", self.arrival_false_negative_rate),
            ("arrival_false_positive_rate", self.arrival_false_positive_rate),
        ):
            if maybe_prob is not None and not 0.0 <= maybe_prob <= 1.0:
                raise ValueError(f"validator.{name} must be in [0.0, 1.0], got {maybe_prob}")
        if self.discriminability_d_prime <= 0.0:
            raise ValueError("validator.discriminability_d_prime must be > 0.0")
        if not 0.0 < self.commutativity_threshold < 1.0:
            raise ValueError("validator.commutativity_threshold must be strictly inside (0.0, 1.0)")
        if self.arrival_commutativity_threshold is not None and not (
            0.0 < self.arrival_commutativity_threshold < 1.0
        ):
            raise ValueError(
                "validator.arrival_commutativity_threshold must be strictly inside (0.0, 1.0)"
            )


# ============================================================================
# 7. Protocol Runtime & Component Ablation Switches (Table 1 & Section 5.3)
# ============================================================================


@dataclass(frozen=True)
class ProtocolRuntimeConfig:
    """Selects a concurrency strategy and exposes clean ablation overrides for Section 5.3."""

    # Active concurrency strategy from Table 1.
    strategy: ConcurrencyStrategy = ConcurrencyStrategy.STAGED_COMMUTATIVE

    # Starvation-prevention retry cap r_max >= 1 (Algorithm 1 line 97).
    # Once rebranch_count >= max_rebranch_attempts, the trajectory acquires exclusive lease L.
    max_rebranch_attempts: int = 2

    # Optional concurrency cap |T| <= max_concurrent_trajectories (None = unbounded for multi-branch
    # strategies; single-trajectory strategies always enforce 1).
    max_concurrent_trajectories: int | None = None

    # --- Explicit Section 5.3 Component Ablation Overrides ---
    # Leave as None to inherit the canonical Table 1 behavior of `strategy`.
    # Set explicitly to True/False to isolate individual mechanisms without editing engine code.

    # Ablation 1: Disable effect staging (forces A_def = empty set; writes emit eagerly).
    override_enable_effect_staging: bool | None = None

    # Ablation 2: Disable arrival coalescing (forces D_arr == COMMUTE; skips OnArrive checks).
    override_enable_arrival_coalescing: bool | None = None

    # Ablation 3: Disable Tier 1 structural filter (routes all validation checks to Tier 2).
    override_enable_tier1_filter: bool | None = None

    # Ablation 4: Disable early-barrier validation at immediate actions (forces unconditional rebase
    # whenever v_u < v on entering an A_imm step, instead of preserving orthogonal prior work).
    override_enable_early_immediate_barrier: bool | None = None

    # Optional wall-clock limit per episode as a safety guard against misconfigured streams.
    max_simulation_events: int = 200_000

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
# 8. Top-Level Experiment & Sweep Configuration Container
# ============================================================================


@dataclass(frozen=True)
class RandomizedEnsembleConfig:
    """Bounds for sampling random environment configurations (Main Comparison W4 robustness test).

    When attached to `SimulationExperimentConfig.randomized_ensemble`, each Monte Carlo trial
    first samples an entire operating environment across these parameter ranges and distribution
    families (TruncatedNormal, heavy-tailed LogNormal, and Bimodal thinking latencies), then
    evaluates all compared strategies on that identical sampled world.
    """

    enabled: bool = False
    arrival_count_range: tuple[int, int] = (16, 32)
    mean_inter_arrival_seconds_range: tuple[float, float] = (3.5, 14.0)
    long_task_probability_range: tuple[float, float] = (0.15, 0.50)
    long_task_mean_steps_range: tuple[float, float] = (5.0, 12.0)
    long_task_mean_thinking_seconds_range: tuple[float, float] = (5.0, 18.0)
    short_task_mean_thinking_seconds_range: tuple[float, float] = (1.2, 4.0)
    pairwise_conflict_probability_range: tuple[float, float] = (0.0, 0.45)
    implicit_dependency_probability_range: tuple[float, float] = (0.10, 0.65)
    mid_flight_revision_probability_range: tuple[float, float] = (0.0, 0.30)
    immediate_write_fraction_range: tuple[float, float] = (0.0, 0.40)
    cached_prefill_discount_range: tuple[float, float] = (0.05, 0.25)
    output_token_cost_weight_range: tuple[float, float] = (3.0, 5.0)
    tier2_mean_latency_seconds_range: tuple[float, float] = (0.12, 0.50)
    thinking_distribution_families: tuple[str, ...] = (
        "truncated_normal",
        "log_normal",
        "bimodal",
    )

    def validate(self) -> None:
        if (
            self.arrival_count_range[0] < 2
            or self.arrival_count_range[0] > self.arrival_count_range[1]
        ):
            raise ValueError(f"Invalid arrival_count_range: {self.arrival_count_range}")
        for name, (low, high) in (
            ("mean_inter_arrival_seconds_range", self.mean_inter_arrival_seconds_range),
            ("long_task_probability_range", self.long_task_probability_range),
            ("long_task_mean_steps_range", self.long_task_mean_steps_range),
            ("long_task_mean_thinking_seconds_range", self.long_task_mean_thinking_seconds_range),
            ("short_task_mean_thinking_seconds_range", self.short_task_mean_thinking_seconds_range),
            ("pairwise_conflict_probability_range", self.pairwise_conflict_probability_range),
            ("implicit_dependency_probability_range", self.implicit_dependency_probability_range),
            ("mid_flight_revision_probability_range", self.mid_flight_revision_probability_range),
            ("immediate_write_fraction_range", self.immediate_write_fraction_range),
            ("cached_prefill_discount_range", self.cached_prefill_discount_range),
            ("output_token_cost_weight_range", self.output_token_cost_weight_range),
            ("tier2_mean_latency_seconds_range", self.tier2_mean_latency_seconds_range),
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
    """Defines a 1D parameter sweep over any dot-separated field in SimulationExperimentConfig.

    Examples:
      - parameter_path="validator.commutativity_threshold", values=(0.01, 0.05, 0.15, 0.35, 0.65)
      - parameter_path="state_contention.explicit_pairwise_conflict_probability", values=(0.0, 0.2, 0.5, 0.8)
      - parameter_path="long_task_profile.immediate_write_ratio", values=(0.0, 0.2, 0.5, 0.8)
    """

    parameter_path: str
    display_label: str
    values: tuple[Any, ...]


def _default_short_task_profile() -> TaskProfileConfig:
    """Default profile for brief, low-step queries/triggers."""
    return TaskProfileConfig(
        step_count=ConstantDist(1.0),
        thinking_duration_seconds=TruncatedNormalDist(mean=2.0, std=0.6, low=0.5, high=6.0),
        step_input_tokens=TruncatedNormalDist(mean=200.0, std=60.0, low=40.0, high=800.0),
        step_output_tokens=TruncatedNormalDist(mean=140.0, std=45.0, low=32.0, high=600.0),
        tool_duration_seconds=TruncatedNormalDist(mean=0.3, std=0.15, low=0.05, high=2.0),
        read_slots_per_step=ConstantDist(1.0),
        write_slots_per_step=ConstantDist(1.0),
        write_step_ratio=0.15,
        immediate_fraction_of_writes=0.0,
    )


def _default_long_task_profile() -> TaskProfileConfig:
    """Default profile for multi-step background or tool-heavy workflows."""
    return TaskProfileConfig(
        step_count=IntegerDist(
            TruncatedNormalDist(mean=8.0, std=2.0, low=4.0, high=16.0),
            min_value=4,
            max_value=16,
        ),
        thinking_duration_seconds=TruncatedNormalDist(mean=8.0, std=3.0, low=2.0, high=30.0),
        step_input_tokens=TruncatedNormalDist(mean=500.0, std=150.0, low=100.0, high=2000.0),
        step_output_tokens=TruncatedNormalDist(mean=320.0, std=100.0, low=64.0, high=1200.0),
        tool_duration_seconds=TruncatedNormalDist(mean=1.5, std=0.7, low=0.1, high=8.0),
        read_slots_per_step=ConstantDist(2.0),
        write_slots_per_step=ConstantDist(1.0),
        write_step_ratio=0.70,
        immediate_fraction_of_writes=0.0,
    )


@dataclass(frozen=True)
class SimulationExperimentConfig:
    """Master configuration container combining every parameter group for a simulation study."""

    experiment_name: str = "default_simulation"
    description: str = "Domain-agnostic parameterized concurrent agent execution experiment."

    # Deterministic base seed split via numpy SeedSequence into independent episode + validator streams.
    base_random_seed: int = 20261210

    # Number of independent Monte Carlo episodes evaluated per (strategy, sweep_value) point.
    num_monte_carlo_trials: int = 100

    # Which concurrency strategies from Table 1 to compare under identical CRN episodes.
    compared_strategies: tuple[ConcurrencyStrategy, ...] = (
        ConcurrencyStrategy.INTRA_SESSION_QUEUEING,
        ConcurrencyStrategy.PREEMPTION,
        ConcurrencyStrategy.STEP_BOUNDARY_STEERING,
        ConcurrencyStrategy.FORKED_SESSIONS,
        ConcurrencyStrategy.BUFFERED_STRICT_OCC,
        ConcurrencyStrategy.STAGED_COMMUTATIVE,
    )

    # Hierarchical parameter groups (every tunable knob in the entire simulator):
    arrival_stream: ArrivalStreamConfig = field(default_factory=ArrivalStreamConfig)
    short_task_profile: TaskProfileConfig = field(default_factory=_default_short_task_profile)
    long_task_profile: TaskProfileConfig = field(default_factory=_default_long_task_profile)
    state_contention: StateContentionConfig = field(default_factory=StateContentionConfig)
    prefix_cache_cost: PrefixCacheCostConfig = field(default_factory=PrefixCacheCostConfig)
    validator: ValidatorPredicateConfig = field(default_factory=ValidatorPredicateConfig)
    protocol: ProtocolRuntimeConfig = field(default_factory=ProtocolRuntimeConfig)

    # Optional 1D parameter sweep axis.
    sweep_axis: ParameterSweepAxis | None = None

    # Optional multi-distribution randomized hyperparameter ensemble (Main Comparison W4).
    randomized_ensemble: RandomizedEnsembleConfig | None = None

    def validate(self) -> None:
        if self.num_monte_carlo_trials < 1:
            raise ValueError("num_monte_carlo_trials must be >= 1")
        if not self.compared_strategies:
            raise ValueError("compared_strategies must contain at least one strategy")
        self.arrival_stream.validate()
        self.short_task_profile.validate("short_task_profile")
        self.long_task_profile.validate("long_task_profile")
        self.state_contention.validate()
        self.prefix_cache_cost.validate()
        self.validator.validate()
        self.protocol.validate()
        if self.randomized_ensemble is not None:
            self.randomized_ensemble.validate()

    def with_strategy(self, strategy: ConcurrencyStrategy) -> SimulationExperimentConfig:
        """Return a copy targeting a specific ConcurrencyStrategy while preserving overrides."""
        return replace(self, protocol=replace(self.protocol, strategy=strategy))

    def with_override(self, dot_path: str, value: Any) -> SimulationExperimentConfig:
        """Return a validated copy with one nested field updated via dot-separated path.

        Example:
            config.with_override("validator.commutativity_threshold", 0.05)
        """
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
                values=tuple(sweep_raw["values"]),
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
            arrival_stream=_deserialize_arrival_stream(raw.get("arrival_stream", {})),
            short_task_profile=_deserialize_task_profile(
                raw.get("short_task_profile", {}), _default_short_task_profile()
            ),
            long_task_profile=_deserialize_task_profile(
                raw.get("long_task_profile", {}), _default_long_task_profile()
            ),
            state_contention=_deserialize_state_contention(raw.get("state_contention", {})),
            prefix_cache_cost=_deserialize_prefix_cache_cost(raw.get("prefix_cache_cost", {})),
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
    return distribution_from_dict(payload)


def _deserialize_task_profile(
    raw: dict[str, Any], defaults: TaskProfileConfig
) -> TaskProfileConfig:
    return TaskProfileConfig(
        step_count=_maybe_dist(raw.get("step_count"), defaults.step_count),
        thinking_duration_seconds=_maybe_dist(
            raw.get("thinking_duration_seconds"), defaults.thinking_duration_seconds
        ),
        step_input_tokens=_maybe_dist(raw.get("step_input_tokens"), defaults.step_input_tokens),
        step_output_tokens=_maybe_dist(raw.get("step_output_tokens"), defaults.step_output_tokens),
        tool_duration_seconds=_maybe_dist(
            raw.get("tool_duration_seconds"), defaults.tool_duration_seconds
        ),
        read_slots_per_step=_maybe_dist(
            raw.get("read_slots_per_step"), defaults.read_slots_per_step
        ),
        write_slots_per_step=_maybe_dist(
            raw.get("write_slots_per_step"), defaults.write_slots_per_step
        ),
        write_step_ratio=float(raw.get("write_step_ratio", defaults.write_step_ratio)),
        immediate_fraction_of_writes=float(
            raw.get("immediate_fraction_of_writes", defaults.immediate_fraction_of_writes)
        ),
        immediate_step_placement=ImmediateStepPlacement(
            raw.get("immediate_step_placement", defaults.immediate_step_placement.value)
        ),
    )


def _deserialize_arrival_stream(raw: dict[str, Any]) -> ArrivalStreamConfig:
    defaults = ArrivalStreamConfig()
    return ArrivalStreamConfig(
        arrival_count=int(raw.get("arrival_count", defaults.arrival_count)),
        inter_arrival_seconds=_maybe_dist(
            raw.get("inter_arrival_seconds"), defaults.inter_arrival_seconds
        ),
        long_task_probability=float(
            raw.get("long_task_probability", defaults.long_task_probability)
        ),
        mid_flight_revision_probability=float(
            raw.get("mid_flight_revision_probability", defaults.mid_flight_revision_probability)
        ),
        full_cancellation_probability=float(
            raw.get("full_cancellation_probability", defaults.full_cancellation_probability)
        ),
        revision_arrival_progress_ratio=_maybe_dist(
            raw.get("revision_arrival_progress_ratio"), defaults.revision_arrival_progress_ratio
        ),
        coalesced_draft_reuse_ratio=float(
            raw.get("coalesced_draft_reuse_ratio", defaults.coalesced_draft_reuse_ratio)
        ),
        coalesced_revision_suffix_steps=_maybe_dist(
            raw.get("coalesced_revision_suffix_steps"), defaults.coalesced_revision_suffix_steps
        ),
        standalone_revision_steps=_maybe_dist(
            raw.get("standalone_revision_steps"), defaults.standalone_revision_steps
        ),
        force_orthogonal_interleaving_pattern=bool(
            raw.get(
                "force_orthogonal_interleaving_pattern",
                defaults.force_orthogonal_interleaving_pattern,
            )
        ),
        force_single_target_revision_pattern=bool(
            raw.get(
                "force_single_target_revision_pattern",
                defaults.force_single_target_revision_pattern,
            )
        ),
    )


def _deserialize_state_contention(raw: dict[str, Any]) -> StateContentionConfig:
    defaults = StateContentionConfig()
    explicit_conflict = raw.get(
        "explicit_pairwise_conflict_probability", defaults.explicit_pairwise_conflict_probability
    )
    return StateContentionConfig(
        total_state_slots=int(raw.get("total_state_slots", defaults.total_state_slots)),
        slot_access_skew_zipf_exponent=float(
            raw.get("slot_access_skew_zipf_exponent", defaults.slot_access_skew_zipf_exponent)
        ),
        explicit_pairwise_conflict_probability=(
            None if explicit_conflict is None else float(explicit_conflict)
        ),
        implicit_dependency_probability=float(
            raw.get("implicit_dependency_probability", defaults.implicit_dependency_probability)
        ),
        free_text_arrivals_hide_resource_keys=bool(
            raw.get(
                "free_text_arrivals_hide_resource_keys",
                defaults.free_text_arrivals_hide_resource_keys,
            )
        ),
    )


def _deserialize_prefix_cache_cost(raw: dict[str, Any]) -> PrefixCacheCostConfig:
    defaults = PrefixCacheCostConfig()
    return PrefixCacheCostConfig(
        initial_history_tokens=int(
            raw.get("initial_history_tokens", defaults.initial_history_tokens)
        ),
        initial_history_prewarmed=bool(
            raw.get("initial_history_prewarmed", defaults.initial_history_prewarmed)
        ),
        arrival_input_tokens=_maybe_dist(
            raw.get("arrival_input_tokens"), defaults.arrival_input_tokens
        ),
        revocation_note_tokens=int(
            raw.get("revocation_note_tokens", defaults.revocation_note_tokens)
        ),
        cached_prefill_discount=float(
            raw.get("cached_prefill_discount", defaults.cached_prefill_discount)
        ),
        output_token_cost_weight=float(
            raw.get("output_token_cost_weight", defaults.output_token_cost_weight)
        ),
        couple_thinking_time_to_tokens=bool(
            raw.get("couple_thinking_time_to_tokens", defaults.couple_thinking_time_to_tokens)
        ),
        uncached_prefill_tokens_per_second=float(
            raw.get(
                "uncached_prefill_tokens_per_second",
                defaults.uncached_prefill_tokens_per_second,
            )
        ),
        cached_prefill_tokens_per_second=float(
            raw.get("cached_prefill_tokens_per_second", defaults.cached_prefill_tokens_per_second)
        ),
        decode_tokens_per_second=float(
            raw.get("decode_tokens_per_second", defaults.decode_tokens_per_second)
        ),
    )


def _deserialize_validator(raw: dict[str, Any]) -> ValidatorPredicateConfig:
    defaults = ValidatorPredicateConfig()
    arr_fn = raw.get("arrival_false_negative_rate", defaults.arrival_false_negative_rate)
    arr_fp = raw.get("arrival_false_positive_rate", defaults.arrival_false_positive_rate)
    arr_theta = raw.get("arrival_commutativity_threshold", defaults.arrival_commutativity_threshold)
    return ValidatorPredicateConfig(
        tier1_latency_seconds=float(
            raw.get("tier1_latency_seconds", defaults.tier1_latency_seconds)
        ),
        tier1_cost_tokens=float(raw.get("tier1_cost_tokens", defaults.tier1_cost_tokens)),
        tier2_latency_seconds=_maybe_dist(
            raw.get("tier2_latency_seconds"), defaults.tier2_latency_seconds
        ),
        tier2_cost_tokens=float(raw.get("tier2_cost_tokens", defaults.tier2_cost_tokens)),
        error_mode=ValidatorErrorMode(raw.get("error_mode", defaults.error_mode.value)),
        false_negative_rate=float(raw.get("false_negative_rate", defaults.false_negative_rate)),
        false_positive_rate=float(raw.get("false_positive_rate", defaults.false_positive_rate)),
        arrival_false_negative_rate=None if arr_fn is None else float(arr_fn),
        arrival_false_positive_rate=None if arr_fp is None else float(arr_fp),
        discriminability_d_prime=float(
            raw.get("discriminability_d_prime", defaults.discriminability_d_prime)
        ),
        commutativity_threshold=float(
            raw.get("commutativity_threshold", defaults.commutativity_threshold)
        ),
        arrival_commutativity_threshold=None if arr_theta is None else float(arr_theta),
        roc_prior_conflict_probability=float(
            raw.get("roc_prior_conflict_probability", defaults.roc_prior_conflict_probability)
        ),
    )


def _deserialize_protocol(raw: dict[str, Any]) -> ProtocolRuntimeConfig:
    defaults = ProtocolRuntimeConfig()
    max_conc = raw.get("max_concurrent_trajectories", defaults.max_concurrent_trajectories)
    return ProtocolRuntimeConfig(
        strategy=ConcurrencyStrategy(raw.get("strategy", defaults.strategy.value)),
        max_rebranch_attempts=int(raw.get("max_rebranch_attempts", defaults.max_rebranch_attempts)),
        max_concurrent_trajectories=None if max_conc is None else int(max_conc),
        override_enable_effect_staging=raw.get(
            "override_enable_effect_staging", defaults.override_enable_effect_staging
        ),
        override_enable_arrival_coalescing=raw.get(
            "override_enable_arrival_coalescing", defaults.override_enable_arrival_coalescing
        ),
        override_enable_tier1_filter=raw.get(
            "override_enable_tier1_filter", defaults.override_enable_tier1_filter
        ),
        override_enable_early_immediate_barrier=raw.get(
            "override_enable_early_immediate_barrier",
            defaults.override_enable_early_immediate_barrier,
        ),
        max_simulation_events=int(raw.get("max_simulation_events", defaults.max_simulation_events)),
    )


def _pair_floats(values: Any) -> tuple[float, float]:
    return (float(values[0]), float(values[1]))


def _deserialize_randomized_ensemble(raw: dict[str, Any]) -> RandomizedEnsembleConfig:
    defaults = RandomizedEnsembleConfig()
    arr_range = raw.get("arrival_count_range", defaults.arrival_count_range)
    return RandomizedEnsembleConfig(
        enabled=bool(raw.get("enabled", defaults.enabled)),
        arrival_count_range=(int(arr_range[0]), int(arr_range[1])),
        mean_inter_arrival_seconds_range=_pair_floats(
            raw.get("mean_inter_arrival_seconds_range", defaults.mean_inter_arrival_seconds_range)
        ),
        long_task_probability_range=_pair_floats(
            raw.get("long_task_probability_range", defaults.long_task_probability_range)
        ),
        long_task_mean_steps_range=_pair_floats(
            raw.get("long_task_mean_steps_range", defaults.long_task_mean_steps_range)
        ),
        long_task_mean_thinking_seconds_range=_pair_floats(
            raw.get(
                "long_task_mean_thinking_seconds_range",
                defaults.long_task_mean_thinking_seconds_range,
            )
        ),
        short_task_mean_thinking_seconds_range=_pair_floats(
            raw.get(
                "short_task_mean_thinking_seconds_range",
                defaults.short_task_mean_thinking_seconds_range,
            )
        ),
        pairwise_conflict_probability_range=_pair_floats(
            raw.get(
                "pairwise_conflict_probability_range",
                defaults.pairwise_conflict_probability_range,
            )
        ),
        implicit_dependency_probability_range=_pair_floats(
            raw.get(
                "implicit_dependency_probability_range",
                defaults.implicit_dependency_probability_range,
            )
        ),
        mid_flight_revision_probability_range=_pair_floats(
            raw.get(
                "mid_flight_revision_probability_range",
                defaults.mid_flight_revision_probability_range,
            )
        ),
        immediate_write_fraction_range=_pair_floats(
            raw.get("immediate_write_fraction_range", defaults.immediate_write_fraction_range)
        ),
        cached_prefill_discount_range=_pair_floats(
            raw.get("cached_prefill_discount_range", defaults.cached_prefill_discount_range)
        ),
        output_token_cost_weight_range=_pair_floats(
            raw.get("output_token_cost_weight_range", defaults.output_token_cost_weight_range)
        ),
        tier2_mean_latency_seconds_range=_pair_floats(
            raw.get("tier2_mean_latency_seconds_range", defaults.tier2_mean_latency_seconds_range)
        ),
        thinking_distribution_families=tuple(
            str(x)
            for x in raw.get(
                "thinking_distribution_families", defaults.thinking_distribution_families
            )
        ),
    )
