"""CLI entrypoint for `om-eval` (`list`, `run`, `compare`, `report`)."""

from __future__ import annotations

import argparse
import asyncio
import sys
from pathlib import Path
from typing import Any

from om_eval.config import DEFAULT_CONFIG_PATH, load_config
from om_eval.plotting import render_all_charts, render_baseline_diff_chart, render_html_report
from om_eval.registry import list_scenarios
from om_eval.runner import compare_reports, execute_run, load_report


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="om-eval",
        description="Manual live E2E regression, concurrency verification, and visualization harness for O-Machine.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_list = sub.add_parser("list", help="List available live E2E suites and scenarios.")
    p_list.add_argument("--suite", action="append", help="Filter by suite name (repeatable).")
    p_list.add_argument("--tag", action="append", help="Filter by tag (repeatable).")

    p_run = sub.add_parser("run", help="Run live E2E scenarios against isolated oms sandboxes.")
    p_run.add_argument(
        "--config",
        type=Path,
        default=DEFAULT_CONFIG_PATH,
        help="Path to TOML config file (default: evals/default.toml).",
    )
    p_run.add_argument("--suite", action="append", help="Run only specified suite(s) (repeatable).")
    p_run.add_argument(
        "--scenario",
        action="append",
        help="Run only specified scenario name or suite/name (repeatable).",
    )
    p_run.add_argument("--tag", action="append", help="Filter scenarios by tag (repeatable).")
    p_run.add_argument("--runs", type=int, help="Override trial repetitions per scenario.")
    p_run.add_argument("--jobs", type=int, help="Override max parallel isolated sandboxes.")
    p_run.add_argument(
        "--storage",
        choices=("sqlite_fs", "in_memory"),
        help="Override storage backend declared in config.",
    )
    p_run.add_argument(
        "--compare",
        type=Path,
        help="Optional baseline metrics.json or run directory to diff against.",
    )

    p_cmp = sub.add_parser(
        "compare", help="Compare two saved run directories or metrics.json files."
    )
    p_cmp.add_argument("baseline", type=Path, help="Baseline run directory or metrics.json.")
    p_cmp.add_argument("current", type=Path, help="Current run directory or metrics.json.")
    p_cmp.add_argument(
        "--chart-out",
        type=Path,
        help="Optional output PNG path for 05_baseline_diff.png.",
    )

    p_rep = sub.add_parser(
        "report",
        help="Re-render charts and report.html purely from a saved run directory (0 LLM calls).",
    )
    p_rep.add_argument("run_dir", type=Path, help="Existing evals/runs/<run_id> directory.")

    return parser


def _cmd_list(args: argparse.Namespace) -> int:
    specs = list_scenarios(suites=args.suite, tags=args.tag)
    if not specs:
        print("No scenarios matched.")
        return 1
    print(f"{'SCENARIO':<52} {'TAGS':<28} DESCRIPTION")
    print("-" * 115)
    for spec in specs:
        tags = ",".join(spec.tags)
        print(f"{spec.full_name:<52} {tags:<28} {spec.description}")
    print(f"\nTotal: {len(specs)} scenario(s).")
    return 0


def _cmd_run(args: argparse.Namespace) -> int:
    cfg = load_config(args.config)
    overrides: dict[str, Any] = {}
    if args.runs is not None:
        overrides.setdefault("run", {})["runs"] = args.runs
    if args.jobs is not None:
        overrides.setdefault("run", {})["max_parallel_scenarios"] = args.jobs
    if args.storage is not None:
        overrides.setdefault("server", {})["storage"] = args.storage
    cfg = cfg.with_overrides(overrides)

    specs = list_scenarios(suites=args.suite, names=args.scenario, tags=args.tag)
    if not specs:
        print("No scenarios matched the given filters.", file=sys.stderr)
        return 2

    print(
        f"Running {len(specs)} scenario(s) x {cfg.run.runs} trial(s) "
        f"[jobs={cfg.run.max_parallel_scenarios}, storage={cfg.server.storage}, "
        f"model={cfg.oracle.default_model}, arbiter={cfg.oracle.arbiter_model}]",
        flush=True,
    )
    report, run_dir = asyncio.run(execute_run(cfg, specs, baseline_path=args.compare))

    print("\n=== O-Machine Live E2E Summary ===")
    print(
        f"Passed : {report.passed_count}/{len(report.results)}  (wall: {report.manifest.total_wall_time_s:.1f}s)"
    )
    print(f"Report : {run_dir / 'report.html'}")
    print(f"Metrics: {run_dir / 'metrics.json'}")
    print(f"Charts : {run_dir / 'charts'}")
    if not report.all_passed:
        print("\nFailed scenarios:")
        for res in report.results:
            if not res.passed:
                failed_inv = [c.name for c in res.invariants if not c.passed]
                print(f"  - {res.full_id}: {', '.join(failed_inv) or res.error}")
        return 1
    return 0


def _cmd_compare(args: argparse.Namespace) -> int:
    base = load_report(args.baseline)
    cur = load_report(args.current)
    rows = compare_reports(base, cur)
    if not rows:
        print("No overlapping scenarios found between baseline and current reports.")
        return 1
    print(f"{'SCENARIO':<46} {'BASE':<6} {'CUR':<6} {'WALL Δ%':>9} {'CACHE Δpp':>10} {'REB Δ':>7}")
    print("-" * 92)
    regressions = 0
    for row in rows:
        b_s = "PASS" if row["baseline_passed"] else "FAIL"
        c_s = "PASS" if row["current_passed"] else "FAIL"
        if row["regression"]:
            regressions += 1
        print(
            f"{row['scenario']:<46} {b_s:<6} {c_s:<6} "
            f"{row['wall_delta_pct']:>+8.1f}% {row['cache_delta_pp']:>+9.1f}pp {row['rebase_delta']:>+7d}"
        )
    if args.chart_out:
        render_baseline_diff_chart(rows, args.chart_out)
        print(f"\nSaved diff chart: {args.chart_out}")
    return 1 if regressions > 0 else 0


def _cmd_report(args: argparse.Namespace) -> int:
    run_dir: Path = args.run_dir.resolve()
    report = load_report(run_dir)
    charts = render_all_charts(report, run_dir / "charts")
    html = render_html_report(report, run_dir, charts)
    print(f"Re-rendered {len(charts)} charts and {html}")
    return 0


def main(argv: list[str] | None = None) -> None:
    parser = _build_parser()
    args = parser.parse_args(argv)
    if args.command == "list":
        code = _cmd_list(args)
    elif args.command == "run":
        code = _cmd_run(args)
    elif args.command == "compare":
        code = _cmd_compare(args)
    elif args.command == "report":
        code = _cmd_report(args)
    else:
        code = 2
    raise SystemExit(code)


if __name__ == "__main__":
    main()
