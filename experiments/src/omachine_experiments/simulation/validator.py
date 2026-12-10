"""Two-tier commutativity predicates D_arr and D_val with calibrated ROC error models.

Implements the conservative pipeline from Section 3.2:
  - Tier 1 structural filter: zero-model-cost explicit resource-key intersection.
  - Tier 2 semantic judge: incurs configured latency/cost and models errors either
    directly via (false_negative_rate, false_positive_rate) or via a Gaussian
    signal-detection model parameterized by (discriminability_d_prime, commutativity_threshold).
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from enum import StrEnum

import numpy as np
from scipy.stats import norm

from omachine_experiments.config import (
    StateContentionConfig,
    ValidatorErrorMode,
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

    # True iff this suffix executed only structured read-only operations with zero writes.
    is_structured_read_only: bool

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
        )

    def merged_with(self, other: CompactFootprint) -> CompactFootprint:
        return CompactFootprint(
            explicit_read_slots=self.explicit_read_slots | other.explicit_read_slots,
            explicit_write_slots=self.explicit_write_slots | other.explicit_write_slots,
            implicit_read_slots=self.implicit_read_slots | other.implicit_read_slots,
            implicit_write_slots=self.implicit_write_slots | other.implicit_write_slots,
            is_structured_read_only=self.is_structured_read_only and other.is_structured_read_only,
        )


@dataclass(frozen=True)
class ArrivalCheckOutcome:
    """Result and accounting of one D_arr(x_i, u) evaluation."""

    decision: ArrivalDecision
    used_tier2: bool
    latency_seconds: float
    compute_cost: float
    ground_truth_should_coalesce: bool


@dataclass(frozen=True)
class CommitValidationOutcome:
    """Result and accounting of one D_val(Delta, u) evaluation."""

    decision: CommitDecision
    used_tier2: bool
    latency_seconds: float
    compute_cost: float
    ground_truth_conflicted: bool


def theoretical_gaussian_roc_error_rates(
    discriminability_d_prime: float,
    commutativity_threshold: float,
    prior_conflict_probability: float = 0.5,
) -> tuple[float, float]:
    """Compute analytic (false_negative_rate, false_positive_rate) for the Gaussian ROC judge.

    Under the signal-detection model:
      - Commuting pair score:  z ~ N(0, 1)
      - Conflicting pair score: z ~ N(d', 1)
      - Judge returns COMMUTE iff P(conflict | z) <= theta.
    """
    prior_odds = prior_conflict_probability / max(1e-12, 1.0 - prior_conflict_probability)
    threshold_odds = commutativity_threshold / max(1e-12, 1.0 - commutativity_threshold)
    decision_z = (
        math.log(max(1e-15, threshold_odds / max(1e-15, prior_odds)))
        + 0.5 * discriminability_d_prime * discriminability_d_prime
    ) / discriminability_d_prime

    # False negative: true conflict (z ~ N(d', 1)) scores <= decision_z => returns COMMUTE.
    false_negative_rate = float(norm.cdf(decision_z - discriminability_d_prime))
    # False positive: commuting pair (z ~ N(0, 1)) scores > decision_z => returns CONFLICT.
    false_positive_rate = float(1.0 - norm.cdf(decision_z))
    return false_negative_rate, false_positive_rate


class TwoTierValidator:
    """Executes Tier 1 structural filtering and Tier 2 parameterized semantic judging."""

    def __init__(
        self,
        validator_config: ValidatorPredicateConfig,
        contention_config: StateContentionConfig,
        rng: np.random.Generator,
    ) -> None:
        self._config = validator_config
        self._contention = contention_config
        self._rng = rng

    def classify_arrival(
        self,
        incoming_arrival: TaskArrival,
        active_batch_arrival_ids: frozenset[int],
        active_footprint: CompactFootprint,
        enable_tier1_filter: bool,
    ) -> ArrivalCheckOutcome:
        """Evaluate arrival classifier D_arr(x_i, u) -> {COMMUTE, COALESCE}."""
        # Ground truth: an arrival should coalesce into u when it revises/cancels an arrival in X_u.
        ground_truth_should_coalesce = (
            incoming_arrival.revision_target_arrival_id is not None
            and incoming_arrival.revision_target_arrival_id in active_batch_arrival_ids
        )

        # Tier 1 structural filter can only act on arrival checks if arrivals expose resource keys.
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
                    compute_cost=self._config.tier1_cost_tokens,
                    ground_truth_should_coalesce=ground_truth_should_coalesce,
                )

        # Unresolved free-text arrival passes to Tier 2 semantic judge.
        predicted_conflict = self._invoke_tier2_classifier(
            ground_truth_positive=ground_truth_should_coalesce,
            is_arrival_check=True,
        )
        latency = max(0.0, self._config.tier2_latency_seconds.sample_float(self._rng))
        return ArrivalCheckOutcome(
            decision=ArrivalDecision.COALESCE if predicted_conflict else ArrivalDecision.COMMUTE,
            used_tier2=True,
            latency_seconds=latency,
            compute_cost=self._config.tier2_cost_tokens,
            ground_truth_should_coalesce=ground_truth_should_coalesce,
        )

    def validate_against_committed_suffix(
        self,
        suffix_footprint: CompactFootprint,
        trajectory_footprint: CompactFootprint,
        enable_tier1_filter: bool,
        full_ground_truth_trajectory_footprint: CompactFootprint | None = None,
    ) -> CommitValidationOutcome:
        """Evaluate validation predicate D_val(Delta_{v_u:v}, u) -> {COMMUTE, CONFLICT}.

        `trajectory_footprint` contains only resource keys executed so far (inspected by Tier 1),
        whereas `full_ground_truth_trajectory_footprint` reflects the complete trajectory intent
        X_u (Definition 1) evaluated by Tier 2 when invoked at an early immediate barrier.
        """
        gt_traj = (
            trajectory_footprint
            if full_ground_truth_trajectory_footprint is None
            else full_ground_truth_trajectory_footprint
        )
        # Ground-truth Definition 1 conflict: any write in Delta overlaps any read or write of u.
        ground_truth_conflicted = bool(
            suffix_footprint.all_write_slots & (gt_traj.all_read_slots | gt_traj.all_write_slots)
        )

        # Tier 1 structural filter (zero model cost when explicit keys settle the check).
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
                    compute_cost=self._config.tier1_cost_tokens,
                    ground_truth_conflicted=ground_truth_conflicted,
                )

            if suffix_footprint.is_structured_read_only:
                return CommitValidationOutcome(
                    decision=CommitDecision.COMMUTE,
                    used_tier2=False,
                    latency_seconds=self._config.tier1_latency_seconds,
                    compute_cost=self._config.tier1_cost_tokens,
                    ground_truth_conflicted=ground_truth_conflicted,
                )

        # Tier 2 semantic judge evaluates unresolved pairs (disjoint explicit keys or implicit writes).
        predicted_conflict = self._invoke_tier2_classifier(
            ground_truth_positive=ground_truth_conflicted,
            is_arrival_check=False,
        )
        latency = max(0.0, self._config.tier2_latency_seconds.sample_float(self._rng))
        return CommitValidationOutcome(
            decision=CommitDecision.CONFLICT if predicted_conflict else CommitDecision.COMMUTE,
            used_tier2=True,
            latency_seconds=latency,
            compute_cost=self._config.tier2_cost_tokens,
            ground_truth_conflicted=ground_truth_conflicted,
        )

    def _invoke_tier2_classifier(
        self,
        ground_truth_positive: bool,
        is_arrival_check: bool,
    ) -> bool:
        """Return True for CONFLICT/COALESCE, False for COMMUTE."""
        if self._config.error_mode == ValidatorErrorMode.DIRECT_RATES:
            fn_rate = (
                self._config.arrival_false_negative_rate
                if is_arrival_check and self._config.arrival_false_negative_rate is not None
                else self._config.false_negative_rate
            )
            fp_rate = (
                self._config.arrival_false_positive_rate
                if is_arrival_check and self._config.arrival_false_positive_rate is not None
                else self._config.false_positive_rate
            )
            if ground_truth_positive:
                return float(self._rng.random()) >= fn_rate
            return float(self._rng.random()) < fp_rate

        # GAUSSIAN_ROC signal-detection model.
        d_prime = self._config.discriminability_d_prime
        mean = d_prime if ground_truth_positive else 0.0
        score = float(self._rng.normal(loc=mean, scale=1.0))

        prior = self._config.roc_prior_conflict_probability
        log_prior_odds = math.log(max(1e-12, prior) / max(1e-12, 1.0 - prior))
        log_likelihood_ratio = d_prime * score - 0.5 * d_prime * d_prime
        log_posterior_odds = log_prior_odds + log_likelihood_ratio

        # Numerically stable sigmoid for P(conflict | score).
        if log_posterior_odds >= 0.0:
            posterior_conflict = 1.0 / (1.0 + math.exp(-log_posterior_odds))
        else:
            exp_term = math.exp(log_posterior_odds)
            posterior_conflict = exp_term / (1.0 + exp_term)

        # Fail-closed rule: return COMMUTE (False) only if P(conflict | score) <= active_theta.
        active_theta = (
            self._config.arrival_commutativity_threshold
            if is_arrival_check and self._config.arrival_commutativity_threshold is not None
            else self._config.commutativity_threshold
        )
        return posterior_conflict > active_theta
