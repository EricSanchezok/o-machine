"""Offline unit tests for telemetry trajectory reconstruction, hard invariants vs soft observations, and baseline diff."""

from __future__ import annotations

from om_eval.config import EvalConfig
from om_eval.grading import build_default_observations, evaluate_universal_invariants
from om_eval.models import RunManifest, RunReport, ScenarioMetrics, ScenarioResult, UsageTotals
from om_eval.runner import compare_reports
from om_eval.telemetry import (
    build_scenario_metrics,
    compute_peak_foreground_concurrency,
    extract_arbiter_decisions,
    reconstruct_trajectories,
)


def _sample_signals() -> list[dict]:
    return [
        {
            "t_ms": 100.0,
            "signal": {
                "type": "stream",
                "actor": {"kind": "foreground"},
                "turn_id": 1,
                "frame": {
                    "type": "trajectory_bound",
                    "base_version": 0,
                    "triggers": [{"channel_event_id": 10}],
                },
            },
        },
        {
            "t_ms": 500.0,
            "signal": {
                "type": "stream",
                "actor": {"kind": "foreground"},
                "turn_id": 2,
                "frame": {
                    "type": "trajectory_bound",
                    "base_version": 0,
                    "triggers": [{"channel_event_id": 11}],
                },
            },
        },
        {
            "t_ms": 900.0,
            "signal": {
                "type": "stream",
                "actor": {"kind": "foreground"},
                "turn_id": 2,
                "frame": {"type": "text", "text": "fast"},
            },
        },
        {
            "t_ms": 1200.0,
            "signal": {
                "type": "stream",
                "actor": {"kind": "foreground"},
                "turn_id": 2,
                "frame": {
                    "type": "capability_result",
                    "name": "send",
                    "staged": False,
                    "is_error": False,
                    "parts": [{"type": "text", "text": '{"event_id": 12}'}],
                },
            },
        },
        {
            "t_ms": 1300.0,
            "signal": {
                "type": "turn_finished",
                "actor": {"kind": "foreground"},
                "turn_id": 2,
                "aborted": False,
            },
        },
        {
            "t_ms": 2200.0,
            "signal": {
                "type": "stream",
                "actor": {"kind": "foreground"},
                "turn_id": 1,
                "frame": {"type": "trajectory_rebased", "base_version": 1, "retry": 1},
            },
        },
        {
            "t_ms": 3400.0,
            "signal": {
                "type": "turn_finished",
                "actor": {"kind": "foreground"},
                "turn_id": 1,
                "aborted": False,
            },
        },
    ]


def test_reconstruct_trajectories_and_universal_grading() -> None:
    spans = reconstruct_trajectories(_sample_signals())
    assert len(spans) == 2
    assert compute_peak_foreground_concurrency(spans) == 2
    assert spans[0].rebase_marks_ms == [2200.0]
    assert spans[1].send_marks_ms == [1200.0]

    traces = [
        {
            "created_at": 1000500,
            "kind": "foreground.arbiter_decision",
            "payload": {
                "kind": "arrival",
                "tier": "tier2",
                "verdict": "commute",
                "conflict_probability": 0.12,
                "threshold": 0.80,
                "reason": "independent",
            },
        },
        {
            "created_at": 1002100,
            "kind": "foreground.arbiter_decision",
            "payload": {
                "kind": "validation",
                "tier": "tier1",
                "verdict": "conflict",
                "threshold": 0.05,
                "reason": "explicit resource write overlap",
            },
        },
    ]
    usage_records = [
        {
            "caller": "foreground",
            "usage": {
                "input_tokens": 2000,
                "cached_read_tokens": 8000,
                "cached_write_tokens": 0,
                "output_tokens": 1200,
                "reasoning_tokens": 0,
                "ttft_ms": 420,
                "latency_ms": 2900,
                "cost_usd": 0.004,
            },
        },
        {
            "caller": "kernel:arbiter:arrival",
            "usage": {
                "input_tokens": 500,
                "cached_read_tokens": 0,
                "cached_write_tokens": 0,
                "output_tokens": 40,
                "reasoning_tokens": 0,
                "ttft_ms": 180,
                "latency_ms": 310,
                "cost_usd": 0.0002,
            },
        },
    ]

    decisions, fallbacks = extract_arbiter_decisions(traces, t0_epoch_ms=1000000)
    assert len(decisions) == 2
    assert fallbacks == 0
    metrics = build_scenario_metrics(
        wall_time_ms=3600.0,
        spans=spans,
        arbiter_decisions=decisions,
        arbiter_fallbacks=fallbacks,
        traces=traces,
        usage_records=usage_records,
    )
    assert metrics.rebase_count == 1
    assert metrics.arbiter_tier1_conflicts == 1
    assert metrics.usage.kv_cache_hit_ratio > 0.75

    # High resource/rebase count is recorded in observations but NEVER fails hard invariants.
    cfg = EvalConfig()
    invs = evaluate_universal_invariants(
        cfg=cfg,
        oms_log="INFO oms ready",
        final_status={
            "metrics": {"foreground_busy": False, "foreground_inbox_depth": 0, "active_leases": 0}
        },
        metrics=metrics,
        channel_events_by_client={
            "cli:a": [{"id": 10, "stream": {"type": "channel", "id": "cli:a"}}]
        },
    )
    assert all(c.passed for c in invs)
    obs = build_default_observations(metrics, decisions)
    assert any(o.name == "kv_cache_hit_ratio" for o in obs)

    # Cross-channel leak MUST fail hard invariants immediately.
    bad_invs = evaluate_universal_invariants(
        cfg=cfg,
        oms_log="thread 'tokio-runtime-worker' panicked at kernel",
        final_status={
            "metrics": {"foreground_busy": True, "foreground_inbox_depth": 2, "active_leases": 1}
        },
        metrics=metrics,
        channel_events_by_client={
            "cli:a": [{"id": 10, "stream": {"type": "channel", "id": "cli:b"}}]
        },
    )
    by_name = {c.name: c.passed for c in bad_invs}
    assert by_name["server_no_panic"] is False
    assert by_name["settled_idle_no_leaks"] is False
    assert by_name["channel_isolation"] is False


def test_compare_reports_flags_regression_and_computes_deltas() -> None:
    manifest = RunManifest(
        run_id="r1",
        started_at_utc="2026-12-11T00:00:00Z",
        finished_at_utc="2026-12-11T00:01:00Z",
        git_sha="abc12345",
        git_dirty=False,
        platform="darwin-arm64",
        oms_version="oms 0.1.0",
        om_version="om 0.1.0",
        config=EvalConfig().model_dump(),
        total_wall_time_s=10.0,
    )
    base = RunReport(
        manifest=manifest,
        results=[
            ScenarioResult(
                suite="concurrency",
                name="commute_independent_overtake",
                passed=True,
                metrics=ScenarioMetrics(
                    wall_time_ms=10000.0,
                    rebase_count=0,
                    usage=UsageTotals(
                        input_tokens=1000, cached_read_tokens=4000, output_tokens=500
                    ),
                ),
            )
        ],
    )
    cur = RunReport(
        manifest=manifest.model_copy(update={"run_id": "r2"}),
        results=[
            ScenarioResult(
                suite="concurrency",
                name="commute_independent_overtake",
                passed=False,
                metrics=ScenarioMetrics(
                    wall_time_ms=12000.0,
                    rebase_count=1,
                    usage=UsageTotals(
                        input_tokens=3000, cached_read_tokens=2000, output_tokens=500
                    ),
                ),
            )
        ],
    )
    rows = compare_reports(base, cur)
    assert len(rows) == 1
    assert rows[0]["regression"] is True
    assert rows[0]["wall_delta_pct"] == 20.0
    assert rows[0]["cache_delta_pp"] == -40.0
    assert rows[0]["rebase_delta"] == 1
