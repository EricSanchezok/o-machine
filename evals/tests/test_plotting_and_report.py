"""Offline unit tests verifying all 5 matplotlib charts and report.html render cleanly."""

from __future__ import annotations

from pathlib import Path

from om_eval.config import EvalConfig
from om_eval.models import (
    ArbiterDecision,
    ExchangeRecord,
    InvariantCheck,
    Observation,
    RunManifest,
    RunReport,
    ScenarioMetrics,
    ScenarioResult,
    TrajectorySpan,
    UsageTotals,
)
from om_eval.plotting import render_all_charts, render_baseline_diff_chart, render_html_report


def test_render_charts_and_html_dashboard(tmp_path: Path) -> None:
    report = RunReport(
        manifest=RunManifest(
            run_id="20261211_190000_deadbeef",
            started_at_utc="2026-12-11T19:00:00Z",
            finished_at_utc="2026-12-11T19:01:30Z",
            git_sha="deadbeef",
            git_dirty=False,
            platform="darwin-arm64",
            oms_version="oms 0.1.0-alpha.5",
            om_version="om 0.1.0-alpha.5",
            config=EvalConfig().model_dump(),
            total_wall_time_s=90.0,
        ),
        results=[
            ScenarioResult(
                suite="concurrency",
                name="commute_independent_overtake",
                description="Long + short independent queries",
                passed=True,
                invariants=[InvariantCheck(name="server_no_panic", passed=True, detail="ok")],
                observations=[Observation(name="overtake_ratio", value=0.14, unit="B/A")],
                exchanges=[
                    ExchangeRecord(
                        label="A",
                        source_id="cli:eval-main",
                        prompt="红黑树详解",
                        submitted_at_ms=0.0,
                        ack_event_id=1,
                        bound_turn_id=1,
                        completed_at_ms=12000.0,
                        latency_ms=12000.0,
                        reply_texts=["红黑树具有五条核心性质..."],
                    )
                ],
                trajectories=[
                    TrajectorySpan(
                        actor="foreground",
                        turn_id=1,
                        start_ms=100.0,
                        first_token_ms=900.0,
                        end_ms=12000.0,
                        send_marks_ms=[11800.0],
                    ),
                    TrajectorySpan(
                        actor="foreground",
                        turn_id=2,
                        start_ms=1500.0,
                        first_token_ms=2100.0,
                        end_ms=3400.0,
                        send_marks_ms=[3300.0],
                    ),
                ],
                arbiter_decisions=[
                    ArbiterDecision(
                        t_ms=1550.0,
                        kind="arrival",
                        tier="tier2",
                        verdict="commute",
                        threshold=0.80,
                        conflict_probability=0.08,
                        reason="无关问题",
                    ),
                    ArbiterDecision(
                        t_ms=11900.0,
                        kind="validation",
                        tier="tier2",
                        verdict="commute",
                        threshold=0.05,
                        conflict_probability=0.02,
                        reason="仅共用同一通道",
                    ),
                ],
                metrics=ScenarioMetrics(
                    wall_time_ms=12100.0,
                    max_in_flight_foreground=2,
                    foreground_turns=2,
                    arbiter_decisions_count=2,
                    arbiter_tier2_calls=2,
                    usage=UsageTotals(
                        calls=5,
                        arbiter_calls=2,
                        input_tokens=2000,
                        cached_read_tokens=9000,
                        output_tokens=1500,
                        avg_ttft_ms=520.0,
                    ),
                ),
            )
        ],
    )

    charts = render_all_charts(report, tmp_path / "charts")
    assert len(charts) == 4
    for p in charts:
        assert p.is_file() and p.stat().st_size > 2000

    diff_png = render_baseline_diff_chart(
        [
            {
                "scenario": "concurrency/commute_independent_overtake",
                "wall_delta_pct": -8.5,
                "cache_delta_pp": 4.2,
            }
        ],
        tmp_path / "charts" / "05_baseline_diff.png",
    )
    assert diff_png.is_file() and diff_png.stat().st_size > 2000

    html = render_html_report(report, tmp_path, charts + [diff_png])
    text = html.read_text(encoding="utf-8")
    assert "O-Machine Live E2E Evaluation Dashboard" in text
    assert "01_trajectory_swimlanes.png" in text
    assert "红黑树具有五条核心性质" in text
