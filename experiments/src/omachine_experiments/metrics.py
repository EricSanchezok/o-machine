"""Unified physical-unit & dimensionless metrics structures and multi-trial aggregation.

Reports both the mathematical ratios in Section 2.3 (Equations 2-3: rho, eps_incons, |A_leak|,
eta) AND immediately intuitive physical units:
  - Extra waiting / blocking delay in seconds (actual completion - standalone duration)
  - Interactive request response time in seconds (naturally lightweight turns with M <= 1 tool call)
  - Total, ideal, wasted, and validator API costs in US Dollars ($)
  - Organically evolved resource universe count |S(T)| and empirical pairwise state conflict (%)
"""

from __future__ import annotations

import math
from dataclasses import asdict, dataclass
from typing import Any

import numpy as np


@dataclass(frozen=True)
class EpisodeMetrics:
    """Exact outcome metrics recorded for one completed execution episode."""

    strategy_label: str
    trial_index: int
    episode_seed: int

    # --- Four Core Section 2.3 Paper Metrics ---
    mean_latency_amplification: float
    serializability_violation_rate: float
    leaked_effect_count: int
    compute_cost_amplification: float

    # --- Human-Intuitive Physical Clock-Time Metrics (seconds) ---
    mean_response_seconds: float
    mean_extra_wait_seconds: float
    p95_extra_wait_seconds: float
    interactive_response_seconds: float

    # --- Human-Intuitive Physical API Billing Metrics (US Dollars $) ---
    total_cost_usd: float
    ideal_cost_usd: float
    wasted_cost_usd: float
    validator_cost_usd: float

    # --- Detailed Diagnostic Counters ---
    empirical_pairwise_conflict_rate: float
    initial_resource_count: int
    evolved_resource_count: int
    total_arrivals: int
    total_commits: int
    inconsistent_commit_count: int
    total_released_effect_count: int
    unretracted_superseded_effect_count: int

    total_compute_cost: float
    ideal_compute_cost: float
    validator_compute_cost: float
    prefix_cache_hit_ratio: float

    rebranch_count: int
    coalesced_arrival_count: int
    arrival_check_call_count: int
    commit_validation_call_count: int
    tier1_resolved_check_count: int
    tier2_invoked_check_count: int

    p95_latency_amplification: float
    max_concurrent_active_trajectories: int
    makespan_seconds: float

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True)
class MetricSummary:
    """Descriptive statistics computed across Monte Carlo trials."""

    mean: float
    std: float
    median: float
    p95: float
    ci95_half_width: float

    def to_dict(self) -> dict[str, float]:
        return asdict(self)


def summarize_scalar_values(values: list[float]) -> MetricSummary:
    """Compute mean, std, median, p95, and normal-approx 95% confidence interval half-width."""
    if not values:
        return MetricSummary(mean=0.0, std=0.0, median=0.0, p95=0.0, ci95_half_width=0.0)
    array = np.asarray(values, dtype=np.float64)
    count = len(array)
    mean = float(np.mean(array))
    std = float(np.std(array, ddof=1)) if count > 1 else 0.0
    median = float(np.median(array))
    p95 = float(np.percentile(array, 95))
    ci95_half_width = 1.96 * std / math.sqrt(count) if count > 1 else 0.0
    return MetricSummary(
        mean=mean,
        std=std,
        median=median,
        p95=p95,
        ci95_half_width=ci95_half_width,
    )


@dataclass(frozen=True)
class AggregatedStrategyReport:
    """Aggregated summary for one strategy at one sweep parameter value across all trials."""

    experiment_name: str
    strategy_label: str
    sweep_parameter_path: str | None
    sweep_parameter_value: Any
    trial_count: int

    mean_latency_amplification: MetricSummary
    serializability_violation_rate: MetricSummary
    leaked_effect_count: MetricSummary
    compute_cost_amplification: MetricSummary

    mean_response_seconds: MetricSummary
    mean_extra_wait_seconds: MetricSummary
    p95_extra_wait_seconds: MetricSummary
    interactive_response_seconds: MetricSummary

    total_cost_usd: MetricSummary
    ideal_cost_usd: MetricSummary
    wasted_cost_usd: MetricSummary
    validator_cost_usd: MetricSummary
    empirical_pairwise_conflict_rate: MetricSummary
    evolved_resource_count: MetricSummary

    rebranch_count: MetricSummary
    coalesced_arrival_count: MetricSummary
    commit_validation_call_count: MetricSummary
    tier1_filter_hit_ratio: MetricSummary
    prefix_cache_hit_ratio: MetricSummary
    unretracted_superseded_effect_count: MetricSummary
    p95_latency_amplification: MetricSummary

    def to_flat_row(self) -> dict[str, Any]:
        """Flatten into a CSV-friendly row with explicit human-readable column names."""
        return {
            "experiment_name": self.experiment_name,
            "strategy_label": self.strategy_label,
            "sweep_parameter_path": self.sweep_parameter_path or "",
            "sweep_parameter_value": (
                "" if self.sweep_parameter_value is None else self.sweep_parameter_value
            ),
            "trial_count": self.trial_count,
            "mean_extra_wait_seconds_mean": self.mean_extra_wait_seconds.mean,
            "mean_extra_wait_seconds_ci95": self.mean_extra_wait_seconds.ci95_half_width,
            "p95_extra_wait_seconds_mean": self.p95_extra_wait_seconds.mean,
            "p95_extra_wait_seconds_ci95": self.p95_extra_wait_seconds.ci95_half_width,
            "interactive_response_seconds_mean": self.interactive_response_seconds.mean,
            "interactive_response_seconds_ci95": self.interactive_response_seconds.ci95_half_width,
            "mean_response_seconds_mean": self.mean_response_seconds.mean,
            "mean_response_seconds_ci95": self.mean_response_seconds.ci95_half_width,
            "total_cost_usd_mean": self.total_cost_usd.mean,
            "total_cost_usd_ci95": self.total_cost_usd.ci95_half_width,
            "ideal_cost_usd_mean": self.ideal_cost_usd.mean,
            "wasted_cost_usd_mean": self.wasted_cost_usd.mean,
            "wasted_cost_usd_ci95": self.wasted_cost_usd.ci95_half_width,
            "validator_cost_usd_mean": self.validator_cost_usd.mean,
            "empirical_pairwise_conflict_rate_mean": self.empirical_pairwise_conflict_rate.mean,
            "evolved_resource_count_mean": self.evolved_resource_count.mean,
            "mean_latency_amplification_mean": self.mean_latency_amplification.mean,
            "mean_latency_amplification_ci95": self.mean_latency_amplification.ci95_half_width,
            "serializability_violation_rate_mean": self.serializability_violation_rate.mean,
            "serializability_violation_rate_ci95": (
                self.serializability_violation_rate.ci95_half_width
            ),
            "leaked_effect_count_mean": self.leaked_effect_count.mean,
            "leaked_effect_count_ci95": self.leaked_effect_count.ci95_half_width,
            "compute_cost_amplification_mean": self.compute_cost_amplification.mean,
            "compute_cost_amplification_ci95": self.compute_cost_amplification.ci95_half_width,
            "rebranch_count_mean": self.rebranch_count.mean,
            "coalesced_arrival_count_mean": self.coalesced_arrival_count.mean,
            "commit_validation_call_count_mean": self.commit_validation_call_count.mean,
            "tier1_filter_hit_ratio_mean": self.tier1_filter_hit_ratio.mean,
            "prefix_cache_hit_ratio_mean": self.prefix_cache_hit_ratio.mean,
            "unretracted_superseded_effect_count_mean": (
                self.unretracted_superseded_effect_count.mean
            ),
            "p95_latency_amplification_mean": self.p95_latency_amplification.mean,
        }


def aggregate_episodes(
    experiment_name: str,
    strategy_label: str,
    episodes: list[EpisodeMetrics],
    sweep_parameter_path: str | None = None,
    sweep_parameter_value: Any = None,
) -> AggregatedStrategyReport:
    """Aggregate a list of EpisodeMetrics into a single AggregatedStrategyReport."""
    tier1_ratios: list[float] = []
    for ep in episodes:
        total_checks = ep.tier1_resolved_check_count + ep.tier2_invoked_check_count
        tier1_ratios.append(
            (ep.tier1_resolved_check_count / total_checks) if total_checks > 0 else 0.0
        )

    return AggregatedStrategyReport(
        experiment_name=experiment_name,
        strategy_label=strategy_label,
        sweep_parameter_path=sweep_parameter_path,
        sweep_parameter_value=sweep_parameter_value,
        trial_count=len(episodes),
        mean_latency_amplification=summarize_scalar_values(
            [ep.mean_latency_amplification for ep in episodes]
        ),
        serializability_violation_rate=summarize_scalar_values(
            [ep.serializability_violation_rate for ep in episodes]
        ),
        leaked_effect_count=summarize_scalar_values(
            [float(ep.leaked_effect_count) for ep in episodes]
        ),
        compute_cost_amplification=summarize_scalar_values(
            [ep.compute_cost_amplification for ep in episodes]
        ),
        mean_response_seconds=summarize_scalar_values(
            [ep.mean_response_seconds for ep in episodes]
        ),
        mean_extra_wait_seconds=summarize_scalar_values(
            [ep.mean_extra_wait_seconds for ep in episodes]
        ),
        p95_extra_wait_seconds=summarize_scalar_values(
            [ep.p95_extra_wait_seconds for ep in episodes]
        ),
        interactive_response_seconds=summarize_scalar_values(
            [ep.interactive_response_seconds for ep in episodes]
        ),
        total_cost_usd=summarize_scalar_values([ep.total_cost_usd for ep in episodes]),
        ideal_cost_usd=summarize_scalar_values([ep.ideal_cost_usd for ep in episodes]),
        wasted_cost_usd=summarize_scalar_values([ep.wasted_cost_usd for ep in episodes]),
        validator_cost_usd=summarize_scalar_values([ep.validator_cost_usd for ep in episodes]),
        empirical_pairwise_conflict_rate=summarize_scalar_values(
            [ep.empirical_pairwise_conflict_rate for ep in episodes]
        ),
        evolved_resource_count=summarize_scalar_values(
            [float(ep.evolved_resource_count) for ep in episodes]
        ),
        rebranch_count=summarize_scalar_values([float(ep.rebranch_count) for ep in episodes]),
        coalesced_arrival_count=summarize_scalar_values(
            [float(ep.coalesced_arrival_count) for ep in episodes]
        ),
        commit_validation_call_count=summarize_scalar_values(
            [float(ep.commit_validation_call_count) for ep in episodes]
        ),
        tier1_filter_hit_ratio=summarize_scalar_values(tier1_ratios),
        prefix_cache_hit_ratio=summarize_scalar_values(
            [ep.prefix_cache_hit_ratio for ep in episodes]
        ),
        unretracted_superseded_effect_count=summarize_scalar_values(
            [float(ep.unretracted_superseded_effect_count) for ep in episodes]
        ),
        p95_latency_amplification=summarize_scalar_values(
            [ep.p95_latency_amplification for ep in episodes]
        ),
    )


def format_comparison_table(reports: list[AggregatedStrategyReport]) -> str:
    """Format an easy-to-read ASCII summary table in real seconds and US Dollars ($)."""
    header = (
        f"{'Strategy':<26} | {'Sweep':<9} | {'Extra Wait (s)':>16} | "
        f"{'Quick Resp (s)':>15} | {'Session ($)':>13} | {'Viol %':>7} | {'Leaks':>7}"
    )
    divider = "-" * len(header)
    lines = [header, divider]
    for r in reports:
        sweep_val = "-" if r.sweep_parameter_value is None else str(r.sweep_parameter_value)
        lines.append(
            f"{r.strategy_label:<26} | {sweep_val:<9} | "
            f"{r.mean_extra_wait_seconds.mean:8.1f}+/-{r.mean_extra_wait_seconds.ci95_half_width:<5.1f} | "
            f"{r.interactive_response_seconds.mean:7.1f}+/-{r.interactive_response_seconds.ci95_half_width:<5.1f} | "
            f"${r.total_cost_usd.mean:5.2f}+/-{r.total_cost_usd.ci95_half_width:<4.2f} | "
            f"{100.0 * r.serializability_violation_rate.mean:6.2f}% | "
            f"{r.leaked_effect_count.mean:7.2f}"
        )
    return "\n".join(lines)
