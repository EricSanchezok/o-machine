"""Publication-styled vector PDF figure generators for Section 5 simulation results.

Reads standardized `summary.csv` files written by `om-sim` and emits crisp, colorblind-safe
vector PDF figures sized cleanly for single-column 10pt RLC manuscripts (width ~ 6.0 in).
"""

from __future__ import annotations

import argparse
import csv
from collections import defaultdict
from pathlib import Path
from typing import Any

import matplotlib
import matplotlib.pyplot as plt
import numpy as np

matplotlib.use("Agg")

STRATEGY_DISPLAY_NAMES: dict[str, str] = {
    "intra_session_queueing": "Intra-session queueing",
    "preemption": "Preemption",
    "step_boundary_steering": "Step-boundary steering",
    "forked_sessions": "Forked sessions",
    "buffered_strict_occ": "Buffered strict OCC",
    "staged_commutative": "Ours (Staged Commutative)",
}

STRATEGY_COLORS: dict[str, str] = {
    "intra_session_queueing": "#6B7280",
    "preemption": "#D97706",
    "step_boundary_steering": "#B45309",
    "forked_sessions": "#DC2626",
    "buffered_strict_occ": "#2563EB",
    "staged_commutative": "#059669",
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
            "font.size": 9.0,
            "axes.titlesize": 9.5,
            "axes.labelsize": 9.0,
            "legend.fontsize": 7.8,
            "xtick.labelsize": 8.2,
            "ytick.labelsize": 8.2,
            "axes.spines.top": False,
            "axes.spines.right": False,
            "axes.grid": True,
            "grid.alpha": 0.25,
            "grid.linestyle": "--",
            "pdf.fonttype": 42,
            "ps.fonttype": 42,
        }
    )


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

    fig, axes = plt.subplots(1, 2, figsize=(6.2, 2.55), constrained_layout=True)
    panel_specs = [
        (axes[0], left_metric_prefix, left_y_label),
        (axes[1], right_metric_prefix, right_y_label),
    ]

    ordered_keys = [k for k in STRATEGY_DISPLAY_NAMES if k in grouped] + [
        k for k in grouped if k not in STRATEGY_DISPLAY_NAMES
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
    fig.suptitle(title, y=1.22, fontsize=10.0)

    output_pdf_path.parent.mkdir(parents=True, exist_ok=True)
    fig.savefig(output_pdf_path, bbox_inches="tight")
    plt.close(fig)
    return output_pdf_path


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
        thetas, lat_amp, color="#059669", marker="*", linewidth=1.8, label=r"Latency $\rho$"
    )
    axes[1].set_xlabel(r"Fail-closed threshold $\theta$")
    axes[1].set_ylabel("Amplification ratio")
    axes[1].set_title("Efficiency vs. Threshold")
    axes[1].legend(frameon=False)

    output_pdf_path.parent.mkdir(parents=True, exist_ok=True)
    fig.savefig(output_pdf_path, bbox_inches="tight")
    plt.close(fig)
    return output_pdf_path


def generate_all_simulation_plots(results_dir: Path, output_dir: Path) -> list[Path]:
    """Generate vector PDF figures for every available preset result in `results_dir`."""
    generated: list[Path] = []

    regime_specs = [
        (
            "orthogonal_interleaving",
            "sim_regime1_orthogonal.pdf",
            "Long-task step count",
            "mean_latency_amplification",
            r"Latency amplification $\rho$",
            "compute_cost_amplification",
            r"Compute amplification $\eta$",
            "Regime 1: Orthogonal Interleaving",
        ),
        (
            "mid_flight_revision",
            "sim_regime2_revision.pdf",
            r"Revision progress fraction $f$",
            "leaked_effect_count",
            r"Leaked effects $|\mathcal{A}_{\mathrm{leak}}|$",
            "serializability_violation_rate",
            r"Violation rate $\varepsilon_{\mathrm{incons}}$",
            "Regime 2: Mid-Flight Revision and Retraction",
        ),
        (
            "shared_state_conflict",
            "sim_regime3_conflict.pdf",
            r"Pairwise conflict probability $p_{\mathrm{conf}}$",
            "mean_latency_amplification",
            r"Latency amplification $\rho$",
            "compute_cost_amplification",
            r"Compute amplification $\eta$",
            "Regime 3: Shared-State Conflict Streams",
        ),
        (
            "immediate_barrier_mix",
            "sim_regime4_immediate.pdf",
            r"Immediate write fraction $p_{\mathrm{imm}}$",
            "mean_latency_amplification",
            r"Latency amplification $\rho$",
            "compute_cost_amplification",
            r"Compute amplification $\eta$",
            "Regime 4: Immediate-Barrier Streams",
        ),
    ]

    for exp_name, filename, xlabel, left_m, left_y, right_m, right_y, title in regime_specs:
        summary_path = results_dir / exp_name / "summary.csv"
        if summary_path.is_file():
            generated.append(
                plot_sweep_two_panel(
                    summary_csv_path=summary_path,
                    output_pdf_path=output_dir / filename,
                    x_label=xlabel,
                    left_metric_prefix=left_m,
                    left_y_label=left_y,
                    right_metric_prefix=right_m,
                    right_y_label=right_y,
                    title=title,
                )
            )

    theta_summary = results_dir / "threshold_theta_sweep" / "summary.csv"
    if theta_summary.is_file():
        generated.append(
            plot_theta_pareto_curve(
                summary_csv_path=theta_summary,
                output_pdf_path=output_dir / "sim_ablation_theta.pdf",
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
