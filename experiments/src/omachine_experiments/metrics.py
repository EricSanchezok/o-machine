"""Unified metrics structures and multi-trial statistical aggregation.

Shared across both the discrete-event simulator (Track 1) and future real-world
agent benchmark runs (Track 2) so plotting and LaTeX table generation consume one schema.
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

    # --- Four Core Paper Metrics (Equations 2 and 3 in Section 2.3) ---
    # Mean normalized effective completion latency across all N arrivals: rho(R).
    mean_latency_amplification: float

    # Fraction of commits violating semantic serializability: eps_incons(R).
    serializability_violation_rate: float

    # Number of released external effects not belonging to any committed batch: |A_leak(R)|.
    leaked_effect_count: int

    # Ratio of total compute cost (including retries and checks) to ideal cost: eta(R).
    compute_cost_amplification: float

    # --- Detailed Diagnostic Counters ---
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

    # Key supporting diagnostics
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
    """Aggregate a batch of Monte Carlo EpisodeMetrics into one report."""
    tier1_ratios: list[float] = []
    for episode in episodes:
        total_checks = episode.tier1_resolved_check_count + episode.tier2_invoked_check_count
        tier1_ratios.append(
            episode.tier1_resolved_check_count / total_checks if total_checks > 0 else 0.0
        )

    return AggregatedStrategyReport(
        experiment_name=experiment_name,
        strategy_label=strategy_label,
        sweep_parameter_path=sweep_parameter_path,
        sweep_parameter_value=sweep_parameter_value,
        trial_count=len(episodes),
        mean_latency_amplification=summarize_scalar_values(
            [e.mean_latency_amplification for e in episodes]
        ),
        serializability_violation_rate=summarize_scalar_values(
            [e.serializability_violation_rate for e in episodes]
        ),
        leaked_effect_count=summarize_scalar_values(
            [float(e.leaked_effect_count) for e in episodes]
        ),
        compute_cost_amplification=summarize_scalar_values(
            [e.compute_cost_amplification for e in episodes]
        ),
        rebranch_count=summarize_scalar_values([float(e.rebranch_count) for e in episodes]),
        coalesced_arrival_count=summarize_scalar_values(
            [float(e.coalesced_arrival_count) for e in episodes]
        ),
        commit_validation_call_count=summarize_scalar_values(
            [float(e.commit_validation_call_count) for e in episodes]
        ),
        tier1_filter_hit_ratio=summarize_scalar_values(tier1_ratios),
        prefix_cache_hit_ratio=summarize_scalar_values(
            [e.prefix_cache_hit_ratio for e in episodes]
        ),
        unretracted_superseded_effect_count=summarize_scalar_values(
            [float(e.unretracted_superseded_effect_count) for e in episodes]
        ),
        p95_latency_amplification=summarize_scalar_values(
            [e.p95_latency_amplification for e in episodes]
        ),
    )


def format_comparison_table(reports: list[AggregatedStrategyReport]) -> str:
    """Render a compact, readable console table comparing strategies."""
    header = (
        f"{'Strategy':<28} | {'Sweep':<10} | {'Latency Amp':>13} | "
        f"{'Incons Rate':>11} | {'Leaked Eff':>10} | {'Cost Amp':>11} | {'Rebranch':>8}"
    )
    divider = "-" * len(header)
    lines = [header, divider]
    for report in reports:
        sweep_text = (
            "-" if report.sweep_parameter_value is None else f"{report.sweep_parameter_value}"
        )
        lines.append(
            f"{report.strategy_label:<28} | {sweep_text:<10} | "
            f"{report.mean_latency_amplification.mean:>7.3f}+/-{report.mean_latency_amplification.ci95_half_width:<4.2f} | "
            f"{report.serializability_violation_rate.mean:>10.4f}  | "
            f"{report.leaked_effect_count.mean:>10.3f} | "
            f"{report.compute_cost_amplification.mean:>6.3f}+/-{report.compute_cost_amplification.ci95_half_width:<3.2f} | "
            f"{report.rebranch_count.mean:>8.2f}"
        )
    return "\n".join(lines)
