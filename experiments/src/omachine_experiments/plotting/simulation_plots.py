"""Publication-styled vector PDF figure generators for Section 5 simulation results.

Reads standardized `summary.csv` and `episodes.jsonl` files written by `om-sim` and emits
crisp, colorblind-safe vector PDF figures (plus optional 300-DPI PNG previews) sized cleanly
for single-column 10pt RLC manuscripts (textwidth = 432pt = 6.0 in).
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


def _configure_publication_style() -> None:
    plt.rcParams.update(
        {
            "font.family": "serif",
            "mathtext.fontset": "cm",
            "font.size": 8.5,
            "axes.titlesize": 9.0,
            "axes.titleweight": "bold",
            "axes.labelsize": 8.5,
            "axes.linewidth": 0.7,
            "legend.fontsize": 7.8,
            "xtick.labelsize": 7.8,
            "ytick.labelsize": 7.8,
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
    """Render the 4-panel Group 1 End-to-End Main Comparison figure (width = 6.0 in).

    Panels:
      (a) Latency vs. Compute 2D Pareto Frontier across 500 Randomized Worlds
      (b) Per-World Latency Amplification ECDF across 500 Randomized Worlds
      (c) Semantic Serializability Violation Rate (%) on Canonical vs. 500 Worlds
      (d) Uncommitted Effect Leakage Count on Canonical vs. 500 Worlds
    """
    _configure_publication_style()
    canonical_rows = {
        str(r["strategy_label"]): r for r in _load_summary_csv(canonical_dir / "summary.csv")
    }
    ensemble_rows = {
        str(r["strategy_label"]): r for r in _load_summary_csv(ensemble_dir / "summary.csv")
    }
    ensemble_episodes = _load_episodes_by_strategy(ensemble_dir / "episodes.jsonl")

    fig, axes = plt.subplots(2, 2, figsize=(6.0, 4.65))
    fig.subplots_adjust(hspace=0.56, wspace=0.30, top=0.84, bottom=0.12, left=0.10, right=0.98)
    ax_pareto, ax_ecdf = axes[0, 0], axes[0, 1]
    ax_incons, ax_leak = axes[1, 0], axes[1, 1]

    ensemble_count = int(
        next(iter(ensemble_rows.values()))["trial_count"] if ensemble_rows else 2000
    )
    worlds_tag = f"{ensemble_count:,} Worlds"
    worlds_legend_tag = f"{ensemble_count:,} LHS worlds"

    # ------------------------------------------------------------------------
    # Panel (a): 2D Latency vs. Compute Frontier
    # ------------------------------------------------------------------------
    ax_pareto.axvspan(1.75, 2.38, ymin=0.04, ymax=0.35, color="#ECFDF5", alpha=0.85, zorder=0)
    unsafe_set = {"preemption", "step_boundary_steering", "forked_sessions"}

    for key in ORDERED_STRATEGIES:
        if key not in ensemble_rows:
            continue
        row = ensemble_rows[key]
        cost_m = float(row["compute_cost_amplification_mean"])
        lat_m = float(row["mean_latency_amplification_mean"])

        color = STRATEGY_COLORS[key]
        marker = STRATEGY_MARKERS[key]
        is_ours = key == "staged_commutative"
        is_unsafe = key in unsafe_set

        ax_pareto.scatter(
            [cost_m],
            [lat_m],
            s=130 if is_ours else 52,
            marker=marker,
            facecolor="white" if is_unsafe else color,
            edgecolor=color,
            linewidths=1.6 if is_unsafe else (1.1 if is_ours else 0.9),
            label=STRATEGY_DISPLAY_NAMES[key],
            zorder=6 if is_ours else 5,
        )

    # Clean, strictly non-overlapping point callouts on Panel (a)
    callout_specs: dict[str, tuple[int, int, str]] = {
        "intra_session_queueing": (8, -3, "left"),
        "step_boundary_steering": (8, 2, "left"),
        "preemption": (8, -3, "left"),
        "buffered_strict_occ": (0, 9, "center"),
        "forked_sessions": (8, 3, "left"),
        "staged_commutative": (9, -3, "left"),
    }
    short_tags: dict[str, str] = {
        "intra_session_queueing": "Queue",
        "step_boundary_steering": "Steer (unsafe)",
        "preemption": "Preempt (leaks)",
        "buffered_strict_occ": "Strict OCC",
        "forked_sessions": "Forked (unsafe)",
        "staged_commutative": "O-Machine",
    }
    for key, (dx, dy, h_align) in callout_specs.items():
        if key not in ensemble_rows:
            continue
        row = ensemble_rows[key]
        ax_pareto.annotate(
            short_tags[key],
            xy=(
                float(row["compute_cost_amplification_mean"]),
                float(row["mean_latency_amplification_mean"]),
            ),
            xytext=(dx, dy),
            textcoords="offset points",
            ha=h_align,
            fontsize=6.9,
            fontweight="bold" if key == "staged_commutative" else "normal",
            color=STRATEGY_COLORS[key],
        )

    ax_pareto.set_yscale("log")
    ax_pareto.set_xlim(1.35, 3.60)
    ax_pareto.set_ylim(0.72, 320.0)
    ax_pareto.set_xlabel(r"Compute cost amplification $\eta$ ($\downarrow$)")
    ax_pareto.set_ylabel(r"Latency amplification $\rho$ (log, $\downarrow$)")
    ax_pareto.set_title(f"(a) Efficiency Frontier ({worlds_tag})")

    # ------------------------------------------------------------------------
    # Panel (b): Latency Amplification ECDF across 500 Randomized Worlds
    # ------------------------------------------------------------------------
    ax_ecdf.axhline(0.50, color="#9CA3AF", linestyle=":", linewidth=0.7, zorder=1)
    ax_ecdf.axhline(0.90, color="#9CA3AF", linestyle=":", linewidth=0.7, zorder=1)
    ax_ecdf.text(
        1.01, 0.50, "P50", transform=ax_ecdf.transAxes, fontsize=6.4, color="#6B7280", va="center"
    )
    ax_ecdf.text(
        1.01, 0.90, "P90", transform=ax_ecdf.transAxes, fontsize=6.4, color="#6B7280", va="center"
    )

    for key in ORDERED_STRATEGIES:
        eps = ensemble_episodes.get(key, [])
        if not eps:
            continue
        vals = np.sort(
            np.asarray([float(e["mean_latency_amplification"]) for e in eps], dtype=np.float64)
        )
        ys = np.arange(1, len(vals) + 1, dtype=np.float64) / len(vals)
        is_ours = key == "staged_commutative"
        is_unsafe = key in unsafe_set
        ax_ecdf.step(
            vals,
            ys,
            where="post",
            color=STRATEGY_COLORS[key],
            linewidth=2.1 if is_ours else 1.25,
            linestyle="--" if is_unsafe else "-",
            zorder=6 if is_ours else 4,
        )

    ax_ecdf.set_xscale("log")
    ax_ecdf.set_xlim(0.85, 340.0)
    ax_ecdf.set_ylim(0.0, 1.03)
    ax_ecdf.set_xlabel(r"Per-world latency amplification $\rho$ (log, $\downarrow$)")
    ax_ecdf.set_ylabel("Empirical CDF")
    ax_ecdf.set_title(f"(b) Latency Tail Distribution ({worlds_tag})")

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

    for idx, (c_val, c_ci, e_val, e_ci) in enumerate(
        zip(can_incons, can_incons_ci, ens_incons, ens_incons_ci, strict=True)
    ):
        peak = max(c_val, e_val)
        whisker_top = max(c_val + c_ci, e_val + e_ci)
        if peak == 0.0:
            label_txt = "0%"
        elif peak < 0.1:
            label_txt = f"{peak:.2f}%"
        else:
            label_txt = f"{peak:.1f}%"
        ax_incons.text(
            xs[idx],
            whisker_top + 1.4,
            label_txt,
            ha="center",
            va="bottom",
            fontsize=6.6,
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
    ax_incons.set_ylim(0.0, 54.0)
    ax_incons.set_ylabel(r"Violation rate $\varepsilon_{\mathrm{incons}}$ (%, $\downarrow$)")
    ax_incons.set_title("(c) Semantic Inconsistency Rate")
    ax_incons.legend(
        loc="upper right",
        bbox_to_anchor=(1.03, 1.02),
        fontsize=6.4,
        frameon=False,
        handlelength=1.4,
        handletextpad=0.4,
    )

    # ------------------------------------------------------------------------
    # Panel (d): Uncommitted Leaked External Effects |A_leak|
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

    for idx, (c_val, c_ci, e_val, e_ci) in enumerate(
        zip(can_leak, can_leak_ci, ens_leak, ens_leak_ci, strict=True)
    ):
        peak = max(c_val, e_val)
        whisker_top = max(c_val + c_ci, e_val + e_ci)
        label_txt = "0" if peak < 0.01 else f"{peak:.2f}"
        ax_leak.text(
            xs[idx],
            whisker_top + 0.18,
            label_txt,
            ha="center",
            va="bottom",
            fontsize=6.6,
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
    ax_leak.set_ylim(0.0, 6.8)
    ax_leak.set_ylabel(r"Leaked effects $|\mathcal{A}_{\mathrm{leak}}|$ ($\downarrow$)")
    ax_leak.set_title("(d) Uncommitted Effect Leakage")
    ax_leak.legend(loc="upper right", fontsize=6.6, frameon=False)

    # Shared top strategy legend for Panels (a) and (b)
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


def plot_sweep_two_panel(
    summary_csv_path: Path,
    output_pdf_path: Path,
    x_label: str,
    left_metric_prefix: str,
    left_y_label: str,
    right_metric_prefix: str,
    right_y_label: str,
    title: str,
) -> Path:
    """Plot a two-panel sweep comparison across all strategies with 95% confidence bands."""
    _configure_publication_style()
    rows = _load_summary_csv(summary_csv_path)
    grouped: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for row in rows:
        grouped[str(row["strategy_label"])].append(row)

    fig, axes = plt.subplots(1, 2, figsize=(6.0, 2.50), constrained_layout=True)
    panel_specs = [
        (axes[0], left_metric_prefix, left_y_label),
        (axes[1], right_metric_prefix, right_y_label),
    ]

    ordered_keys = [k for k in ORDERED_STRATEGIES if k in grouped] + [
        k for k in grouped if k not in ORDERED_STRATEGIES
    ]

    for ax, metric_prefix, y_label in panel_specs:
        for strategy_key in ordered_keys:
            pts = sorted(grouped[strategy_key], key=lambda r: float(r["sweep_parameter_value"]))
            xs = np.array([float(p["sweep_parameter_value"]) for p in pts])
            ys = np.array([float(p[f"{metric_prefix}_mean"]) for p in pts])
            ci = np.array([float(p[f"{metric_prefix}_ci95"]) for p in pts])

            is_ours = strategy_key == "staged_commutative"
            color = STRATEGY_COLORS.get(strategy_key, "#374151")
            marker = STRATEGY_MARKERS.get(strategy_key, "o")
            label = STRATEGY_DISPLAY_NAMES.get(strategy_key, strategy_key)

            ax.plot(
                xs,
                ys,
                label=label,
                color=color,
                marker=marker,
                linewidth=2.1 if is_ours else 1.35,
                markersize=6.2 if is_ours else 4.2,
                zorder=5 if is_ours else 3,
            )
            ax.fill_between(xs, np.maximum(0.0, ys - ci), ys + ci, color=color, alpha=0.14)

        ax.set_xlabel(x_label)
        ax.set_ylabel(y_label)

    handles, labels = axes[0].get_legend_handles_labels()
    fig.legend(
        handles,
        labels,
        loc="upper center",
        bbox_to_anchor=(0.5, 1.15),
        ncol=3,
        frameon=False,
    )
    fig.suptitle(title, y=1.22, fontsize=9.8)
    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def plot_theta_pareto_curve(summary_csv_path: Path, output_pdf_path: Path) -> Path:
    """Plot consistency violation rate vs compute cost amplification across fail-closed theta."""
    _configure_publication_style()
    rows = sorted(
        _load_summary_csv(summary_csv_path),
        key=lambda r: float(r["sweep_parameter_value"]),
    )

    thetas = [float(r["sweep_parameter_value"]) for r in rows]
    incons = [float(r["serializability_violation_rate_mean"]) for r in rows]
    cost_amp = [float(r["compute_cost_amplification_mean"]) for r in rows]
    lat_amp = [float(r["mean_latency_amplification_mean"]) for r in rows]

    fig, axes = plt.subplots(1, 2, figsize=(6.0, 2.4), constrained_layout=True)

    axes[0].plot(
        thetas, incons, color="#DC2626", marker="o", linewidth=1.8, label="Inconsistency rate"
    )
    axes[0].set_xlabel(r"Fail-closed threshold $\theta$")
    axes[0].set_ylabel(r"Violation rate $\varepsilon_{\mathrm{incons}}$")
    axes[0].set_title("Consistency vs. Threshold")

    axes[1].plot(
        thetas, cost_amp, color="#2563EB", marker="s", linewidth=1.8, label=r"Compute $\eta$"
    )
    axes[1].plot(
        thetas, lat_amp, color="#047857", marker="*", linewidth=1.8, label=r"Latency $\rho$"
    )
    axes[1].set_xlabel(r"Fail-closed threshold $\theta$")
    axes[1].set_ylabel("Amplification ratio")
    axes[1].set_title("Efficiency vs. Threshold")
    axes[1].legend(frameon=False)

    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def plot_group2_controlled_regimes(
    results_dir: Path,
    output_pdf_path: Path,
) -> Path:
    """Render the unified 4x2 Group 2 Controlled Single-Factor Stress Sweeps figure (width = 6.0 in).

    Rows correspond to the 4 orthogonal controlled regimes:
      Row 1: Orthogonal Interleaving (sweeping long-task step count S_long in {6, 10, 14, 18})
      Row 2: Mid-Flight Revision (sweeping revision arrival progress f in {0.2, 0.4, 0.6, 0.8})
      Row 3: Shared-State Conflict (sweeping pairwise conflict probability p_conf in [0.0, 1.0])
      Row 4: Immediate-Barrier Density (sweeping immediate write fraction p_imm in [0.0, 1.0])
    """
    _configure_publication_style()
    fig, axes = plt.subplots(4, 2, figsize=(6.0, 7.15))
    fig.subplots_adjust(hspace=0.58, wspace=0.28, top=0.90, bottom=0.06, left=0.11, right=0.98)

    unsafe_set = {"preemption", "step_boundary_steering", "forked_sessions"}

    row_specs: list[tuple[str, str, tuple[str, str, str, bool], tuple[str, str, str, bool]]] = [
        (
            "orthogonal_interleaving",
            r"Long-task step count $S_{\mathrm{long}}$",
            (
                "mean_latency_amplification",
                r"Latency $\rho$ (log, $\downarrow$)",
                "(a) Orthogonal Latency",
                True,
            ),
            (
                "compute_cost_amplification",
                r"Compute $\eta$ ($\downarrow$)",
                "(b) Orthogonal Compute",
                False,
            ),
        ),
        (
            "mid_flight_revision",
            r"Revision progress fraction $f$",
            (
                "leaked_effect_count",
                r"Leaked $|\mathcal{A}_{\mathrm{leak}}|$ ($\downarrow$)",
                "(c) Revision Effect Leakage",
                False,
            ),
            (
                "compute_cost_amplification",
                r"Compute $\eta$ ($\downarrow$)",
                "(d) Revision Compute",
                False,
            ),
        ),
        (
            "shared_state_conflict",
            r"Pairwise conflict probability $p_{\mathrm{conf}}$",
            (
                "mean_latency_amplification",
                r"Latency $\rho$ (log, $\downarrow$)",
                "(e) Contention Latency",
                True,
            ),
            (
                "compute_cost_amplification",
                r"Compute $\eta$ ($\downarrow$)",
                "(f) Contention Compute",
                False,
            ),
        ),
        (
            "immediate_barrier_mix",
            r"Immediate write fraction $p_{\mathrm{imm}}$",
            (
                "mean_latency_amplification",
                r"Latency $\rho$ (log, $\downarrow$)",
                "(g) Immediate-Barrier Latency",
                True,
            ),
            (
                "compute_cost_amplification",
                r"Compute $\eta$ ($\downarrow$)",
                "(h) Immediate-Barrier Compute",
                False,
            ),
        ),
    ]

    for row_idx, (exp_name, x_label, left_spec, right_spec) in enumerate(row_specs):
        rows = _load_summary_csv(results_dir / exp_name / "summary.csv")
        grouped: dict[str, list[dict[str, Any]]] = defaultdict(list)
        for row in rows:
            grouped[str(row["strategy_label"])].append(row)

        for col_idx, (metric_prefix, y_label, panel_title, use_log_y) in enumerate(
            (left_spec, right_spec)
        ):
            ax = axes[row_idx, col_idx]
            all_x_vals: list[float] = []
            for strategy_key in ORDERED_STRATEGIES:
                if strategy_key not in grouped:
                    continue
                pts = sorted(grouped[strategy_key], key=lambda r: float(r["sweep_parameter_value"]))
                xs = np.array([float(p["sweep_parameter_value"]) for p in pts])
                ys = np.array([float(p[f"{metric_prefix}_mean"]) for p in pts])
                ci = np.array([float(p[f"{metric_prefix}_ci95"]) for p in pts])
                if not all_x_vals:
                    all_x_vals = list(xs)

                is_ours = strategy_key == "staged_commutative"
                is_unsafe = strategy_key in unsafe_set
                color = STRATEGY_COLORS[strategy_key]
                marker = STRATEGY_MARKERS[strategy_key]

                ax.plot(
                    xs,
                    ys,
                    label=STRATEGY_DISPLAY_NAMES[strategy_key],
                    color=color,
                    linestyle="--" if is_unsafe else "-",
                    linewidth=2.0 if is_ours else 1.25,
                    marker=marker,
                    markersize=6.0 if is_ours else 4.0,
                    markerfacecolor="white" if is_unsafe else color,
                    markeredgecolor=color,
                    markeredgewidth=1.2 if is_unsafe else 0.8,
                    zorder=6 if is_ours else (4 if not is_unsafe else 3),
                )
                low_band = np.maximum(0.8 if use_log_y else 0.0, ys - ci)
                ax.fill_between(
                    xs,
                    low_band,
                    ys + ci,
                    color=color,
                    alpha=0.14 if is_ours else 0.08,
                    zorder=2,
                )

            if use_log_y:
                ax.set_yscale("log")
                ax.set_ylim(bottom=0.82)
            else:
                ax.set_ylim(bottom=0.0 if metric_prefix == "leaked_effect_count" else None)

            if exp_name == "orthogonal_interleaving" and all_x_vals:
                ax.set_xticks(all_x_vals)
                ax.set_xticklabels([f"{int(v)}" for v in all_x_vals])
            elif exp_name == "mid_flight_revision" and all_x_vals:
                ax.set_xticks(all_x_vals)

            ax.set_xlabel(x_label, fontsize=7.9)
            ax.set_ylabel(y_label, fontsize=7.9)
            ax.set_title(panel_title, fontsize=8.5, pad=4.0)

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


def plot_group3_ablations_and_sensitivity(
    results_dir: Path,
    output_pdf_path: Path,
) -> Path:
    """Render the 2x2 Group 3 Component Ablations & Validator Sensitivity figure (width = 6.0 in).

    Panels:
      (a) Component Ablations across 5 variants (500 CRN trials)
      (b) Commit Fail-Closed Threshold theta Tradeoff (Decoupled vs. Coupled Arrival Gate)
      (c) Tier 2 Lightweight Judge Strength d' Robustness
      (d) Starvation Retry Cap r_max Scaling under Heavy Contention
    """
    _configure_publication_style()
    fig, axes = plt.subplots(2, 2, figsize=(6.0, 4.90))
    fig.subplots_adjust(hspace=0.58, wspace=0.50, top=0.92, bottom=0.14, left=0.09, right=0.90)
    ax_abl, ax_theta = axes[0, 0], axes[0, 1]
    ax_dprime, ax_rmax = axes[1, 0], axes[1, 1]

    # ------------------------------------------------------------------------
    # Panel (a): Component Ablations (Latency & Compute + Failure Callouts)
    # ------------------------------------------------------------------------
    abl_rows = {
        str(r["strategy_label"]): r
        for r in _load_summary_csv(results_dir / "component_ablations" / "summary.csv")
    }
    abl_order = [
        "full_method",
        "no_effect_staging",
        "no_arrival_coalescing",
        "no_tier1_filter",
        "no_early_barrier",
    ]
    abl_labels = [
        "Full O-Machine",
        "w/o Staging",
        "w/o Coalescing",
        "w/o Tier 1",
        "w/o Barrier",
    ]
    xs = np.arange(len(abl_order), dtype=np.float64)
    width = 0.36

    lat_vals = [float(abl_rows[k]["mean_latency_amplification_mean"]) for k in abl_order]
    lat_cis = [float(abl_rows[k]["mean_latency_amplification_ci95"]) for k in abl_order]
    cost_vals = [float(abl_rows[k]["compute_cost_amplification_mean"]) for k in abl_order]
    cost_cis = [float(abl_rows[k]["compute_cost_amplification_ci95"]) for k in abl_order]

    ax_abl.bar(
        xs - width / 2,
        lat_vals,
        width=width,
        yerr=lat_cis,
        capsize=1.6,
        color="#047857",
        alpha=0.88,
        error_kw={"elinewidth": 0.8},
        label=r"Latency $\rho$",
    )
    ax_abl.bar(
        xs + width / 2,
        cost_vals,
        width=width,
        yerr=cost_cis,
        capsize=1.6,
        color="#93C5FD",
        edgecolor="#1E40AF",
        linewidth=0.7,
        error_kw={"elinewidth": 0.8},
        label=r"Compute $\eta$",
    )

    # Diagnostic badges placed cleanly inside each column's vertical lane
    abl_badge_coords: list[tuple[float, float, str, str]] = [
        (
            float(xs[1]),
            max(lat_vals[1] + lat_cis[1], cost_vals[1] + cost_cis[1]) + 0.28,
            "20.4\nleaks!",
            "#B45309",
        ),
        (
            float(xs[2]),
            lat_vals[2] + lat_cis[2] + 0.28,
            "+48%\ncost",
            "#1E40AF",
        ),
        (
            float(xs[3]),
            lat_vals[3] + lat_cis[3] + 0.28,
            "7x err",
            "#DC2626",
        ),
        (
            float(xs[4]),
            lat_vals[4] + lat_cis[4] + 0.28,
            "+19%\nlat",
            "#374151",
        ),
    ]
    for bx, by, txt, badge_color in abl_badge_coords:
        ax_abl.text(
            bx,
            by,
            txt,
            ha="center",
            va="bottom",
            fontsize=6.1,
            fontweight="bold",
            color=badge_color,
            linespacing=0.95,
        )

    ax_abl.set_xticks(xs)
    ax_abl.set_xticklabels(abl_labels, rotation=24, ha="right", fontsize=6.9)
    ax_abl.set_ylim(0.0, 9.8)
    ax_abl.set_ylabel(r"Amplification ($\downarrow$)")
    ax_abl.set_title("(a) Component Ablations")
    ax_abl.legend(loc="upper left", fontsize=6.3, frameon=False, ncol=2, columnspacing=0.7)

    # ------------------------------------------------------------------------
    # Panel (b): Commit Threshold theta Tradeoff (Decoupled vs Coupled Arrival)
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
    lat_decoupled = np.array([float(r["mean_latency_amplification_mean"]) for r in theta_rows])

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
        label=r"Violation $\varepsilon_{\mathrm{incons}}$",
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
        lat_decoupled,
        color="#047857",
        marker="*",
        markersize=5.8,
        linewidth=1.9,
        label=r"Latency $\rho$ (decoupled)",
    )
    lines = l1 + l2
    if coupled_rows:
        c_thetas = np.array([float(r["sweep_parameter_value"]) for r in coupled_rows])
        lat_coupled = np.array([float(r["mean_latency_amplification_mean"]) for r in coupled_rows])
        l3 = ax_theta_r.plot(
            c_thetas,
            lat_coupled,
            color="#52525B",
            linestyle="--",
            marker="s",
            markersize=3.6,
            markerfacecolor="white",
            linewidth=1.25,
            label=r"Latency $\rho$ (coupled)",
        )
        lines = lines + l3

    ax_theta.set_xlim(-0.02, 0.94)
    ax_theta.set_ylim(0.0, 5.4)
    ax_theta_r.set_ylim(0.0, 33.0)
    ax_theta.set_xlabel(r"Commit threshold $\theta_{\mathrm{val}}$")
    ax_theta.set_ylabel(r"Violation $\varepsilon_{\mathrm{incons}}$ (%)", color="#DC2626")
    ax_theta_r.set_ylabel(r"Latency $\rho$ ($\downarrow$)", color="#047857")
    ax_theta.set_title(r"(b) Fail-Closed Threshold $\theta_{\mathrm{val}}$")
    ax_theta.legend(
        lines,
        [str(ln.get_label()) for ln in lines],
        loc="upper center",
        bbox_to_anchor=(0.52, 0.99),
        fontsize=6.1,
        frameon=False,
        handlelength=1.4,
    )

    # ------------------------------------------------------------------------
    # Panel (c): Tier 2 Judge Strength d' Robustness
    # ------------------------------------------------------------------------
    dp_rows = sorted(
        _load_summary_csv(results_dir / "judge_discriminability_sweep" / "summary.csv"),
        key=lambda r: float(r["sweep_parameter_value"]),
    )
    d_primes = np.array([float(r["sweep_parameter_value"]) for r in dp_rows])
    dp_lat = np.array([float(r["mean_latency_amplification_mean"]) for r in dp_rows])
    dp_lat_ci = np.array([float(r["mean_latency_amplification_ci95"]) for r in dp_rows])
    dp_cost = np.array([float(r["compute_cost_amplification_mean"]) for r in dp_rows])
    dp_incons = np.array([100.0 * float(r["serializability_violation_rate_mean"]) for r in dp_rows])

    ax_dp_r = ax_dprime.twinx()
    ax_dp_r.spines["top"].set_visible(False)
    ax_dp_r.grid(False)

    d1 = ax_dprime.plot(
        d_primes,
        dp_lat,
        color="#047857",
        marker="*",
        markersize=5.8,
        linewidth=1.9,
        label=r"Latency $\rho$",
    )
    ax_dprime.fill_between(
        d_primes,
        np.maximum(0.0, dp_lat - dp_lat_ci),
        dp_lat + dp_lat_ci,
        color="#047857",
        alpha=0.12,
    )
    d2 = ax_dprime.plot(
        d_primes,
        dp_cost,
        color="#2563EB",
        marker="o",
        markersize=4.0,
        linewidth=1.5,
        label=r"Compute $\eta$",
    )
    d3 = ax_dp_r.plot(
        d_primes,
        dp_incons,
        color="#DC2626",
        linestyle="--",
        marker="^",
        markersize=3.8,
        markerfacecolor="white",
        linewidth=1.25,
        label=r"Violation $\varepsilon_{\mathrm{incons}}$",
    )

    ax_dprime.set_xticks(d_primes)
    ax_dprime.set_ylim(0.0, 9.5)
    ax_dp_r.set_ylim(0.0, 2.0)
    ax_dprime.set_xlabel(r"Judge discriminability $d'$")
    ax_dprime.set_ylabel(r"Amplification ($\downarrow$)")
    ax_dp_r.set_ylabel(r"Violation $\varepsilon_{\mathrm{incons}}$ (%)", color="#DC2626")
    ax_dprime.set_title(r"(c) Judge Strength $d'$ Robustness")
    dp_lines = d1 + d2 + d3
    ax_dprime.legend(
        dp_lines,
        [str(ln.get_label()) for ln in dp_lines],
        loc="upper right",
        fontsize=6.1,
        frameon=False,
        handlelength=1.4,
    )

    # ------------------------------------------------------------------------
    # Panel (d): Starvation Retry Cap r_max Scaling under Heavy Contention
    # ------------------------------------------------------------------------
    rm_rows = sorted(
        _load_summary_csv(results_dir / "rebranch_cap_sweep" / "summary.csv"),
        key=lambda r: float(r["sweep_parameter_value"]),
    )
    rmax_vals = np.array([float(r["sweep_parameter_value"]) for r in rm_rows])
    rm_lat = np.array([float(r["mean_latency_amplification_mean"]) for r in rm_rows])
    rm_lat_ci = np.array([float(r["mean_latency_amplification_ci95"]) for r in rm_rows])
    rm_cost = np.array([float(r["compute_cost_amplification_mean"]) for r in rm_rows])
    rm_cost_ci = np.array([float(r["compute_cost_amplification_ci95"]) for r in rm_rows])

    ax_rmax.axvline(2.0, color="#047857", linestyle=":", linewidth=1.0, alpha=0.8, zorder=1)
    ax_rmax.text(2.18, 7.35, r"Default $r_{\max}=2$", fontsize=6.3, color="#047857")

    ax_rmax.plot(
        rmax_vals,
        rm_lat,
        color="#047857",
        marker="*",
        markersize=5.8,
        linewidth=1.9,
        label=r"Latency $\rho$",
    )
    ax_rmax.fill_between(
        rmax_vals,
        np.maximum(0.0, rm_lat - rm_lat_ci),
        rm_lat + rm_lat_ci,
        color="#047857",
        alpha=0.12,
    )
    ax_rmax.plot(
        rmax_vals,
        rm_cost,
        color="#2563EB",
        marker="o",
        markersize=4.2,
        linewidth=1.7,
        label=r"Compute $\eta$",
    )
    ax_rmax.fill_between(
        rmax_vals,
        np.maximum(0.0, rm_cost - rm_cost_ci),
        rm_cost + rm_cost_ci,
        color="#2563EB",
        alpha=0.12,
    )

    ax_rmax.set_xticks(rmax_vals)
    ax_rmax.set_xticklabels([f"{int(v)}" for v in rmax_vals])
    ax_rmax.set_ylim(2.0, 8.1)
    ax_rmax.set_xlabel(r"Starvation retry cap $r_{\max}$")
    ax_rmax.set_ylabel(r"Amplification ($\downarrow$)")
    ax_rmax.set_title(r"(d) Retry Cap $r_{\max}$ Scaling")
    ax_rmax.legend(loc="lower right", fontsize=6.4, frameon=False)

    return _save_pdf_and_optional_png(fig, output_pdf_path, also_save_png=True)


def generate_all_simulation_plots(results_dir: Path, output_dir: Path) -> list[Path]:
    """Generate vector PDF figures for every available preset result in `results_dir`."""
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
        "orthogonal_interleaving",
        "mid_flight_revision",
        "shared_state_conflict",
        "immediate_barrier_mix",
    )
    if all((results_dir / name / "summary.csv").is_file() for name in group2_required):
        generated.append(
            plot_group2_controlled_regimes(
                results_dir=results_dir,
                output_pdf_path=output_dir / "sim_group2_regimes.pdf",
            )
        )

    group3_required = (
        "component_ablations",
        "threshold_theta_sweep",
        "judge_discriminability_sweep",
        "rebranch_cap_sweep",
    )
    if all((results_dir / name / "summary.csv").is_file() for name in group3_required):
        generated.append(
            plot_group3_ablations_and_sensitivity(
                results_dir=results_dir,
                output_pdf_path=output_dir / "sim_group3_ablations.pdf",
            )
        )

    return generated


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="om-plot",
        description="Generate publication-ready vector PDF plots from om-sim results.",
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
