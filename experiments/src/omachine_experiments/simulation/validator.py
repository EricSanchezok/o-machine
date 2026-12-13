"""Geometry-driven two-tier commutativity predicates D_arr and D_val with content-scaled footprints.

Implements the conservative pipeline from Section 3.2 without static prior hacks:
  - Tier 1 structural filter: zero-API-cost explicit resource-key intersection.
  - Tier 2 lightweight semantic judge: evaluates pairwise coupling directly from unit intent vectors
    on the semantic hypersphere S^(d-1) with observation noise sigma_judge = 1 / d', content-scaled
    compact-footprint token billing, 1s-10s wall-clock latency, and fail-closed threshold theta.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from enum import StrEnum

import numpy as np
from scipy.stats import norm

from omachine_experiments.config import (
    PrefixCachePricingConfig,
    StateContentionConfig,
    ValidatorPredicateConfig,
)
from omachine_experiments.simulation.workload import TaskArrival


class ArrivalDecision(StrEnum):
    """Output of arrival classifier D_arr(x_i, u)."""

    COMMUTE = "commute"
    COALESCE = "coalesce"


class CommitDecision(StrEnum):
    """Output of validation predicate D_val(Delta, u)."""

    COMMUTE = "commute"
    CONFLICT = "conflict"


@dataclass(frozen=True)
class CompactFootprint:
    """Compact resource and semantic footprint F_u or F_Delta (Section 3.2)."""

    explicit_read_slots: frozenset[int]
    explicit_write_slots: frozenset[int]
    implicit_read_slots: frozenset[int]
    implicit_write_slots: frozenset[int]
    is_structured_read_only: bool
    summarized_step_count: int = 0
    summarized_content_tokens: int = 0
    raw_content_tokens: int = 0
    intent_vectors: tuple[tuple[float, ...], ...] = ()

    @property
    def all_read_slots(self) -> frozenset[int]:
        return self.explicit_read_slots | self.implicit_read_slots

    @property
    def all_write_slots(self) -> frozenset[int]:
        return self.explicit_write_slots | self.implicit_write_slots

    @classmethod
    def empty(cls) -> CompactFootprint:
        return cls(
            explicit_read_slots=frozenset(),
            explicit_write_slots=frozenset(),
            implicit_read_slots=frozenset(),
            implicit_write_slots=frozenset(),
            is_structured_read_only=True,
            summarized_step_count=0,
            summarized_content_tokens=0,
            raw_content_tokens=0,
            intent_vectors=(),
        )

    def merged_with(self, other: CompactFootprint) -> CompactFootprint:
        merged_vectors = tuple(dict.fromkeys(self.intent_vectors + other.intent_vectors))
        return CompactFootprint(
            explicit_read_slots=self.explicit_read_slots | other.explicit_read_slots,
            explicit_write_slots=self.explicit_write_slots | other.explicit_write_slots,
            implicit_read_slots=self.implicit_read_slots | other.implicit_read_slots,
            implicit_write_slots=self.implicit_write_slots | other.implicit_write_slots,
            is_structured_read_only=self.is_structured_read_only and other.is_structured_read_only,
            summarized_step_count=self.summarized_step_count + other.summarized_step_count,
            summarized_content_tokens=(
                self.summarized_content_tokens + other.summarized_content_tokens
            ),
            raw_content_tokens=self.raw_content_tokens + other.raw_content_tokens,
            intent_vectors=merged_vectors,
        )


@dataclass(frozen=True)
class ArrivalCheckOutcome:
    """Result and exact cost accounting of one D_arr(x_i, u) evaluation."""

    decision: ArrivalDecision
    used_tier2: bool
    latency_seconds: float
    compute_cost_units: float
    cost_usd: float
    ground_truth_should_coalesce: bool


@dataclass(frozen=True)
class CommitValidationOutcome:
    """Result and exact cost accounting of one D_val(Delta, u) evaluation."""

    decision: CommitDecision
    used_tier2: bool
    latency_seconds: float
    compute_cost_units: float
    cost_usd: float
    ground_truth_conflicted: bool


def theoretical_gaussian_roc_error_rates(
    discriminability_d_prime: float,
    commutativity_threshold: float,
    negative_latent_mu: float = 0.0,
) -> tuple[float, float]:
    """Compute analytic `(false_negative_rate, false_positive_rate)` for geometry-driven ROC.

    At `negative_latent_mu = 0.0` (non-conflicting neighbors sitting right on the hard-negative
    semantic boundary `cos == semantic_boundary_cosine`), `z_neg ~ N(0, 1)` and `z_pos ~ N(d', 1)`.
    For orthogonal cross-domain pairs (`cos == 0`), `negative_latent_mu = -semantic_boundary_cosine`.
    """
    threshold_odds = commutativity_threshold / max(1e-12, 1.0 - commutativity_threshold)
    decision_z = (
        math.log(max(1e-15, threshold_odds))
        + 0.5 * discriminability_d_prime * discriminability_d_prime
    ) / discriminability_d_prime

    false_negative_rate = float(norm.cdf(decision_z - discriminability_d_prime))
    false_positive_rate = float(
        1.0 - norm.cdf(decision_z - discriminability_d_prime * negative_latent_mu)
    )
    return false_negative_rate, false_positive_rate


def _max_pairwise_cosine(
    vectors_a: tuple[tuple[float, ...], ...],
    vectors_b: tuple[tuple[float, ...], ...],
    default_cosine: float,
) -> float:
    """Compute maximum pairwise cosine similarity between two sets of unit semantic vectors."""
    if not vectors_a or not vectors_b:
        return default_cosine
    mat_a = np.asarray(vectors_a, dtype=np.float64)
    mat_b = np.asarray(vectors_b, dtype=np.float64)
    return float(np.clip(np.max(mat_a @ mat_b.T), -1.0, 1.0))


class TwoTierValidator:
    """Executes Tier 1 structural filtering and geometry-driven Tier 2 semantic judging."""

    def __init__(
        self,
        validator_config: ValidatorPredicateConfig,
        contention_config: StateContentionConfig,
        pricing_config: PrefixCachePricingConfig,
        rng: np.random.Generator,
    ) -> None:
        self._config = validator_config
        self._contention = contention_config
        self._pricing = pricing_config
        self._rng = rng

    def _usd_to_token_units(self, cost_usd: float) -> float:
        return cost_usd * 1_000_000.0 / self._pricing.usd_per_million_uncached_input_tokens

    def classify_arrival(
        self,
        incoming_arrival: TaskArrival,
        active_batch_arrival_ids: frozenset[int],
        active_footprint: CompactFootprint,
        enable_tier1_filter: bool,
        persistent_history_tokens: int = 0,
    ) -> ArrivalCheckOutcome:
        """Evaluate arrival classifier D_arr(x_i, u) -> {COMMUTE, COALESCE}."""
        ground_truth_should_coalesce = (
            incoming_arrival.revision_target_arrival_id is not None
            and incoming_arrival.revision_target_arrival_id in active_batch_arrival_ids
        )

        if enable_tier1_filter and not self._contention.free_text_arrivals_hide_resource_keys:
            arrival_explicit_writes = frozenset().union(
                *(step.explicit_write_slots for step in incoming_arrival.steps)
            )
            arrival_explicit_reads = frozenset().union(
                *(step.explicit_read_slots for step in incoming_arrival.steps)
            )
            explicit_overlap = bool(
                (
                    arrival_explicit_writes
                    & (active_footprint.explicit_read_slots | active_footprint.explicit_write_slots)
                )
                or (arrival_explicit_reads & active_footprint.explicit_write_slots)
            )
            if explicit_overlap:
                return ArrivalCheckOutcome(
                    decision=ArrivalDecision.COALESCE,
                    used_tier2=False,
                    latency_seconds=self._config.tier1_latency_seconds,
                    compute_cost_units=0.0,
                    cost_usd=0.0,
                    ground_truth_should_coalesce=ground_truth_should_coalesce,
                )

        arrival_vecs = (
            (incoming_arrival.semantic_vector,) if incoming_arrival.semantic_vector else ()
        )
        max_cosine = _max_pairwise_cosine(
            vectors_a=arrival_vecs,
            vectors_b=active_footprint.intent_vectors,
            default_cosine=self._config.semantic_boundary_cosine,
        )
        predicted_conflict = self._invoke_tier2_classifier(
            ground_truth_positive=ground_truth_should_coalesce,
            max_semantic_cosine=max_cosine,
            is_arrival_check=True,
        )
        latency = max(0.0, self._config.tier2_latency_seconds.sample_float(self._rng))
        if self._config.use_compact_footprint:
            content_tokens = (
                incoming_arrival.arrival_input_tokens + active_footprint.summarized_content_tokens
            )
        else:
            cached_hist = int(
                round(self._config.full_history_judge_cache_discount * persistent_history_tokens)
            )
            content_tokens = (
                cached_hist
                + incoming_arrival.arrival_input_tokens
                + active_footprint.raw_content_tokens
            )
        cost_usd = self._config.estimate_tier2_call_usd(content_footprint_tokens=content_tokens)
        return ArrivalCheckOutcome(
            decision=ArrivalDecision.COALESCE if predicted_conflict else ArrivalDecision.COMMUTE,
            used_tier2=True,
            latency_seconds=latency,
            compute_cost_units=self._usd_to_token_units(cost_usd),
            cost_usd=cost_usd,
            ground_truth_should_coalesce=ground_truth_should_coalesce,
        )

    def validate_against_committed_suffix(
        self,
        suffix_footprint: CompactFootprint,
        trajectory_footprint: CompactFootprint,
        enable_tier1_filter: bool,
        full_ground_truth_trajectory_footprint: CompactFootprint | None = None,
        persistent_history_tokens: int = 0,
    ) -> CommitValidationOutcome:
        """Evaluate validation predicate D_val(Delta_{v_u:v}, u) -> {COMMUTE, CONFLICT}."""
        gt_traj = (
            trajectory_footprint
            if full_ground_truth_trajectory_footprint is None
            else full_ground_truth_trajectory_footprint
        )
        ground_truth_conflicted = bool(
            suffix_footprint.all_write_slots & (gt_traj.all_read_slots | gt_traj.all_write_slots)
        )

        if enable_tier1_filter:
            explicit_overlap = bool(
                suffix_footprint.explicit_write_slots
                & (
                    trajectory_footprint.explicit_read_slots
                    | trajectory_footprint.explicit_write_slots
                )
            )
            if explicit_overlap:
                return CommitValidationOutcome(
                    decision=CommitDecision.CONFLICT,
                    used_tier2=False,
                    latency_seconds=self._config.tier1_latency_seconds,
                    compute_cost_units=0.0,
                    cost_usd=0.0,
                    ground_truth_conflicted=ground_truth_conflicted,
                )

            if suffix_footprint.is_structured_read_only:
                return CommitValidationOutcome(
                    decision=CommitDecision.COMMUTE,
                    used_tier2=False,
                    latency_seconds=self._config.tier1_latency_seconds,
                    compute_cost_units=0.0,
                    cost_usd=0.0,
                    ground_truth_conflicted=ground_truth_conflicted,
                )

        max_cosine = _max_pairwise_cosine(
            vectors_a=suffix_footprint.intent_vectors,
            vectors_b=trajectory_footprint.intent_vectors,
            default_cosine=self._config.semantic_boundary_cosine,
        )
        predicted_conflict = self._invoke_tier2_classifier(
            ground_truth_positive=ground_truth_conflicted,
            max_semantic_cosine=max_cosine,
            is_arrival_check=False,
        )
        latency = max(0.0, self._config.tier2_latency_seconds.sample_float(self._rng))
        if self._config.use_compact_footprint:
            content_tokens = (
                suffix_footprint.summarized_content_tokens
                + trajectory_footprint.summarized_content_tokens
            )
        else:
            cached_hist = int(
                round(self._config.full_history_judge_cache_discount * persistent_history_tokens)
            )
            content_tokens = (
                cached_hist
                + suffix_footprint.raw_content_tokens
                + trajectory_footprint.raw_content_tokens
            )
        cost_usd = self._config.estimate_tier2_call_usd(content_footprint_tokens=content_tokens)
        return CommitValidationOutcome(
            decision=CommitDecision.CONFLICT if predicted_conflict else CommitDecision.COMMUTE,
            used_tier2=True,
            latency_seconds=latency,
            compute_cost_units=self._usd_to_token_units(cost_usd),
            cost_usd=cost_usd,
            ground_truth_conflicted=ground_truth_conflicted,
        )

    def _invoke_tier2_classifier(
        self,
        ground_truth_positive: bool,
        max_semantic_cosine: float,
        is_arrival_check: bool,
    ) -> bool:
        """Return True for CONFLICT/COALESCE, False for COMMUTE from S^(d-1) geometry + noise."""
        if self._config.perfect_oracle_mode:
            return ground_truth_positive

        d_prime = self._config.discriminability_d_prime
        latent_mu = (
            1.0
            if ground_truth_positive
            else (max_semantic_cosine - self._config.semantic_boundary_cosine)
        )
        score_z = float(self._rng.normal(loc=d_prime * latent_mu, scale=1.0))
        log_posterior_odds = d_prime * score_z - 0.5 * d_prime * d_prime

        if log_posterior_odds >= 0.0:
            posterior_conflict = 1.0 / (1.0 + math.exp(-log_posterior_odds))
        else:
            exp_term = math.exp(log_posterior_odds)
            posterior_conflict = exp_term / (1.0 + exp_term)

        active_theta = (
            self._config.arrival_commutativity_threshold
            if is_arrival_check and self._config.arrival_commutativity_threshold is not None
            else self._config.commutativity_threshold
        )
        return posterior_conflict > active_theta
