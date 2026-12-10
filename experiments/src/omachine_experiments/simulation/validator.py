"""Two-tier commutativity predicates D_arr and D_val with dynamic compact footprints & USD cost.

Implements the conservative pipeline from Section 3.2:
  - Tier 1 structural filter: zero-API-cost explicit resource-key intersection.
  - Tier 2 lightweight semantic judge: dynamic compact-footprint token sizing (`base + per_step * steps`),
    1s-10s wall-clock latency, and continuous Gaussian signal-detection parameterized by intuitive
    `target_judge_accuracy` and fail-closed `commutativity_threshold`.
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
        )

    def merged_with(self, other: CompactFootprint) -> CompactFootprint:
        return CompactFootprint(
            explicit_read_slots=self.explicit_read_slots | other.explicit_read_slots,
            explicit_write_slots=self.explicit_write_slots | other.explicit_write_slots,
            implicit_read_slots=self.implicit_read_slots | other.implicit_read_slots,
            implicit_write_slots=self.implicit_write_slots | other.implicit_write_slots,
            is_structured_read_only=self.is_structured_read_only and other.is_structured_read_only,
            summarized_step_count=self.summarized_step_count + other.summarized_step_count,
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
    prior_conflict_probability: float = 0.5,
) -> tuple[float, float]:
    """Compute analytic `(false_negative_rate, false_positive_rate)` for the Gaussian ROC judge."""
    prior_odds = prior_conflict_probability / max(1e-12, 1.0 - prior_conflict_probability)
    threshold_odds = commutativity_threshold / max(1e-12, 1.0 - commutativity_threshold)
    decision_z = (
        math.log(max(1e-15, threshold_odds / max(1e-15, prior_odds)))
        + 0.5 * discriminability_d_prime * discriminability_d_prime
    ) / discriminability_d_prime

    false_negative_rate = float(norm.cdf(decision_z - discriminability_d_prime))
    false_positive_rate = float(1.0 - norm.cdf(decision_z))
    return false_negative_rate, false_positive_rate


class TwoTierValidator:
    """Executes Tier 1 structural filtering and Tier 2 continuous signal-detection judging."""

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

        predicted_conflict = self._invoke_tier2_classifier(
            ground_truth_positive=ground_truth_should_coalesce,
            is_arrival_check=True,
        )
        latency = max(0.0, self._config.tier2_latency_seconds.sample_float(self._rng))
        cost_usd = self._config.estimate_tier2_call_usd(
            summarized_step_count=max(1, active_footprint.summarized_step_count)
        )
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

        predicted_conflict = self._invoke_tier2_classifier(
            ground_truth_positive=ground_truth_conflicted,
            is_arrival_check=False,
        )
        latency = max(0.0, self._config.tier2_latency_seconds.sample_float(self._rng))
        total_steps = (
            suffix_footprint.summarized_step_count + trajectory_footprint.summarized_step_count
        )
        cost_usd = self._config.estimate_tier2_call_usd(summarized_step_count=max(1, total_steps))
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
        is_arrival_check: bool,
    ) -> bool:
        """Return True for CONFLICT/COALESCE, False for COMMUTE."""
        if self._config.perfect_oracle_mode:
            return ground_truth_positive

        d_prime = self._config.discriminability_d_prime
        mean = d_prime if ground_truth_positive else 0.0
        score = float(self._rng.normal(loc=mean, scale=1.0))

        prior = self._config.roc_prior_conflict_probability
        log_prior_odds = math.log(max(1e-12, prior) / max(1e-12, 1.0 - prior))
        log_likelihood_ratio = d_prime * score - 0.5 * d_prime * d_prime
        log_posterior_odds = log_prior_odds + log_likelihood_ratio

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
