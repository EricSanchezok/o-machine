"""Bounded parallel live E2E scenario runner, artifact writer, and baseline comparator."""

from __future__ import annotations

import asyncio
import datetime as dt
import json
import platform
import subprocess
import time
import traceback
from pathlib import Path
from typing import Any

from om_eval.config import REPO_ROOT, EvalConfig
from om_eval.grading import build_default_observations, evaluate_universal_invariants
from om_eval.models import (
    InvariantCheck,
    RunManifest,
    RunReport,
    ScenarioMetrics,
    ScenarioResult,
)
from om_eval.plotting import render_all_charts, render_baseline_diff_chart, render_html_report
from om_eval.registry import EvalContext, ScenarioSpec
from om_eval.sandbox import OmsSandbox
from om_eval.telemetry import (
    build_scenario_metrics,
    extract_arbiter_decisions,
    reconstruct_trajectories,
    write_json,
)


def _git_metadata() -> tuple[str, bool]:
    try:
        sha = (
            subprocess.check_output(
                ["git", "rev-parse", "--short=8", "HEAD"], cwd=REPO_ROOT, stderr=subprocess.DEVNULL
            )
            .decode()
            .strip()
        )
        dirty = bool(
            subprocess.check_output(
                ["git", "status", "--porcelain"], cwd=REPO_ROOT, stderr=subprocess.DEVNULL
            )
            .decode()
            .strip()
        )
        return sha or "unknown", dirty
    except Exception:
        return "unknown", False


def _binary_version(path: Path) -> str:
    try:
        return (
            subprocess.check_output([str(path), "--version"], stderr=subprocess.STDOUT, timeout=5)
            .decode(errors="replace")
            .strip()
        )
    except Exception:
        return str(path)


async def _run_single_trial(
    spec: ScenarioSpec,
    base_cfg: EvalConfig,
    run_dir: Path,
    trial: int,
) -> ScenarioResult:
    cfg = base_cfg.with_overrides(spec.config_overrides)
    subdir_name = (
        f"{spec.suite}__{spec.name}" if trial == 1 else f"{spec.suite}__{spec.name}__r{trial}"
    )
    artifact_rel = f"scenarios/{subdir_name}"
    artifact_dir = run_dir / artifact_rel
    artifact_dir.mkdir(parents=True, exist_ok=True)

    sandbox = OmsSandbox(cfg, artifact_dir)
    t0_mono = time.monotonic()
    t0_epoch_ms = int(time.time() * 1000)

    try:
        await sandbox.start()
        ctx = EvalContext(cfg=cfg, sandbox=sandbox, artifact_dir=artifact_dir)
        outcome = await asyncio.wait_for(
            spec.fn(ctx),
            timeout=float(cfg.run.scenario_timeout_secs),
        )
        final_status = await sandbox.wait_idle(wait_bots=outcome.wait_bots_on_settle)

        assert sandbox.control is not None and sandbox.signals is not None
        traces = await sandbox.control.trace_list(limit=1000)
        usage_records = await sandbox.control.usage_list(limit=1000)
        usage_summary = await sandbox.control.usage_summary()
        fg_events = await sandbox.control.event_list(timeline="foreground", limit=500)

        # Snapshot raw telemetry artifacts for zero-cost post-mortem inspection.
        sandbox.signals.write_jsonl(artifact_dir / "signals.jsonl")
        write_json(artifact_dir / "traces.json", traces)
        write_json(
            artifact_dir / "usage.json", {"summary": usage_summary, "records": usage_records}
        )
        write_json(artifact_dir / "events.json", fg_events)

        channel_events_by_client: dict[str, list[dict[str, Any]]] = {}
        for dc in sandbox._data_clients:
            channel_events_by_client.setdefault(dc.source_id, []).extend(dc.observed_events)

        wall_ms = (time.monotonic() - t0_mono) * 1000.0
        spans = reconstruct_trajectories(sandbox.signals.records)
        arbiter_decisions, arbiter_fallbacks = extract_arbiter_decisions(traces, t0_epoch_ms)
        metrics = build_scenario_metrics(
            wall_time_ms=wall_ms,
            spans=spans,
            arbiter_decisions=arbiter_decisions,
            arbiter_fallbacks=arbiter_fallbacks,
            traces=traces,
            usage_records=usage_records,
            extra=outcome.extra_metrics,
        )

        # Stop oms cleanly before inspecting final oms.log so no panic on shutdown goes unnoticed.
        await sandbox.close()
        oms_log = sandbox.read_log_text()

        invariants = evaluate_universal_invariants(
            cfg=cfg,
            oms_log=oms_log,
            final_status=final_status,
            metrics=metrics,
            channel_events_by_client=channel_events_by_client,
            allow_stream_errors=outcome.allow_stream_errors,
        )
        invariants.extend(outcome.invariants)
        observations = build_default_observations(metrics, arbiter_decisions)
        observations.extend(outcome.observations)

        if outcome.post_grade is not None:
            post_inv, post_obs = outcome.post_grade(spans, arbiter_decisions, metrics)
            invariants.extend(post_inv)
            observations.extend(post_obs)

        passed = all(c.passed for c in invariants)
        result = ScenarioResult(
            suite=spec.suite,
            name=spec.name,
            trial=trial,
            description=spec.description,
            tags=list(spec.tags),
            passed=passed,
            invariants=invariants,
            observations=observations,
            exchanges=outcome.exchanges,
            trajectories=spans,
            arbiter_decisions=arbiter_decisions,
            metrics=metrics,
            artifact_subdir=artifact_rel,
        )
        write_json(artifact_dir / "transcript.json", result.model_dump())
        return result
    except Exception as exc:
        wall_ms = (time.monotonic() - t0_mono) * 1000.0
        tb = traceback.format_exc()
        (artifact_dir / "exception.txt").write_text(tb, encoding="utf-8")
        try:
            if sandbox.signals is not None:
                sandbox.signals.write_jsonl(artifact_dir / "signals.jsonl")
        except Exception:
            pass
        await sandbox.close()
        return ScenarioResult(
            suite=spec.suite,
            name=spec.name,
            trial=trial,
            description=spec.description,
            tags=list(spec.tags),
            passed=False,
            error=f"{type(exc).__name__}: {exc}",
            invariants=[
                InvariantCheck(
                    name="scenario_completed_without_exception",
                    passed=False,
                    detail=f"{type(exc).__name__}: {exc}",
                )
            ],
            metrics=ScenarioMetrics(wall_time_ms=round(wall_ms, 2)),
            artifact_subdir=artifact_rel,
        )


async def execute_run(
    cfg: EvalConfig,
    specs: list[ScenarioSpec],
    *,
    output_base_dir: Path | None = None,
    baseline_path: Path | None = None,
) -> tuple[RunReport, Path]:
    """Runs all selected scenarios across isolated sandboxes, writes artifacts, charts, and HTML."""
    cfg.require_api_key()
    oms_bin = cfg.resolve_binary("oms")
    om_bin = cfg.resolve_binary("om")

    started_utc = dt.datetime.now(dt.UTC)
    git_sha, git_dirty = _git_metadata()
    run_id = f"{started_utc.strftime('%Y%m%d_%H%M%S')}_{git_sha}"
    runs_root = cfg.resolve_output_dir(output_base_dir)
    run_dir = runs_root / run_id
    run_dir.mkdir(parents=True, exist_ok=True)

    sem = asyncio.Semaphore(cfg.run.max_parallel_scenarios)
    t0_all = time.monotonic()

    async def _guarded(spec: ScenarioSpec, trial: int) -> ScenarioResult:
        async with sem:
            tag = f"{spec.full_name}" + (f" [trial {trial}]" if cfg.run.runs > 1 else "")
            print(f"  -> START {tag}", flush=True)
            res = await _run_single_trial(spec, cfg, run_dir, trial)
            badge = "PASS" if res.passed else "FAIL"
            u = res.metrics.usage
            print(
                f"  <- {badge}  {tag}  wall={res.metrics.wall_time_ms / 1000.0:.1f}s  "
                f"peak={res.metrics.max_in_flight_foreground}  reb={res.metrics.rebase_count}  "
                f"calls={u.calls}  cache={u.kv_cache_hit_ratio * 100.0:.0f}%",
                flush=True,
            )
            return res

    tasks = [
        asyncio.create_task(_guarded(spec, trial))
        for spec in specs
        for trial in range(1, cfg.run.runs + 1)
    ]
    results = list(await asyncio.gather(*tasks))
    total_wall_s = round(time.monotonic() - t0_all, 2)
    finished_utc = dt.datetime.now(dt.UTC)

    manifest = RunManifest(
        run_id=run_id,
        started_at_utc=started_utc.isoformat(),
        finished_at_utc=finished_utc.isoformat(),
        git_sha=git_sha,
        git_dirty=git_dirty,
        platform=f"{platform.system().lower()}-{platform.machine().lower()}",
        oms_version=_binary_version(oms_bin),
        om_version=_binary_version(om_bin),
        config=cfg.model_dump(),
        total_wall_time_s=total_wall_s,
    )
    report = RunReport(manifest=manifest, results=results)

    write_json(run_dir / "manifest.json", manifest.model_dump())
    write_json(run_dir / "metrics.json", report.model_dump())
    charts = render_all_charts(report, run_dir / "charts")

    if baseline_path is not None:
        base_report = load_report(baseline_path)
        diff_rows = compare_reports(base_report, report)
        write_json(run_dir / "baseline_diff.json", diff_rows)
        if diff_rows:
            charts.append(
                render_baseline_diff_chart(diff_rows, run_dir / "charts" / "05_baseline_diff.png")
            )

    render_html_report(report, run_dir, charts)

    # Update `runs/latest` symlink atomically where supported.
    latest_link = runs_root / "latest"
    try:
        if latest_link.is_symlink() or latest_link.exists():
            latest_link.unlink()
        latest_link.symlink_to(run_dir.name)
    except OSError:
        pass

    return report, run_dir


def load_report(path: Path) -> RunReport:
    """Loads a `RunReport` from either a run directory or a `metrics.json` file."""
    target = path / "metrics.json" if path.is_dir() else path
    raw = json.loads(target.read_text(encoding="utf-8"))
    return RunReport.model_validate(raw)


def compare_reports(baseline: RunReport, current: RunReport) -> list[dict[str, Any]]:
    """Computes per-scenario regression deltas between a baseline report and a current report."""
    base_map = {r.full_id: r for r in baseline.results}
    rows: list[dict[str, Any]] = []
    for cur in current.results:
        base = base_map.get(cur.full_id)
        if base is None:
            continue
        base_wall = max(base.metrics.wall_time_ms, 1.0)
        wall_delta_pct = round(
            (cur.metrics.wall_time_ms - base.metrics.wall_time_ms) / base_wall * 100.0, 1
        )
        cache_delta_pp = round(
            (cur.metrics.usage.kv_cache_hit_ratio - base.metrics.usage.kv_cache_hit_ratio) * 100.0,
            1,
        )
        rows.append(
            {
                "scenario": cur.full_id,
                "baseline_passed": base.passed,
                "current_passed": cur.passed,
                "regression": base.passed and (not cur.passed),
                "baseline_wall_s": round(base.metrics.wall_time_ms / 1000.0, 2),
                "current_wall_s": round(cur.metrics.wall_time_ms / 1000.0, 2),
                "wall_delta_pct": wall_delta_pct,
                "cache_delta_pp": cache_delta_pp,
                "rebase_delta": cur.metrics.rebase_count - base.metrics.rebase_count,
                "token_delta": cur.metrics.usage.total_tokens - base.metrics.usage.total_tokens,
            }
        )
    return rows
