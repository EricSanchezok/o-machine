"""Publication-styled physical-unit vector PDF figure generators for Section 5 simulations.

Emits intuitive clock-time (`1s`, `10s`, `1m`, `10m`, `1h`), US Dollar (`$ USD`), and
percentage (`%`) figures sized for single-column 10pt RLC manuscripts (width = 6.0 in):
  - `sim_group1_main.pdf`: 2x2 End-to-End Main Comparison across 2,000 17-D LHS Worlds
  - `sim_group2_scaling.pdf`: 2x2 Core Scaling & Phase-Transition Boundary Laws
  - `sim_group3_robustness.pdf`: 1x2 Fail-Closed Threshold & Judge Accuracy/Latency Tolerance
"""

from __future__ import annotations

import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path
from typing import Any

import matplotlib
import matplotlib.pyplot as plt
import matplotlib.ticker as mticker
import numpy as np

matplotlib.use("Agg")

ORDERED_STRATEGIES: tuple[str, ...] = (
    "intra_session_queueing",
    "preemption",
    "step_boundary_steering",
    "forked_sessions",
    "buffered_strict_occ",
    "staged_commutative",
)

STRATEGY_DISPLAY_NAMES: dict[str, str] = {
    "intra_session_queueing": "Intra-session queueing",
    "preemption": "Preemption",
    "step_boundary_steering": "Step-boundary steering",
    "forked_sessions": "Forked sessions",
    "buffered_strict_occ": "Buffered strict OCC",
    "staged_commutative": "O-Machine",
}

STRATEGY_SHORT_LABELS: dict[str, str] = {
    "intra_session_queueing": "Queue",
    "preemption": "Preempt",
    "step_boundary_steering": "Steer",
    "forked_sessions": "Forked",
    "buffered_strict_occ": "Strict OCC",
    "staged_commutative": "O-Machine",
}

STRATEGY_COLORS: dict[str, str] = {
    "intra_session_queueing": "#52525B",
    "preemption": "#D97706",
    "step_boundary_steering": "#9A3412",
    "forked_sessions": "#DC2626",
    "buffered_strict_occ": "#2563EB",
    "staged_commutative": "#047857",
}

STRATEGY_MARKERS: dict[str, str] = {
    "intra_session_queueing": "s",
    "preemption": "^",
    "step_boundary_steering": "v",
    "forked_sessions": "D",
    "buffered_strict_occ": "o",
    "staged_commutative": "*",
}

UNSAFE_STRATEGIES: frozenset[str] = frozenset(
    {"preemption", "step_boundary_steering", "forked_sessions"}
)

CLOCK_TIME_TICKS: tuple[float, ...] = (1.0, 10.0, 60.0, 600.0, 3600.0, 14400.0)
CLOCK_TIME_LABELS: dict[float, str] = {
    1.0: "1s",
    10.0: "10s",
    60.0: "1m",
    600.0: "10m",
    3600.0: "1h",
    14400.0: "4h",
}


def _configure_publication_style() -> None:
    plt.rcParams.update(
        {
            "font.family": "serif",
            "mathtext.fontset": "cm",
            "font.size": 8.5,
            "axes.titlesize": 8.9,
            "axes.titleweight": "bold",
            "axes.labelsize": 8.3,
            "axes.linewidth": 0.7,
            "legend.fontsize": 7.6,
            "xtick.labelsize": 7.6,
            "ytick.labelsize": 7.6,
            "xtick.major.width": 0.6,
            "ytick.major.width": 0.6,
            "axes.spines.top": False,
            "axes.spines.right": False,
            "axes.grid": True,
            "grid.alpha": 0.22,
            "grid.linewidth": 0.5,
            "grid.linestyle": "--",
            "pdf.fonttype": 42,
            "ps.fonttype": 42,
        }
    )


def _apply_clock_log_axis(ax: plt.Axes, axis: str, low_s: float, high_s: float) -> None:
    """Configure a log-scaled time axis with human-readable ticks (`1s`, `10s`, `1m`, `10m`, `1h`)."""
    visible_ticks = [t for t in CLOCK_TIME_TICKS if low_s * 0.85 <= t <= high_s * 1.15]
    formatter = mticker.FuncFormatter(lambda val, _: CLOCK_TIME_LABELS.get(float(val), f"{val:g}s"))
    if axis == "y":
        ax.set_yscale("log")
        ax.set_ylim(low_s, high_s)
        ax.yaxis.set_major_locator(mticker.FixedLocator(visible_ticks))
        ax.yaxis.set_major_formatter(formatter)
        ax.yaxis.set_minor_locator(mticker.NullLocator())
    else:
        ax.set_xscale("log")
        ax.set_xlim(low_s, high_s)
        ax.xaxis.set_major_locator(mticker.FixedLocator(visible_ticks))
        ax.xaxis.set_major_formatter(formatter)
        ax.xaxis.set_minor_locator(mticker.NullLocator())


def _apply_clock_symlog_y_axis(
    ax: plt.Axes,
    linthresh_s: float,
    linscale: float,
    low_s: float,
    high_s: float,
    ticks_s: tuple[tuple[float, str], ...],
) -> None:
    """Configure a symlog clock Y-axis so near-zero unsafe baselines do not compress 2m-4h curves."""
    ax.set_yscale("symlog", base=10, linthresh=linthresh_s, linscale=linscale)
    ax.set_ylim(low_s, high_s)
    tick_vals = [float(val) for val, _ in ticks_s if low_s <= val <= high_s * 1.05]
    label_map = {float(val): lbl for val, lbl in ticks_s}
    ax.yaxis.set_major_locator(mticker.FixedLocator(tick_vals))
    ax.yaxis.set_major_formatter(
        mticker.FuncFormatter(lambda val, _: label_map.get(float(val), f"{val:g}s"))
    )
    ax.yaxis.set_minor_locator(mticker.NullLocator())


def _save_pdf_and_optional_png(
    fig: plt.Figure,
    output_pdf_path: Path,
    also_save_png: bool = True,
) -> Path:
    output_pdf_path.parent.mkdir(parents=True, exist_ok=True)
    fig.savefig(output_pdf_path, bbox_inches="tight", pad_inches=0.04)
    if also_save_png:
        png_path = output_pdf_path.with_suffix(".png")
        fig.savefig(png_path, dpi=300, bbox_inches="tight", pad_inches=0.04)
    plt.close(fig)
    return output_pdf_path


def _load_summary_csv(summary_csv_path: Path) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    with summary_csv_path.open("r", encoding="utf-8") as handle:
        for raw_row in csv.DictReader(handle):
            parsed: dict[str, Any] = dict(raw_row)
            for key, value in raw_row.items():
                if key in ("experiment_name", "strategy_label", "sweep_parameter_path"):
                    continue
                if value == "":
                    parsed[key] = None
                else:
                    try:
                        parsed[key] = float(value)
                    except ValueError:
                        parsed[key] = value
            rows.append(parsed)
    return rows


def _load_episodes_by_strategy(episodes_jsonl_path: Path) -> dict[str, list[dict[str, Any]]]:
    by_strategy: dict[str, list[dict[str, Any]]] = defaultdict(list)
    with episodes_jsonl_path.open("r", encoding="utf-8") as handle:
        for line in handle:
            if not line.strip():
                continue
            record = json.loads(line)
            by_strategy[str(record["strategy_label"])].append(record)
    return by_strategy


def plot_group1_main_comparison(
    canonical_dir: Path,
    ensemble_dir: Path,
    output_pdf_path: Path,
) -> Path:
    """Render Figure 2: 4-panel physical-unit End-to-End Main Comparison (width = 6.0 in)."""
    _configure_publication_style()
    canonical_rows = {
        str(r["strategy_label"]): r for r in _load_summary_csv(canonical_dir / "summary.csv")
    }
    ensemble_rows = {
        str(r["strategy_label"]): r for r in _load_summary_csv(ensemble_dir / "summary.csv")
    }
    ensemble_episodes = _load_episodes_by_strategy(ensemble_dir / "episodes.jsonl")

    fig, axes = plt.subplots(2, 2, figsize=(6.0, 4.75))
    fig.subplots_adjust(hspace=0.58, wspace=0.34, top=0.84, bottom=0.13, left=0.10, right=0.95)
    ax_pareto, ax_ecdf = axes[0, 0], axes[0, 1]
    ax_incons, ax_leak = axes[1, 0], axes[1, 1]

    ensemble_count = int(
        next(iter(ensemble_rows.values()))["trial_count"] if ensemble_rows else 2000
    )
    worlds_tag = f"{ensemble_count:,} Worlds"
    worlds_legend_tag = f"{ensemble_count:,} LHS worlds"

    # ------------------------------------------------------------------------
    # Panel (a): Quick-Request Response Time (s/min) vs. Session API Cost ($ USD)
    # ------------------------------------------------------------------------
    costs = [float(ensemble_rows[k]["total_cost_usd_mean"]) for k in ORDERED_STRATEGIES]
    resps = [
        float(ensemble_rows[k]["interactive_response_seconds_mean"]) for k in ORDERED_STRATEGIES
    ]
    ours_cost = float(ensemble_rows["staged_commutative"]["total_cost_usd_mean"])
    ours_resp = float(ensemble_rows["staged_commutative"]["interactive_response_seconds_mean"])

    min_c, max_c = min(costs) * 0.84, max(costs) * 1.15
    low_y, high_y = min(48.0, max(1.0, min(resps) * 0.45)), max(14400.0, max(resps) * 1.75)
    ax_pareto.fill_between(
        [ours_cost * 0.89, ours_cost * 1.10],
        ours_resp * 0.45,
        ours_resp * 1.55,
        color="#ECFDF5",
        alpha=0.95,
        zorder=0,
    )

    for key in ORDERED_STRATEGIES:
        row = ensemble_rows[key]
        cost_m = float(row["total_cost_usd_mean"])
        resp_m = float(row["interactive_response_seconds_mean"])
        color = STRATEGY_COLORS[key]
        marker = STRATEGY_MARKERS[key]
        is_ours = key == "staged_commutative"
        is_unsafe = key in UNSAFE_STRATEGIES

        ax_pareto.scatter(
            [cost_m],
            [resp_m],
            s=135 if is_ours else 52,
            marker=marker,
            facecolor="white" if is_unsafe else color,
            edgecolor=color,
            linewidths=1.6 if is_unsafe else (1.1 if is_ours else 0.9),
            label=STRATEGY_DISPLAY_NAMES[key],
            zorder=6 if is_ours else 5,
        )

    short_tags: dict[str, str] = {
        "intra_session_queueing": "Queue",
        "step_boundary_steering": "Steer (unsafe)",
        "preemption": "Preempt (leaks)",
        "buffered_strict_occ": "Strict OCC",
        "forked_sessions": "Forked (unsafe)",
        "staged_commutative": "O-Machine",
    }
    # Place non-overlapping callouts in dedicated horizontal/vertical lanes
    for key in ORDERED_STRATEGIES:
        row = ensemble_rows[key]
        cx = float(row["total_cost_usd_mean"])
        cy = float(row["interactive_response_seconds_mean"])
        if key == "step_boundary_steering":
            dx, dy, ha = (8, -2, "left")
        elif key == "intra_session_queueing":
            dx, dy, ha = (-8, -3, "right")
        elif key == "preemption":
            dx, dy, ha = (8, 1, "left")
        elif key == "buffered_strict_occ":
            dx, dy, ha = (8, 0, "left")
        elif key == "staged_commutative":
            dx, dy, ha = (0, -14, "center")
        else:  # forked_sessions
            dx, dy, ha = (8, -2, "left")
        ax_pareto.annotate(
            short_tags[key],
            xy=(cx, cy),
            xytext=(dx, dy),
            textcoords="offset points",
            ha=ha,
            fontsize=6.8,
            fontweight="bold" if key == "staged_commutative" else "normal",
            color=STRATEGY_COLORS[key],
        )

    ax_pareto.set_xlim(min_c, max_c)
    _apply_clock_log_axis(ax_pareto, "y", low_y, high_y)
    ax_pareto.xaxis.set_major_formatter(mticker.FuncFormatter(lambda v, _: f"${v:g}"))
    ax_pareto.set_xlabel(r"Session API cost (USD, $\downarrow$)")
    ax_pareto.set_ylabel(r"Quick-request latency ($\downarrow$)")
    ax_pareto.set_title("(a) Latency vs. Cost Frontier")

    # ------------------------------------------------------------------------
    # Panel (b): Extra Waiting Delay ECDF in Clock Units (1s .. 1h)
    # ------------------------------------------------------------------------
    ax_ecdf.axhline(0.50, color="#9CA3AF", linestyle=":", linewidth=0.7, zorder=1)
    ax_ecdf.axhline(0.90, color="#9CA3AF", linestyle=":", linewidth=0.7, zorder=1)
    ax_ecdf.text(
        1.01, 0.50, "P50", transform=ax_ecdf.transAxes, fontsize=6.3, color="#6B7280", va="center"
    )
    ax_ecdf.text(
        1.01, 0.90, "P90", transform=ax_ecdf.transAxes, fontsize=6.3, color="#6B7280", va="center"
    )

    max_wait_seen = 3600.0
    for key in ORDERED_STRATEGIES:
        eps = ensemble_episodes.get(key, [])
        if not eps:
            continue
        vals = np.sort(
            np.maximum(
                0.6,
                np.asarray([float(e["mean_extra_wait_seconds"]) for e in eps], dtype=np.float64),
            )
        )
        max_wait_seen = max(max_wait_seen, float(np.percentile(vals, 98)))
        ys = np.arange(1, len(vals) + 1, dtype=np.float64) / len(vals)
        is_ours = key == "staged_commutative"
        is_unsafe = key in UNSAFE_STRATEGIES
        ax_ecdf.step(
            vals,
            ys,
            where="post",
            color=STRATEGY_COLORS[key],
            linewidth=2.1 if is_ours else 1.25,
            linestyle="--" if is_unsafe else "-",
            zorder=6 if is_ours else 4,
        )

    _apply_clock_log_axis(ax_ecdf, "x", 0.55, max(16000.0, max_wait_seen * 1.15))
    ax_ecdf.set_ylim(0.0, 1.03)
    ax_ecdf.set_xlabel(r"Mean extra waiting delay per request ($\downarrow$)")
    ax_ecdf.set_ylabel("Fraction of worlds (ECDF)")
    ax_ecdf.set_title(f"(b) Waiting Delay ECDF ({worlds_tag})")

    # ------------------------------------------------------------------------
    # Panel (c): Semantic Serializability Violation Rate (%)
    # ------------------------------------------------------------------------
    xs = np.arange(len(ORDERED_STRATEGIES), dtype=np.float64)
    width = 0.36

    can_incons = [
        100.0 * float(canonical_rows[k]["serializability_violation_rate_mean"])
        for k in ORDERED_STRATEGIES
    ]
    can_incons_ci = [
        100.0 * float(canonical_rows[k]["serializability_violation_rate_ci95"])
        for k in ORDERED_STRATEGIES
    ]
    ens_incons = [
        100.0 * float(ensemble_rows[k]["serializability_violation_rate_mean"])
        for k in ORDERED_STRATEGIES
    ]
    ens_incons_ci = [
        100.0 * float(ensemble_rows[k]["serializability_violation_rate_ci95"])
        for k in ORDERED_STRATEGIES
    ]

    ax_incons.bar(
        xs - width / 2,
        can_incons,
        width=width,
        yerr=can_incons_ci,
        capsize=1.8,
        color="#334155",
        alpha=0.88,
        error_kw={"elinewidth": 0.8},
        label="Canonical stream",
    )
    ax_incons.bar(
        xs + width / 2,
        ens_incons,
        width=width,
        yerr=ens_incons_ci,
        capsize=1.8,
        color="#93C5FD",
        edgecolor="#1E40AF",
        linewidth=0.7,
        error_kw={"elinewidth": 0.8},
        label=worlds_legend_tag,
    )

    max_incons_top = max(
        c + cc for c, cc in zip(can_incons + ens_incons, can_incons_ci + ens_incons_ci, strict=True)
    )
    ylim_incons = max(52.0, max_incons_top * 1.32)

    for idx, (c_val, c_ci, e_val, e_ci) in enumerate(
        zip(can_incons, can_incons_ci, ens_incons, ens_incons_ci, strict=True)
    ):
        peak = max(c_val, e_val)
        whisker_top = max(c_val + c_ci, e_val + e_ci)
        if peak == 0.0:
            label_txt = "0%"
        elif peak < 1.0:
            label_txt = f"{peak:.2f}%"
        else:
            label_txt = f"{peak:.1f}%"
        ax_incons.text(
            xs[idx],
            whisker_top + ylim_incons * 0.025,
            label_txt,
            ha="center",
            va="bottom",
            fontsize=6.5,
            fontweight="bold" if ORDERED_STRATEGIES[idx] == "staged_commutative" else "normal",
            color="#047857" if ORDERED_STRATEGIES[idx] == "staged_commutative" else "#1F2937",
        )

    ax_incons.set_xticks(xs)
    ax_incons.set_xticklabels(
        [STRATEGY_SHORT_LABELS[k] for k in ORDERED_STRATEGIES],
        rotation=22,
        ha="right",
        fontsize=7.3,
    )
    ax_incons.set_ylim(0.0, ylim_incons)
    ax_incons.set_ylabel(r"Semantic violation rate (%, $\downarrow$)")
    ax_incons.set_title("(c) Semantic Inconsistency Rate")
    ax_incons.legend(
        loc="upper left",
        bbox_to_anchor=(0.0, 1.02),
        fontsize=6.3,
        frameon=False,
        handlelength=1.4,
        handletextpad=0.4,
    )

    # ------------------------------------------------------------------------
    # Panel (d): Uncommitted Leaked External Effects
    # ------------------------------------------------------------------------
    can_leak = [float(canonical_rows[k]["leaked_effect_count_mean"]) for k in ORDERED_STRATEGIES]
    can_leak_ci = [float(canonical_rows[k]["leaked_effect_count_ci95"]) for k in ORDERED_STRATEGIES]
    ens_leak = [float(ensemble_rows[k]["leaked_effect_count_mean"]) for k in ORDERED_STRATEGIES]
    ens_leak_ci = [float(ensemble_rows[k]["leaked_effect_count_ci95"]) for k in ORDERED_STRATEGIES]

    ax_leak.bar(
        xs - width / 2,
        can_leak,
        width=width,
        yerr=can_leak_ci,
        capsize=1.8,
        color="#334155",
        alpha=0.88,
        error_kw={"elinewidth": 0.8},
        label="Canonical stream",
    )
    ax_leak.bar(
        xs + width / 2,
        ens_leak,
        width=width,
        yerr=ens_leak_ci,
        capsize=1.8,
        color="#FCD34D",
        edgecolor="#B45309",
        linewidth=0.7,
        error_kw={"elinewidth": 0.8},
        label=worlds_legend_tag,
    )

    max_leak_top = max(
        1.0,
        max(c + cc for c, cc in zip(can_leak + ens_leak, can_leak_ci + ens_leak_ci, strict=True)),
    )
    ylim_leak = max_leak_top * 1.32

    for idx, (c_val, c_ci, e_val, e_ci) in enumerate(
        zip(can_leak, can_leak_ci, ens_leak, ens_leak_ci, strict=True)
    ):
        peak = max(c_val, e_val)
        whisker_top = max(c_val + c_ci, e_val + e_ci)
        label_txt = "0" if peak < 0.01 else f"{peak:.1f}"
        ax_leak.text(
            xs[idx],
            whisker_top + ylim_leak * 0.025,
            label_txt,
            ha="center",
            va="bottom",
            fontsize=6.5,
            fontweight="bold" if ORDERED_STRATEGIES[idx] == "staged_commutative" else "normal",
            color="#047857" if ORDERED_STRATEGIES[idx] == "staged_commutative" else "#1F2937",
        )

    ax_leak.set_xticks(xs)
    ax_leak.set_xticklabels(
        [STRATEGY_SHORT_LABELS[k] for k in ORDERED_STRATEGIES],
        rotation=22,
        ha="right",
        fontsize=7.3,
    )
    ax_leak.set_ylim(0.0, ylim_leak)
    ax_leak.set_ylabel(r"Leaked external actions ($\downarrow$)")
    ax_leak.set_title("(d) Uncommitted Action Leakage")
    ax_leak.legend(loc="upper right", fontsize=6.4, frameon=False)

    handles, labels = ax_pareto.get_legend_handles_labels()
    fig.legend(
        handles,
        labels,
        loc="upper center",
        bbox_to_anchor=(0.52, 0.99),
        ncol=3,
        frameon=False,
        columnspacing=1.2,
        handletextpad=0.4,
    )

    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def plot_group2_scaling_laws(
    results_dir: Path,
    output_pdf_path: Path,
) -> Path:
    """Render Figure 3: 2x2 Core Physical Scaling & Phase-Transition Boundary Laws (width = 6.0 in)."""
    _configure_publication_style()
    fig, axes = plt.subplots(2, 2, figsize=(6.0, 4.75))
    fig.subplots_adjust(hspace=0.56, wspace=0.31, top=0.84, bottom=0.12, left=0.10, right=0.97)

    panel_configs = [
        (
            axes[0, 0],
            "arrival_load_sweep",
            lambda r: 3600.0 / float(r["sweep_parameter_value"]),
            "Incoming event rate (messages / hour)",
            "interactive_response_seconds",
            r"Quick-request latency ($\downarrow$)",
            "(a) Arrival Traffic Load Scaling",
            (
                120.0,
                0.20,
                ((0.0, "0s"), (120.0, "2m"), (300.0, "5m"), (900.0, "15m"), (3600.0, "1h")),
            ),
        ),
        (
            axes[0, 1],
            "deep_thinking_tail_sweep",
            lambda r: float(r["sweep_parameter_value"]),
            "Step reasoning median (s, 600s tail)",
            "interactive_response_seconds",
            r"Quick-request latency ($\downarrow$)",
            "(b) Deep-Thinking Horizon Scaling",
            (
                180.0,
                0.24,
                ((0.0, "0s"), (180.0, "3m"), (900.0, "15m"), (3600.0, "1h"), (14400.0, "4h")),
            ),
        ),
        (
            axes[1, 0],
            "resource_contention_sweep",
            lambda r: 100.0 * float(r["empirical_pairwise_conflict_rate_mean"]),
            "Empirical pairwise state conflict (%)",
            "mean_extra_wait_seconds",
            r"Extra waiting delay ($\downarrow$)",
            "(c) State Conflict Phase Transition",
            (
                300.0,
                0.14,
                (
                    (0.0, "0s"),
                    (300.0, "5m"),
                    (600.0, "10m"),
                    (1200.0, "20m"),
                    (2400.0, "40m"),
                    (3600.0, "1h"),
                ),
            ),
        ),
        (
            axes[1, 1],
            "immediate_barrier_sweep",
            lambda r: 100.0 * float(r["sweep_parameter_value"]),
            "Immediate external write ratio (%)",
            "mean_extra_wait_seconds",
            r"Extra waiting delay ($\downarrow$)",
            "(d) Immediate-Action Barrier Mix",
            (
                300.0,
                0.14,
                (
                    (0.0, "0s"),
                    (300.0, "5m"),
                    (600.0, "10m"),
                    (1200.0, "20m"),
                    (2400.0, "40m"),
                    (3600.0, "1h"),
                ),
            ),
        ),
    ]

    for ax, exp_name, x_fn, x_label, metric_prefix, y_label, title, symlog_spec in panel_configs:
        rows = _load_summary_csv(results_dir / exp_name / "summary.csv")
        grouped: dict[str, list[dict[str, Any]]] = defaultdict(list)
        for row in rows:
            grouped[str(row["strategy_label"])].append(row)

        max_y_seen = 10.0
        sample_xs: list[float] = []

        for key in ORDERED_STRATEGIES:
            if key not in grouped:
                continue
            pts = sorted(grouped[key], key=x_fn)
            xs = np.array([x_fn(p) for p in pts], dtype=np.float64)
            ys = np.maximum(
                0.0,
                np.array([float(p[f"{metric_prefix}_mean"]) for p in pts], dtype=np.float64),
            )
            ci = np.array([float(p[f"{metric_prefix}_ci95"]) for p in pts], dtype=np.float64)
            if not sample_xs:
                sample_xs = list(xs)

            max_y_seen = max(max_y_seen, float(np.max(ys + ci)))

            is_ours = key == "staged_commutative"
            is_unsafe = key in UNSAFE_STRATEGIES
            color = STRATEGY_COLORS[key]
            marker = STRATEGY_MARKERS[key]

            ax.plot(
                xs,
                ys,
                label=STRATEGY_DISPLAY_NAMES[key],
                color=color,
                linestyle="--" if is_unsafe else "-",
                linewidth=2.1 if is_ours else 1.3,
                marker=marker,
                markersize=6.0 if is_ours else 4.0,
                markerfacecolor="white" if is_unsafe else color,
                markeredgecolor=color,
                markeredgewidth=1.25 if is_unsafe else 0.85,
                zorder=6 if is_ours else (4 if not is_unsafe else 3),
            )
            ax.fill_between(
                xs,
                np.maximum(0.0, ys - ci),
                ys + ci,
                color=color,
                alpha=0.14 if is_ours else 0.08,
                zorder=2,
            )

        linthresh_s, linscale, ticks_s = symlog_spec
        _apply_clock_symlog_y_axis(
            ax=ax,
            linthresh_s=linthresh_s,
            linscale=linscale,
            low_s=-linthresh_s * 0.14,
            high_s=max(3900.0, max_y_seen * 1.18),
            ticks_s=ticks_s,
        )

        if exp_name == "arrival_load_sweep":
            ax.set_xscale("log")
            ax.set_xticks(sample_xs)
            ax.xaxis.set_major_formatter(mticker.FuncFormatter(lambda v, _: f"{int(round(v))}"))
            ax.xaxis.set_minor_locator(mticker.NullLocator())
        elif exp_name == "deep_thinking_tail_sweep":
            ax.set_xscale("log")
            ax.set_xticks(sample_xs)
            ax.xaxis.set_major_formatter(mticker.FuncFormatter(lambda v, _: f"{int(round(v))}s"))
            ax.xaxis.set_minor_locator(mticker.NullLocator())

        ax.set_xlabel(x_label)
        ax.set_ylabel(y_label)
        ax.set_title(title)

    handles, labels = axes[0, 0].get_legend_handles_labels()
    fig.legend(
        handles,
        labels,
        loc="upper center",
        bbox_to_anchor=(0.52, 0.99),
        ncol=3,
        frameon=False,
        columnspacing=1.2,
        handletextpad=0.4,
    )
    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def plot_group3_judge_robustness(
    results_dir: Path,
    output_pdf_path: Path,
) -> Path:
    """Render Figure 4: 1x2 Fail-Closed Threshold & Judge Accuracy/Latency Tolerance (width = 6.0 in)."""
    _configure_publication_style()
    fig, axes = plt.subplots(1, 2, figsize=(6.0, 2.65))
    fig.subplots_adjust(wspace=0.60, top=0.85, bottom=0.20, left=0.09, right=0.91)
    ax_theta, ax_acc = axes[0], axes[1]

    min_fmt = mticker.FuncFormatter(lambda v, _: f"{int(round(v))}m")

    # ------------------------------------------------------------------------
    # Panel (a): Commit Threshold theta_val (Decoupled vs Coupled Arrival Gate)
    # ------------------------------------------------------------------------
    theta_rows = sorted(
        _load_summary_csv(results_dir / "threshold_theta_sweep" / "summary.csv"),
        key=lambda r: float(r["sweep_parameter_value"]),
    )
    coupled_path = results_dir / "threshold_theta_coupled_sweep" / "summary.csv"
    coupled_rows = (
        sorted(_load_summary_csv(coupled_path), key=lambda r: float(r["sweep_parameter_value"]))
        if coupled_path.is_file()
        else []
    )

    thetas = np.array([float(r["sweep_parameter_value"]) for r in theta_rows])
    incons_pct = np.array(
        [100.0 * float(r["serializability_violation_rate_mean"]) for r in theta_rows]
    )
    incons_ci = np.array(
        [100.0 * float(r["serializability_violation_rate_ci95"]) for r in theta_rows]
    )
    resp_decoupled_min = (
        np.array([float(r["interactive_response_seconds_mean"]) for r in theta_rows]) / 60.0
    )

    ax_theta_r = ax_theta.twinx()
    ax_theta_r.spines["top"].set_visible(False)
    ax_theta_r.grid(False)

    ax_theta.axvline(0.15, color="#9CA3AF", linestyle=":", linewidth=0.9, zorder=1)
    l1 = ax_theta.plot(
        thetas,
        incons_pct,
        color="#DC2626",
        marker="o",
        markersize=4.0,
        linewidth=1.7,
        label="Violation %",
    )
    ax_theta.fill_between(
        thetas,
        np.maximum(0.0, incons_pct - incons_ci),
        incons_pct + incons_ci,
        color="#DC2626",
        alpha=0.12,
    )

    l2 = ax_theta_r.plot(
        thetas,
        resp_decoupled_min,
        color="#047857",
        marker="*",
        markersize=5.8,
        linewidth=1.9,
        label="Quick latency (decoupled)",
    )
    lines = l1 + l2
    max_resp_m = float(np.max(resp_decoupled_min))
    if coupled_rows:
        c_thetas = np.array([float(r["sweep_parameter_value"]) for r in coupled_rows])
        resp_coupled_min = (
            np.array([float(r["interactive_response_seconds_mean"]) for r in coupled_rows]) / 60.0
        )
        max_resp_m = max(max_resp_m, float(np.max(resp_coupled_min)))
        l3 = ax_theta_r.plot(
            c_thetas,
            resp_coupled_min,
            color="#52525B",
            linestyle="--",
            marker="s",
            markersize=3.6,
            markerfacecolor="white",
            linewidth=1.25,
            label="Quick latency (coupled)",
        )
        lines = lines + l3

    ax_theta.set_xlim(-0.02, 0.94)
    ax_theta.set_ylim(0.0, max(3.2, float(np.max(incons_pct + incons_ci)) * 1.28))
    ax_theta_r.set_ylim(0.0, max_resp_m * 1.28)
    ax_theta_r.yaxis.set_major_formatter(min_fmt)
    ax_theta.set_xlabel(r"Commit fail-closed threshold $\theta_{\mathrm{val}}$")
    ax_theta.set_ylabel("Violation rate (%)", color="#DC2626")
    ax_theta_r.set_ylabel(r"Quick-request latency ($\downarrow$)", color="#047857")
    ax_theta.set_title(r"(a) Fail-Closed Threshold $\theta_{\mathrm{val}}$")
    ax_theta.legend(
        lines,
        [str(ln.get_label()) for ln in lines],
        loc="upper center",
        bbox_to_anchor=(0.54, 0.99),
        fontsize=6.0,
        frameon=False,
        handlelength=1.4,
    )

    # ------------------------------------------------------------------------
    # Panel (b): Lightweight Judge Accuracy (75%-99%) & 10s Latency Tolerance
    # ------------------------------------------------------------------------
    acc_rows = sorted(
        _load_summary_csv(results_dir / "judge_accuracy_sweep" / "summary.csv"),
        key=lambda r: float(r["sweep_parameter_value"]),
    )
    slow_path = results_dir / "judge_accuracy_slow10s_sweep" / "summary.csv"
    slow_rows = (
        sorted(_load_summary_csv(slow_path), key=lambda r: float(r["sweep_parameter_value"]))
        if slow_path.is_file()
        else []
    )

    accs_pct = np.array([100.0 * float(r["sweep_parameter_value"]) for r in acc_rows])
    wait_std_m = np.array([float(r["mean_extra_wait_seconds_mean"]) for r in acc_rows]) / 60.0
    wait_std_ci_m = np.array([float(r["mean_extra_wait_seconds_ci95"]) for r in acc_rows]) / 60.0
    acc_incons = np.array(
        [100.0 * float(r["serializability_violation_rate_mean"]) for r in acc_rows]
    )

    ax_acc_r = ax_acc.twinx()
    ax_acc_r.spines["top"].set_visible(False)
    ax_acc_r.grid(False)

    a1 = ax_acc.plot(
        accs_pct,
        wait_std_m,
        color="#047857",
        marker="*",
        markersize=5.8,
        linewidth=1.9,
        label="Extra wait (2.4s judge)",
    )
    ax_acc.fill_between(
        accs_pct,
        np.maximum(0.0, wait_std_m - wait_std_ci_m),
        wait_std_m + wait_std_ci_m,
        color="#047857",
        alpha=0.12,
    )
    acc_lines = a1
    max_wait_m = float(np.max(wait_std_m + wait_std_ci_m))
    if slow_rows:
        s_accs = np.array([100.0 * float(r["sweep_parameter_value"]) for r in slow_rows])
        wait_slow_m = np.array([float(r["mean_extra_wait_seconds_mean"]) for r in slow_rows]) / 60.0
        max_wait_m = max(max_wait_m, float(np.max(wait_slow_m)))
        a2 = ax_acc.plot(
            s_accs,
            wait_slow_m,
            color="#2563EB",
            marker="o",
            markersize=3.8,
            linewidth=1.4,
            label="Extra wait (7.5s-10s judge)",
        )
        acc_lines = acc_lines + a2

    a3 = ax_acc_r.plot(
        accs_pct,
        acc_incons,
        color="#DC2626",
        linestyle="--",
        marker="^",
        markersize=3.8,
        markerfacecolor="white",
        linewidth=1.25,
        label="Violation %",
    )
    acc_lines = acc_lines + a3

    ax_acc.set_xticks([75, 82, 88, 93, 96, 99])
    ax_acc.set_ylim(0.0, max_wait_m * 1.32)
    ax_acc.yaxis.set_major_formatter(min_fmt)
    ax_acc_r.set_ylim(0.0, max(1.8, float(np.max(acc_incons)) * 2.3))
    ax_acc.set_xlabel("Lightweight judge accuracy (%)")
    ax_acc.set_ylabel(r"Extra waiting delay ($\downarrow$)")
    ax_acc_r.set_ylabel("Violation rate (%)", color="#DC2626")
    ax_acc.set_title("(b) Judge Accuracy and Latency")
    ax_acc.legend(
        acc_lines,
        [str(ln.get_label()) for ln in acc_lines],
        loc="upper right",
        fontsize=6.0,
        frameon=False,
        handlelength=1.4,
    )

    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def plot_appendix_judge_limits(
    results_dir: Path,
    output_pdf_path: Path,
) -> Path:
    """Render Appendix C 1x2 figure: Extreme Judge Latency Boundary & Compact-Footprint USD Cost."""
    _configure_publication_style()
    fig, axes = plt.subplots(1, 2, figsize=(6.0, 2.55))
    fig.subplots_adjust(wspace=0.58, top=0.86, bottom=0.21, left=0.09, right=0.97)
    ax_lat, ax_cost = axes[0], axes[1]

    # ------------------------------------------------------------------------
    # Panel (a): Extreme Judge Latency Boundary (1s -> 120s)
    # ------------------------------------------------------------------------
    lat_rows = _load_summary_csv(results_dir / "judge_latency_boundary_sweep" / "summary.csv")
    by_strat: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for row in lat_rows:
        by_strat[str(row["strategy_label"])].append(row)

    om_pts = sorted(by_strat["staged_commutative"], key=lambda r: float(r["sweep_parameter_value"]))
    occ_pts = sorted(
        by_strat["buffered_strict_occ"], key=lambda r: float(r["sweep_parameter_value"])
    )
    q_pts = sorted(
        by_strat["intra_session_queueing"], key=lambda r: float(r["sweep_parameter_value"])
    )

    xs = np.array([float(p["sweep_parameter_value"]) for p in om_pts], dtype=np.float64)
    om_wait_m = np.array([float(p["mean_extra_wait_seconds_mean"]) for p in om_pts]) / 60.0
    om_wait_ci = np.array([float(p["mean_extra_wait_seconds_ci95"]) for p in om_pts]) / 60.0
    om_qresp_m = np.array([float(p["interactive_response_seconds_mean"]) for p in om_pts]) / 60.0
    occ_wait_m = np.array([float(p["mean_extra_wait_seconds_mean"]) for p in occ_pts]) / 60.0
    q_wait_mean = float(np.mean([float(p["mean_extra_wait_seconds_mean"]) for p in q_pts])) / 60.0

    ax_lat.axvline(75.0, color="#DC2626", linestyle=":", linewidth=1.0, zorder=1)
    ax_lat.text(
        70.0,
        q_wait_mean * 0.68,
        r"$\bar{\Delta}=75\mathrm{s}$",
        color="#DC2626",
        fontsize=6.5,
        ha="right",
        va="center",
    )
    ax_lat.axhline(
        q_wait_mean,
        color="#52525B",
        linestyle="--",
        linewidth=1.1,
        label="Queue wait",
        zorder=2,
    )
    ax_lat.plot(
        xs,
        occ_wait_m,
        color="#2563EB",
        marker="o",
        markersize=3.8,
        linewidth=1.35,
        label="Strict OCC wait",
        zorder=4,
    )
    ax_lat.plot(
        xs,
        om_wait_m,
        color="#047857",
        marker="*",
        markersize=5.8,
        linewidth=1.9,
        label="O-Machine wait",
        zorder=6,
    )
    ax_lat.fill_between(
        xs,
        np.maximum(0.0, om_wait_m - om_wait_ci),
        om_wait_m + om_wait_ci,
        color="#047857",
        alpha=0.14,
        zorder=3,
    )
    ax_lat.plot(
        xs,
        om_qresp_m,
        color="#0D9488",
        linestyle="-.",
        marker="^",
        markersize=3.6,
        linewidth=1.25,
        label="O-Machine quick",
        zorder=5,
    )

    ax_lat.set_xscale("log")
    ax_lat.set_xticks([1.0, 2.4, 10.0, 30.0, 60.0, 120.0])
    ax_lat.xaxis.set_major_formatter(
        mticker.FuncFormatter(lambda v, _: "2.4s" if abs(v - 2.4) < 0.2 else f"{int(round(v))}s")
    )
    ax_lat.xaxis.set_minor_locator(mticker.NullLocator())
    ax_lat.set_ylim(0.0, max(44.0, q_wait_mean * 1.15, float(np.max(occ_wait_m)) * 1.15))
    ax_lat.yaxis.set_major_formatter(mticker.FuncFormatter(lambda v, _: f"{int(round(v))}m"))
    ax_lat.set_xlabel(r"Tier 2 judge latency $\tau_{\mathrm{chk}}$ (s)")
    ax_lat.set_ylabel(r"Latency / extra wait ($\downarrow$)")
    ax_lat.set_title("(a) Extreme Judge Latency")
    ax_lat.legend(
        loc="center left",
        bbox_to_anchor=(0.01, 0.62),
        fontsize=5.8,
        frameon=False,
        handlelength=1.4,
    )

    # ------------------------------------------------------------------------
    # Panel (b): Judge Pricing & Compact Footprint F_u vs. Full History (USD)
    # ------------------------------------------------------------------------
    cost_rows = {
        str(r["strategy_label"]): r
        for r in _load_summary_csv(results_dir / "judge_cost_footprint_ablation" / "summary.csv")
    }
    ordered_bars = [
        ("flash_compact", "Flash + $F_u$"),
        ("frontier_compact", "Frontier + $F_u$"),
        ("opus_compact", "Opus 100x + $F_u$"),
        ("flash_full_cached", "Flash + Full (c)"),
        ("frontier_full_cached", "Frontier + Full (c)"),
        ("frontier_full_uncached", "Frontier + Full (u)"),
    ]
    ys = np.arange(len(ordered_bars), dtype=np.float64)
    oracle_usds = []
    judge_usds = []
    labels = []
    for key, lbl in ordered_bars:
        row = cost_rows[key]
        tot = float(row["total_cost_usd_mean"])
        j = float(row["validator_cost_usd_mean"])
        oracle_usds.append(max(0.0, tot - j))
        judge_usds.append(j)
        labels.append(lbl)

    queue_usd = float(cost_rows["queue_ref"]["total_cost_usd_mean"])
    occ_usd = float(cost_rows["strict_occ_ref"]["total_cost_usd_mean"])

    ax_cost.barh(
        ys,
        oracle_usds,
        height=0.58,
        color="#047857",
        alpha=0.88,
        label="Main model",
        zorder=3,
    )
    ax_cost.barh(
        ys,
        judge_usds,
        left=oracle_usds,
        height=0.58,
        color="#DC2626",
        alpha=0.85,
        label="Tier 2 judge",
        zorder=4,
    )
    ax_cost.axvline(
        queue_usd,
        color="#52525B",
        linestyle="--",
        linewidth=0.95,
        alpha=0.75,
        label=f"Queue (${queue_usd:.0f})",
        zorder=2,
    )
    ax_cost.axvline(
        occ_usd,
        color="#2563EB",
        linestyle=":",
        linewidth=1.15,
        alpha=0.80,
        label=f"Strict OCC (${occ_usd:.0f})",
        zorder=2,
    )

    max_tot = max(o + j for o, j in zip(oracle_usds, judge_usds, strict=True))
    ax_cost.set_xlim(0.0, max_tot * 1.24)
    for y_pos, o_val, j_val in zip(ys, oracle_usds, judge_usds, strict=True):
        tot = o_val + j_val
        ax_cost.text(
            tot + max_tot * 0.025,
            y_pos,
            f"${tot:.1f}",
            va="center",
            ha="left",
            fontsize=6.3,
            color="#111827",
            bbox={"facecolor": "white", "edgecolor": "none", "pad": 1.0, "alpha": 1.0},
            zorder=6,
        )

    ax_cost.set_yticks(ys)
    ax_cost.set_yticklabels(labels, fontsize=6.6)
    ax_cost.invert_yaxis()
    ax_cost.xaxis.set_major_formatter(mticker.FuncFormatter(lambda v, _: f"${int(round(v))}"))
    ax_cost.set_xlabel(r"Session API cost (USD, $\downarrow$)")
    ax_cost.set_title("(b) Judge Cost and Footprints")
    ax_cost.legend(loc="upper right", fontsize=5.8, frameon=False, handlelength=1.4)

    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def generate_all_simulation_plots(results_dir: Path, output_dir: Path) -> list[Path]:
    """Generate all three publication vector PDF figures from `results_dir`."""
    generated: list[Path] = []

    canonical_dir = results_dir / "canonical_mixed_stream"
    ensemble_dir = results_dir / "randomized_ensemble"
    if (canonical_dir / "summary.csv").is_file() and (ensemble_dir / "summary.csv").is_file():
        generated.append(
            plot_group1_main_comparison(
                canonical_dir=canonical_dir,
                ensemble_dir=ensemble_dir,
                output_pdf_path=output_dir / "sim_group1_main.pdf",
            )
        )

    group2_required = (
        "arrival_load_sweep",
        "deep_thinking_tail_sweep",
        "resource_contention_sweep",
        "immediate_barrier_sweep",
    )
    if all((results_dir / name / "summary.csv").is_file() for name in group2_required):
        generated.append(
            plot_group2_scaling_laws(
                results_dir=results_dir,
                output_pdf_path=output_dir / "sim_group2_scaling.pdf",
            )
        )

    group3_required = (
        "threshold_theta_sweep",
        "judge_accuracy_sweep",
    )
    if all((results_dir / name / "summary.csv").is_file() for name in group3_required):
        generated.append(
            plot_group3_judge_robustness(
                results_dir=results_dir,
                output_pdf_path=output_dir / "sim_group3_robustness.pdf",
            )
        )

    appendix_required = (
        "judge_latency_boundary_sweep",
        "judge_cost_footprint_ablation",
    )
    if all((results_dir / name / "summary.csv").is_file() for name in appendix_required):
        generated.append(
            plot_appendix_judge_limits(
                results_dir=results_dir,
                output_pdf_path=output_dir / "sim_appendix_judge_limits.pdf",
            )
        )

    return generated


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="om-plot",
        description="Generate physical-unit publication vector PDF plots from om-sim results.",
    )
    parser.add_argument("--results-dir", type=Path, default=Path("results"))
    parser.add_argument("--output-dir", type=Path, default=Path("results/plots"))
    args = parser.parse_args(argv)

    paths = generate_all_simulation_plots(args.results_dir, args.output_dir)
    if not paths:
        print(f"No summary.csv files found under {args.results_dir.resolve()}.")
        return 1
    for path in paths:
        print(f"Generated {path.resolve()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
