"""Diagnostic matplotlib PNG charts and self-contained HTML dashboard renderer."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import matplotlib

matplotlib.use("Agg")

import matplotlib.patches as mpatches
import matplotlib.pyplot as plt
from jinja2 import Template

from om_eval.models import RunReport

BG_COLOR = "#0f172a"
PANEL_COLOR = "#1e293b"
GRID_COLOR = "#334155"
TEXT_COLOR = "#e2e8f0"
MUTED_COLOR = "#94a3b8"


def _apply_dark_style() -> None:
    plt.rcParams.update(
        {
            "figure.facecolor": BG_COLOR,
            "axes.facecolor": PANEL_COLOR,
            "axes.edgecolor": GRID_COLOR,
            "axes.labelcolor": TEXT_COLOR,
            "text.color": TEXT_COLOR,
            "xtick.color": MUTED_COLOR,
            "ytick.color": MUTED_COLOR,
            "grid.color": GRID_COLOR,
            "grid.alpha": 0.45,
            "font.family": "DejaVu Sans",
            "font.size": 9,
        }
    )


def render_all_charts(report: RunReport, charts_dir: Path) -> list[Path]:
    """Renders the 4 standard diagnostic PNG charts into `charts_dir`."""
    _apply_dark_style()
    charts_dir.mkdir(parents=True, exist_ok=True)
    outputs = [
        _plot_trajectory_swimlanes(report, charts_dir / "01_trajectory_swimlanes.png"),
        _plot_arbiter_calibration(report, charts_dir / "02_arbiter_calibration.png"),
        _plot_token_and_cache(report, charts_dir / "03_token_and_cache_economics.png"),
        _plot_latency_and_scorecard(report, charts_dir / "04_latency_and_scorecard.png"),
    ]
    return outputs


def _plot_trajectory_swimlanes(report: RunReport, out_path: Path) -> Path:
    candidates = [r for r in report.results if r.trajectories]
    if not candidates:
        fig, ax = plt.subplots(figsize=(10, 3), dpi=150)
        ax.text(0.5, 0.5, "No trajectory spans recorded.", ha="center", va="center", fontsize=11)
        ax.set_axis_off()
        fig.savefig(out_path, bbox_inches="tight")
        plt.close(fig)
        return out_path

    n = len(candidates)
    heights = [max(1.8, 0.48 * len(r.trajectories) + 0.9) for r in candidates]
    fig, axes = plt.subplots(
        n,
        1,
        figsize=(13.5, sum(heights)),
        dpi=150,
        gridspec_kw={"height_ratios": heights},
        squeeze=False,
    )
    fig.suptitle(
        f"Trajectory Execution Swimlanes  |  Run {report.manifest.run_id} ({report.manifest.git_sha})",
        fontsize=12,
        fontweight="bold",
        y=0.995,
    )

    for idx, res in enumerate(candidates):
        ax = axes[idx, 0]
        spans = res.trajectories
        y_labels: list[str] = []
        max_s = max(
            [
                (s.end_ms if s.end_ms is not None else res.metrics.wall_time_ms) / 1000.0
                for s in spans
            ]
            + [res.metrics.wall_time_ms / 1000.0, 1.0]
        )

        for y_idx, sp in enumerate(spans):
            start_s = sp.start_ms / 1000.0
            end_s = (sp.end_ms if sp.end_ms is not None else res.metrics.wall_time_ms) / 1000.0
            dur_s = max(0.08, end_s - start_s)

            if sp.actor.startswith("bot:"):
                color = "#0d9488"
                short_id = sp.actor.split(":", 1)[1][:10]
                label = f"Bot({short_id}) #{sp.turn_id}"
            elif sp.aborted:
                color = "#dc2626"
                label = f"FG #{sp.turn_id} [aborted]"
            elif sp.coalesced_into_turn_id is not None:
                color = "#d97706"
                label = f"FG #{sp.turn_id} -> #{sp.coalesced_into_turn_id}"
            else:
                color = "#2563eb"
                label = f"FG #{sp.turn_id}"
            y_labels.append(label)

            ax.barh(
                y_idx,
                dur_s,
                left=start_s,
                height=0.56,
                color=color,
                alpha=0.88,
                edgecolor="#0f172a",
            )

            if sp.first_token_ms is not None:
                ax.scatter(
                    sp.first_token_ms / 1000.0,
                    y_idx,
                    color="#ffffff",
                    edgecolor="#0f172a",
                    s=36,
                    zorder=5,
                )
            for sm in sp.send_marks_ms:
                ax.scatter(
                    sm / 1000.0,
                    y_idx,
                    marker="D",
                    color="#22c55e",
                    edgecolor="#0f172a",
                    s=44,
                    zorder=6,
                )
            for rm in sp.rebase_marks_ms:
                ax.scatter(
                    rm / 1000.0,
                    y_idx,
                    marker="X",
                    color="#f43f5e",
                    edgecolor="#ffffff",
                    s=64,
                    zorder=7,
                )
            for cm in sp.coalesce_absorb_marks_ms:
                ax.scatter(
                    cm / 1000.0,
                    y_idx,
                    marker="^",
                    color="#c084fc",
                    edgecolor="#0f172a",
                    s=54,
                    zorder=7,
                )

        for dec in res.arbiter_decisions:
            x = dec.t_ms / 1000.0
            if 0.0 <= x <= max_s * 1.05:
                lcolor = "#fbbf24" if dec.kind == "arrival" else "#38bdf8"
                ax.axvline(x, color=lcolor, linestyle=":", alpha=0.55, linewidth=1.0)

        status_badge = "PASS" if res.passed else "FAIL"
        ax.set_yticks(range(len(y_labels)))
        ax.set_yticklabels(y_labels, fontsize=8)
        ax.invert_yaxis()
        ax.set_xlim(0, max_s * 1.05)
        ax.grid(True, axis="x")
        ax.set_title(
            f"[{status_badge}] {res.full_id}  |  peak={res.metrics.max_in_flight_foreground}  "
            f"rebases={res.metrics.rebase_count}  arbiter={res.metrics.arbiter_decisions_count}  "
            f"wall={res.metrics.wall_time_ms / 1000.0:.2f}s",
            loc="left",
            fontsize=9.5,
            color="#4ade80" if res.passed else "#f87171",
            pad=5,
        )
        if idx == n - 1:
            ax.set_xlabel("Wall-clock time (seconds)")

    legend_handles = [
        mpatches.Patch(color="#2563eb", label="FG Active"),
        mpatches.Patch(color="#d97706", label="FG Coalesced"),
        mpatches.Patch(color="#dc2626", label="FG Aborted"),
        mpatches.Patch(color="#0d9488", label="Bot Turn"),
        plt.Line2D(
            [],
            [],
            marker="o",
            linestyle="None",
            color="#ffffff",
            markeredgecolor="#0f172a",
            label="First Token (TTFT)",
        ),
        plt.Line2D([], [], marker="D", linestyle="None", color="#22c55e", label="send() Flushed"),
        plt.Line2D([], [], marker="X", linestyle="None", color="#f43f5e", label="Rebase"),
        plt.Line2D(
            [], [], marker="^", linestyle="None", color="#c084fc", label="Coalesce Absorbed"
        ),
    ]
    fig.legend(
        handles=legend_handles,
        loc="lower center",
        ncol=4,
        frameon=False,
        fontsize=8.5,
        bbox_to_anchor=(0.5, -0.01),
    )
    fig.tight_layout(rect=(0, 0.03, 1, 0.975))
    fig.savefig(out_path, bbox_inches="tight")
    plt.close(fig)
    return out_path


def _plot_arbiter_calibration(report: RunReport, out_path: Path) -> Path:
    arr_pts: list[tuple[str, float, str, str]] = []
    val_pts: list[tuple[str, float, str, str]] = []
    arr_thresh = float(
        report.manifest.config.get("foreground", {}).get("arrival_conflict_threshold", 0.80)
    )
    val_thresh = float(
        report.manifest.config.get("foreground", {}).get("validation_conflict_threshold", 0.05)
    )

    for res in report.results:
        short = res.name[:24]
        for dec in res.arbiter_decisions:
            prob = dec.conflict_probability if dec.conflict_probability is not None else 1.02
            if dec.kind == "arrival":
                arr_pts.append((short, prob, dec.verdict, dec.tier))
                arr_thresh = dec.threshold
            else:
                val_pts.append((short, prob, dec.verdict, dec.tier))
                val_thresh = dec.threshold

    fig, (ax_arr, ax_val) = plt.subplots(1, 2, figsize=(13.5, 5.2), dpi=150)
    fig.suptitle(
        f"Two-Tier Commutativity Arbiter Calibration  |  Run {report.manifest.run_id}",
        fontsize=12,
        fontweight="bold",
    )

    verdict_colors = {
        "commute": "#22c55e",
        "coalesce": "#f59e0b",
        "conflict": "#ef4444",
    }

    for ax, pts, thresh, title in (
        (ax_arr, arr_pts, arr_thresh, f"Arrival Arbiter D_arr (theta_arr = {arr_thresh:.2f})"),
        (ax_val, val_pts, val_thresh, f"Validation Arbiter D_val (theta_val = {val_thresh:.2f})"),
    ):
        ax.set_title(title, fontsize=10, pad=8)
        ax.axhline(
            thresh, color="#f87171", linestyle="--", linewidth=1.3, label=f"Threshold {thresh:.2f}"
        )
        ax.set_ylim(-0.05, 1.12)
        ax.set_ylabel("Conflict Probability p (Tier-1 conflict plotted at 1.02)")
        ax.grid(True, axis="y")
        if not pts:
            ax.text(
                0.5,
                0.5,
                "No decisions recorded",
                transform=ax.transAxes,
                ha="center",
                va="center",
                color=MUTED_COLOR,
            )
            continue

        xs = list(range(len(pts)))
        for i, (_, prob, verdict, tier) in enumerate(pts):
            marker = "D" if tier == "tier1" else "o"
            col = verdict_colors.get(verdict, "#94a3b8")
            ax.scatter(i, prob, color=col, marker=marker, s=64, edgecolor="#0f172a", zorder=5)
            lbl = "T1" if tier == "tier1" else f"{prob:.2f}"
            ax.annotate(
                lbl, (i, prob), textcoords="offset points", xytext=(0, 7), ha="center", fontsize=7.5
            )

        ax.set_xticks(xs)
        ax.set_xticklabels([p[0] for p in pts], rotation=35, ha="right", fontsize=7.5)

    handles = [
        plt.Line2D([], [], marker="o", linestyle="None", color="#22c55e", label="Tier-2 Commute"),
        plt.Line2D([], [], marker="o", linestyle="None", color="#f59e0b", label="Tier-2 Coalesce"),
        plt.Line2D([], [], marker="o", linestyle="None", color="#ef4444", label="Tier-2 Conflict"),
        plt.Line2D(
            [],
            [],
            marker="D",
            linestyle="None",
            color="#ef4444",
            label="Tier-1 Structural Conflict",
        ),
    ]
    fig.legend(
        handles=handles,
        loc="lower center",
        ncol=4,
        frameon=False,
        fontsize=8.5,
        bbox_to_anchor=(0.5, -0.02),
    )
    fig.tight_layout(rect=(0, 0.04, 1, 0.94))
    fig.savefig(out_path, bbox_inches="tight")
    plt.close(fig)
    return out_path


def _plot_token_and_cache(report: RunReport, out_path: Path) -> Path:
    results = report.results
    fig, ax = plt.subplots(figsize=(13.5, 5.4), dpi=150)
    fig.suptitle(
        f"Token Economics & KV-Cache Efficiency  |  Run {report.manifest.run_id}",
        fontsize=12,
        fontweight="bold",
    )

    if not results:
        ax.text(0.5, 0.5, "No scenario results.", ha="center", va="center")
        ax.set_axis_off()
        fig.savefig(out_path, bbox_inches="tight")
        plt.close(fig)
        return out_path

    xs = list(range(len(results)))
    labels = [r.name[:26] for r in results]
    cached = [r.metrics.usage.cached_read_tokens / 1000.0 for r in results]
    uncached = [r.metrics.usage.input_tokens / 1000.0 for r in results]
    out_tok = [r.metrics.usage.output_tokens / 1000.0 for r in results]
    reas_tok = [r.metrics.usage.reasoning_tokens / 1000.0 for r in results]
    hit_pct = [r.metrics.usage.kv_cache_hit_ratio * 100.0 for r in results]

    b1 = [c + u for c, u in zip(cached, uncached, strict=True)]
    b2 = [x + o for x, o in zip(b1, out_tok, strict=True)]

    ax.bar(xs, cached, color="#10b981", label="Cached Input (k)")
    ax.bar(xs, uncached, bottom=cached, color="#3b82f6", label="Uncached Input (k)")
    ax.bar(xs, out_tok, bottom=b1, color="#6366f1", label="Output (k)")
    ax.bar(xs, reas_tok, bottom=b2, color="#a855f7", label="Reasoning (k)")
    ax.set_ylabel("Tokens (thousands)")
    ax.set_xticks(xs)
    ax.set_xticklabels(labels, rotation=32, ha="right", fontsize=8)
    ax.grid(True, axis="y")

    ax2 = ax.twinx()
    ax2.plot(xs, hit_pct, color="#fbbf24", marker="o", linewidth=2.0, label="KV Cache Hit %")
    ax2.set_ylim(0, 108)
    ax2.set_ylabel("KV Prefix Cache Hit Rate (%)", color="#fbbf24")
    ax2.tick_params(axis="y", colors="#fbbf24")
    for x, pct in zip(xs, hit_pct, strict=True):
        ax2.annotate(
            f"{pct:.0f}%",
            (x, pct),
            textcoords="offset points",
            xytext=(0, 7),
            ha="center",
            fontsize=8,
            color="#fde68a",
        )

    h1, l1 = ax.get_legend_handles_labels()
    h2, l2 = ax2.get_legend_handles_labels()
    ax.legend(h1 + h2, l1 + l2, loc="upper left", frameon=False, ncol=5, fontsize=8.5)
    fig.subplots_adjust(left=0.22, right=0.98, top=0.90, bottom=0.11, wspace=0.18)
    fig.savefig(out_path, bbox_inches="tight")
    plt.close(fig)
    return out_path


def _plot_latency_and_scorecard(report: RunReport, out_path: Path) -> Path:
    results = report.results
    fig, (ax_lat, ax_tbl) = plt.subplots(
        1,
        2,
        figsize=(15.5, max(5.0, 0.48 * len(results) + 1.8)),
        dpi=150,
        gridspec_kw={"width_ratios": [1.15, 1.15], "wspace": 0.16},
    )
    fig.suptitle(
        f"Latency Breakdown & Invariant Scorecard  |  {report.passed_count}/{len(results)} Passed",
        fontsize=12,
        fontweight="bold",
    )

    ys = list(range(len(results)))
    labels = [f"[{'PASS' if r.passed else 'FAIL'}] {r.name[:26]}" for r in results]
    walls = [r.metrics.wall_time_ms / 1000.0 for r in results]
    ttfts = [(r.metrics.usage.avg_ttft_ms or 0.0) / 1000.0 for r in results]
    colors = ["#22c55e" if r.passed else "#ef4444" for r in results]

    ax_lat.barh(ys, walls, color=colors, alpha=0.82, height=0.58, label="Scenario Wall Time (s)")
    ax_lat.barh(ys, ttfts, color="#38bdf8", alpha=0.95, height=0.28, label="Avg Infer TTFT (s)")
    ax_lat.set_yticks(ys)
    ax_lat.set_yticklabels(labels, fontsize=8)
    ax_lat.invert_yaxis()
    ax_lat.set_xlim(0, max(walls + [1.0]) * 1.28)
    ax_lat.set_xlabel("Seconds")
    ax_lat.grid(True, axis="x")
    ax_lat.legend(loc="lower right", frameon=False, fontsize=8.5)
    for y, w, r in zip(ys, walls, results, strict=True):
        ax_lat.text(
            w + max(walls + [1.0]) * 0.02,
            y,
            f"{w:.1f}s (r={r.metrics.rebase_count})",
            va="center",
            fontsize=7.5,
        )

    ax_tbl.set_axis_off()
    col_labels = ["Scenario", "Inv", "Peak", "Calls", "Cache%", "Reb"]
    col_widths = [0.40, 0.12, 0.11, 0.11, 0.14, 0.12]
    rows = []
    cell_colors = []
    for r in results:
        inv_ok = sum(1 for c in r.invariants if c.passed)
        inv_tot = len(r.invariants)
        rows.append(
            [
                r.name[:26],
                f"{inv_ok}/{inv_tot}",
                str(r.metrics.max_in_flight_foreground),
                str(r.metrics.usage.calls),
                f"{r.metrics.usage.kv_cache_hit_ratio * 100.0:.0f}%",
                str(r.metrics.rebase_count),
            ]
        )
        bg = "#14532d" if r.passed else "#7f1d1d"
        cell_colors.append([PANEL_COLOR, bg, PANEL_COLOR, PANEL_COLOR, PANEL_COLOR, PANEL_COLOR])

    if rows:
        tbl = ax_tbl.table(
            cellText=rows,
            colLabels=col_labels,
            colWidths=col_widths,
            cellColours=cell_colors,
            colColours=["#334155"] * len(col_labels),
            loc="center",
            cellLoc="center",
        )
        tbl.auto_set_font_size(False)
        tbl.set_fontsize(8)
        tbl.scale(1.0, 1.35)
        for (row_idx, col_idx), cell in tbl.get_celld().items():
            cell.set_edgecolor(GRID_COLOR)
            cell.set_text_props(color=TEXT_COLOR)
            if col_idx == 0 and row_idx > 0:
                cell.set_text_props(ha="left", color=TEXT_COLOR)

    fig.subplots_adjust(left=0.22, right=0.98, top=0.90, bottom=0.11, wspace=0.18)
    fig.savefig(out_path, bbox_inches="tight")
    plt.close(fig)
    return out_path


def render_baseline_diff_chart(diff_rows: list[dict[str, Any]], out_path: Path) -> Path:
    """Renders `05_baseline_diff.png` comparing current vs baseline latency, cache hit, and rebases."""
    _apply_dark_style()
    fig, (ax1, ax2) = plt.subplots(
        1, 2, figsize=(13.5, max(4.2, 0.45 * len(diff_rows) + 1.8)), dpi=150
    )
    fig.suptitle("Baseline Regression Delta (Current vs Baseline)", fontsize=12, fontweight="bold")

    ys = list(range(len(diff_rows)))
    labels = [r["scenario"][:28] for r in diff_rows]
    lat_deltas = [r["wall_delta_pct"] for r in diff_rows]
    cache_deltas = [r["cache_delta_pp"] for r in diff_rows]

    c1 = ["#22c55e" if d <= 5.0 else "#f59e0b" if d <= 20.0 else "#ef4444" for d in lat_deltas]
    ax1.barh(ys, lat_deltas, color=c1, height=0.58)
    ax1.axvline(0.0, color=TEXT_COLOR, linewidth=0.9)
    ax1.set_yticks(ys)
    ax1.set_yticklabels(labels, fontsize=8)
    ax1.invert_yaxis()
    ax1.set_xlabel("Wall Time Delta (%)  [negative = faster]")
    ax1.grid(True, axis="x")

    c2 = ["#22c55e" if d >= -3.0 else "#ef4444" for d in cache_deltas]
    ax2.barh(ys, cache_deltas, color=c2, height=0.58)
    ax2.axvline(0.0, color=TEXT_COLOR, linewidth=0.9)
    ax2.set_yticks(ys)
    ax2.set_yticklabels(["" for _ in ys])
    ax2.invert_yaxis()
    ax2.set_xlabel("KV Cache Hit Rate Delta (percentage points)")
    ax2.grid(True, axis="x")

    fig.tight_layout(rect=(0, 0, 1, 0.93))
    fig.savefig(out_path, bbox_inches="tight")
    plt.close(fig)
    return out_path


_HTML_TEMPLATE = Template(
    """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<title>O-Machine Live E2E Eval Report — {{ report.manifest.run_id }}</title>
<style>
  body { font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; background: #0f172a; color: #e2e8f0; margin: 0; padding: 24px 32px; line-height: 1.5; }
  h1, h2, h3 { color: #f8fafc; margin-top: 0; }
  .meta { color: #94a3b8; font-size: 0.9rem; margin-bottom: 20px; }
  .kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 12px; margin-bottom: 24px; }
  .kpi { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 14px 16px; }
  .kpi .label { color: #94a3b8; font-size: 0.78rem; text-transform: uppercase; letter-spacing: 0.05em; }
  .kpi .val { font-size: 1.5rem; font-weight: 700; margin-top: 4px; }
  .pass { color: #4ade80; } .fail { color: #f87171; } .warn { color: #fbbf24; }
  .charts { display: grid; grid-template-columns: 1fr; gap: 18px; margin-bottom: 28px; }
  .chart-card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 14px; }
  .chart-card img { width: 100%; height: auto; border-radius: 6px; display: block; }
  details.scenario { background: #1e293b; border: 1px solid #334155; border-radius: 10px; margin-bottom: 14px; padding: 14px 18px; }
  details.scenario summary { cursor: pointer; font-weight: 600; font-size: 1.02rem; display: flex; justify-content: space-between; align-items: center; }
  .badge { display: inline-block; padding: 2px 9px; border-radius: 999px; font-size: 0.75rem; font-weight: 700; margin-right: 8px; }
  .badge-pass { background: #14532d; color: #86efac; }
  .badge-fail { background: #7f1d1d; color: #fca5a5; }
  .badge-obs { background: #334155; color: #e2e8f0; margin: 3px 4px 3px 0; font-weight: 500; }
  .badge-obs-warn { background: #78350f; color: #fde68a; }
  table { width: 100%; border-collapse: collapse; margin: 10px 0 14px; font-size: 0.86rem; }
  th, td { border: 1px solid #334155; padding: 6px 10px; text-align: left; vertical-align: top; }
  th { background: #0f172a; color: #cbd5e1; }
  pre { background: #0b1120; border: 1px solid #1e293b; border-radius: 6px; padding: 10px; white-space: pre-wrap; word-break: break-word; font-size: 0.82rem; max-height: 280px; overflow-y: auto; }
  a { color: #38bdf8; }
</style>
</head>
<body>
  <h1>O-Machine Live E2E Evaluation Dashboard</h1>
  <div class="meta">
    Run <strong>{{ report.manifest.run_id }}</strong> ·
    Commit <code>{{ report.manifest.git_sha }}{% if report.manifest.git_dirty %}-dirty{% endif %}</code> ·
    Storage <code>{{ report.manifest.config.server.storage }}</code> ·
    Model <code>{{ report.manifest.config.oracle.default_model }}</code> ·
    Arbiter <code>{{ report.manifest.config.oracle.arbiter_model }}</code> ·
    Wall <strong>{{ "%.1f"|format(report.manifest.total_wall_time_s) }}s</strong>
  </div>

  <div class="kpis">
    <div class="kpi"><div class="label">Scenarios Passed</div><div class="val {% if report.all_passed %}pass{% else %}fail{% endif %}">{{ report.passed_count }} / {{ report.results|length }}</div></div>
    <div class="kpi"><div class="label">Total LLM Calls</div><div class="val">{{ total_calls }}</div></div>
    <div class="kpi"><div class="label">Total Tokens</div><div class="val">{{ "{:,}".format(total_tokens) }}</div></div>
    <div class="kpi"><div class="label">Avg KV Cache Hit</div><div class="val">{{ "%.1f"|format(avg_cache_pct) }}%</div></div>
    <div class="kpi"><div class="label">Total Rebases</div><div class="val">{{ total_rebases }}</div></div>
    <div class="kpi"><div class="label">Arbiter Decisions</div><div class="val">{{ total_arbiter }}</div></div>
  </div>

  <h2>Diagnostic Charts</h2>
  <div class="charts">
    {% for chart_rel in chart_files %}
    <div class="chart-card"><img src="{{ chart_rel }}" alt="{{ chart_rel }}"/></div>
    {% endfor %}
  </div>

  <h2>Scenario Details ({{ report.results|length }})</h2>
  {% for r in report.results %}
  <details class="scenario" {% if not r.passed %}open{% endif %}>
    <summary>
      <span>
        <span class="badge {% if r.passed %}badge-pass{% else %}badge-fail{% endif %}">{% if r.passed %}PASS{% else %}FAIL{% endif %}</span>
        {{ r.full_id }}
      </span>
      <span style="color:#94a3b8;font-size:0.84rem;font-weight:400;">
        wall={{ "%.1f"|format(r.metrics.wall_time_ms / 1000.0) }}s · peak={{ r.metrics.max_in_flight_foreground }} · calls={{ r.metrics.usage.calls }} · cache={{ "%.0f"|format(r.metrics.usage.kv_cache_hit_ratio * 100.0) }}% · rebases={{ r.metrics.rebase_count }}
      </span>
    </summary>
    <p style="color:#cbd5e1;font-size:0.9rem;">{{ r.description }}</p>
    {% if r.error %}<pre class="fail">Scenario Exception: {{ r.error }}</pre>{% endif %}

    <h3>Hard Invariants (Bug Redlines)</h3>
    <table>
      <tr><th>Invariant</th><th>Status</th><th>Detail</th></tr>
      {% for inv in r.invariants %}
      <tr>
        <td><code>{{ inv.name }}</code></td>
        <td class="{% if inv.passed %}pass{% else %}fail{% endif %}"><strong>{% if inv.passed %}PASS{% else %}FAIL{% endif %}</strong></td>
        <td>{{ inv.detail }}</td>
      </tr>
      {% endfor %}
    </table>

    <h3>Diagnostic Observations (Non-Failing Telemetry)</h3>
    <div>
      {% for ob in r.observations %}
      <span class="badge badge-obs {% if ob.status == 'warn' %}badge-obs-warn{% endif %}">
        {{ ob.name }}={{ ob.value }}{% if ob.unit %} {{ ob.unit }}{% endif %}{% if ob.note %} ({{ ob.note }}){% endif %}
      </span>
      {% endfor %}
    </div>

    {% if r.arbiter_decisions %}
    <h3 style="margin-top:14px;">Arbiter Decisions ({{ r.arbiter_decisions|length }})</h3>
    <table>
      <tr><th>t (s)</th><th>Kind</th><th>Tier</th><th>Verdict</th><th>p / Threshold</th><th>Reason</th></tr>
      {% for d in r.arbiter_decisions %}
      <tr>
        <td>{{ "%.2f"|format(d.t_ms / 1000.0) }}</td>
        <td><code>{{ d.kind }}</code></td>
        <td><code>{{ d.tier }}</code></td>
        <td><strong>{{ d.verdict }}</strong></td>
        <td>{% if d.conflict_probability is not none %}{{ "%.3f"|format(d.conflict_probability) }}{% else %}Tier-1{% endif %} / {{ "%.2f"|format(d.threshold) }}</td>
        <td>{{ d.reason }}</td>
      </tr>
      {% endfor %}
    </table>
    {% endif %}

    {% if r.exchanges %}
    <h3 style="margin-top:14px;">Exchanges &amp; Replies</h3>
    {% for ex in r.exchanges %}
    <div style="margin-bottom:10px;">
      <div style="font-size:0.84rem;color:#94a3b8;">
        <strong>{{ ex.label }}</strong> · source=<code>{{ ex.source_id }}</code> · priority=<code>{{ ex.priority }}</code>
        {% if ex.bound_turn_id %} · turn=#{{ ex.bound_turn_id }}{% endif %}
        {% if ex.latency_ms is not none %} · latency={{ "%.2f"|format(ex.latency_ms / 1000.0) }}s{% endif %}
        {% if ex.reply_to %} · reply_to=#{{ ex.reply_to }}{% endif %}
      </div>
      <pre><strong>Prompt:</strong> {{ ex.prompt }}

<strong>Reply ({{ ex.combined_reply|length }} chars):</strong>
{{ ex.combined_reply or "(empty)" }}</pre>
    </div>
    {% endfor %}
    {% endif %}

    {% if r.artifact_subdir %}
    <div style="font-size:0.82rem;color:#94a3b8;">
      Raw artifacts:
      <a href="{{ r.artifact_subdir }}/oms.log">oms.log</a> ·
      <a href="{{ r.artifact_subdir }}/signals.jsonl">signals.jsonl</a> ·
      <a href="{{ r.artifact_subdir }}/traces.json">traces.json</a> ·
      <a href="{{ r.artifact_subdir }}/usage.json">usage.json</a> ·
      <a href="{{ r.artifact_subdir }}/events.json">events.json</a>
    </div>
    {% endif %}
  </details>
  {% endfor %}
</body>
</html>
"""
)


def render_html_report(report: RunReport, run_dir: Path, chart_paths: list[Path]) -> Path:
    """Writes a self-contained HTML dashboard (`report.html`) linking all charts and raw logs."""
    total_calls = sum(r.metrics.usage.calls for r in report.results)
    total_tokens = sum(r.metrics.usage.total_tokens for r in report.results)
    total_in = sum(r.metrics.usage.total_input_tokens for r in report.results)
    total_cached = sum(r.metrics.usage.cached_read_tokens for r in report.results)
    avg_cache_pct = (total_cached / total_in * 100.0) if total_in > 0 else 0.0
    total_rebases = sum(r.metrics.rebase_count for r in report.results)
    total_arbiter = sum(r.metrics.arbiter_decisions_count for r in report.results)
    chart_rels = [str(p.relative_to(run_dir)) for p in chart_paths if p.exists()]

    html = _HTML_TEMPLATE.render(
        report=report,
        chart_files=chart_rels,
        total_calls=total_calls,
        total_tokens=total_tokens,
        avg_cache_pct=avg_cache_pct,
        total_rebases=total_rebases,
        total_arbiter=total_arbiter,
    )
    out = run_dir / "report.html"
    out.write_text(html, encoding="utf-8")
    return out
