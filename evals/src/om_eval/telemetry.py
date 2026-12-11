"""Post-run telemetry snapshot extraction and trajectory swimlane reconstruction."""

from __future__ import annotations

import json
import math
from pathlib import Path
from typing import Any

from om_eval.models import (
    ArbiterDecision,
    ScenarioMetrics,
    TrajectorySpan,
    UsageTotals,
)


def actor_label(actor: dict[str, Any] | str) -> str:
    if isinstance(actor, str):
        return actor
    kind = actor.get("kind") or actor.get("type", "")
    if kind == "foreground":
        return "foreground"
    if kind == "bot":
        return f"bot:{actor.get('id', '?')}"
    if kind == "extension":
        return f"ext:{actor.get('id', '?')}"
    return str(actor)


def reconstruct_trajectories(signal_records: list[dict[str, Any]]) -> list[TrajectorySpan]:
    """Reconstructs wall-clock `TrajectorySpan`s from raw timestamped `WS /v1/signal` records."""
    completed: list[TrajectorySpan] = []
    active: dict[tuple[str, int], TrajectorySpan] = {}

    def _get(
        act: str, tid: int, t_ms: float, *, start_fresh_if_ended: bool = False
    ) -> TrajectorySpan:
        key = (act, tid)
        existing = active.get(key)
        if existing is not None and start_fresh_if_ended and existing.end_ms is not None:
            completed.append(existing)
            existing = None
        if existing is None:
            existing = TrajectorySpan(actor=act, turn_id=tid, start_ms=t_ms)
            active[key] = existing
        return existing

    for rec in signal_records:
        t_ms = float(rec.get("t_ms", 0.0))
        sig = rec.get("signal", {})
        stype = sig.get("type")

        if stype == "stream":
            act = actor_label(sig.get("actor", "foreground"))
            tid = int(sig.get("turn_id", 0))
            if tid <= 0:
                continue
            sf = sig.get("frame", {})
            ft = sf.get("type")
            span = _get(act, tid, t_ms, start_fresh_if_ended=(ft == "trajectory_bound"))
            if ft == "trajectory_bound":
                if span.base_version is None:
                    span.base_version = sf.get("base_version")
                else:
                    # Subsequent TrajectoryBound on same active turn_id signals mid-flight coalesce absorption.
                    span.coalesce_absorb_marks_ms.append(t_ms)
                for trig in sf.get("triggers", []):
                    cev = trig.get("channel_event_id")
                    if isinstance(cev, int) and cev not in span.trigger_event_ids:
                        span.trigger_event_ids.append(cev)
            elif ft == "trajectory_rebased":
                span.rebase_marks_ms.append(t_ms)
            elif ft == "trajectory_coalesced":
                into = sf.get("into_turn_id")
                if isinstance(into, int):
                    span.coalesced_into_turn_id = into
                    span.coalesced_at_ms = t_ms
            elif ft in ("text", "reasoning"):
                if span.first_token_ms is None:
                    span.first_token_ms = t_ms
            elif ft == "capability_call":
                name = str(sf.get("name", ""))
                if name:
                    span.tool_calls.append(name)
            elif ft == "capability_result":
                if (
                    sf.get("name") == "send"
                    and not sf.get("staged", False)
                    and not sf.get("is_error", False)
                ):
                    span.send_marks_ms.append(t_ms)
            elif ft == "error":
                span.error = f"{sf.get('code', 'error')}: {sf.get('message', '')}"
            elif ft == "end":
                span.end_ms = t_ms

        elif stype == "turn_finished":
            act = actor_label(sig.get("actor", "foreground"))
            tid = int(sig.get("turn_id", 0))
            if tid <= 0:
                continue
            span = _get(act, tid, t_ms)
            if span.end_ms is None:
                span.end_ms = t_ms
            span.aborted = bool(sig.get("aborted", False))

    all_spans = completed + list(active.values())
    ordered = sorted(all_spans, key=lambda s: (s.start_ms, s.actor, s.turn_id))
    return ordered


def compute_peak_foreground_concurrency(spans: list[TrajectorySpan]) -> int:
    """Sweeps start/end events to compute exact peak simultaneously active Foreground turns."""
    events: list[tuple[float, int]] = []
    for sp in spans:
        if sp.actor != "foreground":
            continue
        events.append((sp.start_ms, 1))
        # A coalesced trajectory is removed from the active set when TrajectoryCoalesced fires.
        effective_end = sp.coalesced_at_ms if sp.coalesced_at_ms is not None else sp.end_ms
        if effective_end is not None:
            events.append((effective_end, -1))
    events.sort(key=lambda pair: (pair[0], pair[1]))
    cur = 0
    peak = 0
    for _, delta in events:
        cur += delta
        if cur > peak:
            peak = cur
    return peak


def extract_arbiter_decisions(
    traces: list[dict[str, Any]],
    t0_epoch_ms: int,
) -> tuple[list[ArbiterDecision], int]:
    """Parses `foreground.arbiter_decision` traces and counts fail-closed arbiter fallbacks."""
    decisions: list[ArbiterDecision] = []
    fallbacks = 0
    for tr in traces:
        if tr.get("kind") != "foreground.arbiter_decision":
            continue
        payload = tr.get("payload", {})
        created = int(tr.get("created_at", t0_epoch_ms))
        t_ms = round(max(0.0, float(created - t0_epoch_ms)), 2)
        reason = str(payload.get("reason", ""))
        tier = str(payload.get("tier", "tier2"))
        prob = payload.get("conflict_probability")
        if tier == "fallback" or "fallback" in reason.lower() or "timeout" in reason.lower():
            fallbacks += 1
        decisions.append(
            ArbiterDecision(
                t_ms=t_ms,
                kind=str(payload.get("kind", "unknown")),
                tier=tier,
                verdict=str(payload.get("verdict", "unknown")),
                threshold=float(payload.get("threshold", 0.0)),
                conflict_probability=float(prob) if prob is not None else None,
                revoked_count=int(payload.get("revoked_count", 0)),
                reason=reason,
            )
        )
    decisions.sort(key=lambda d: d.t_ms)
    return decisions, fallbacks


def aggregate_usage(usage_records: list[dict[str, Any]]) -> UsageTotals:
    """Computes disjoint token totals, KV-cache hit rate, arbiter overhead, and latency stats."""
    totals = UsageTotals()
    ttfts: list[float] = []
    latencies: list[float] = []

    for rec in usage_records:
        caller = str(rec.get("caller", ""))
        u = rec.get("usage", {})
        inp = int(u.get("input_tokens", 0))
        cr = int(u.get("cached_read_tokens", 0))
        cw = int(u.get("cached_write_tokens", 0))
        out = int(u.get("output_tokens", 0))
        reas = int(u.get("reasoning_tokens", 0))
        cost = u.get("cost_usd")

        totals.calls += 1
        totals.input_tokens += inp
        totals.cached_read_tokens += cr
        totals.cached_write_tokens += cw
        totals.output_tokens += out
        totals.reasoning_tokens += reas
        if isinstance(cost, (int, float)) and math.isfinite(cost) and cost >= 0:
            totals.cost_usd += float(cost)

        if caller.startswith("kernel:arbiter"):
            totals.arbiter_calls += 1
            totals.arbiter_input_tokens += inp + cr + cw
            totals.arbiter_output_tokens += out + reas

        ttft = u.get("ttft_ms")
        if isinstance(ttft, (int, float)) and ttft >= 0:
            ttfts.append(float(ttft))
        lat = u.get("latency_ms")
        if isinstance(lat, (int, float)) and lat >= 0:
            latencies.append(float(lat))

    if ttfts:
        totals.avg_ttft_ms = round(sum(ttfts) / len(ttfts), 1)
    if latencies:
        latencies.sort()
        idx = min(len(latencies) - 1, int(math.ceil(0.95 * len(latencies))) - 1)
        totals.p95_infer_latency_ms = round(latencies[max(0, idx)], 1)
    totals.cost_usd = round(totals.cost_usd, 6)
    return totals


def build_scenario_metrics(
    *,
    wall_time_ms: float,
    spans: list[TrajectorySpan],
    arbiter_decisions: list[ArbiterDecision],
    arbiter_fallbacks: int,
    traces: list[dict[str, Any]],
    usage_records: list[dict[str, Any]],
    extra: dict[str, Any] | None = None,
) -> ScenarioMetrics:
    fg_spans = [s for s in spans if s.actor == "foreground"]
    bot_spans = [s for s in spans if s.actor.startswith("bot:")]
    step_errors = sum(
        1
        for tr in traces
        if tr.get("kind") in ("foreground.step_error", "foreground.emergency_compaction_error")
    )
    stream_errors = sum(1 for s in spans if s.error is not None)
    return ScenarioMetrics(
        wall_time_ms=round(wall_time_ms, 2),
        max_in_flight_foreground=compute_peak_foreground_concurrency(spans),
        foreground_turns=len(fg_spans),
        bot_turns=len(bot_spans),
        rebase_count=sum(len(s.rebase_marks_ms) for s in fg_spans),
        coalesced_trajectories=sum(1 for s in fg_spans if s.coalesced_into_turn_id is not None),
        aborted_turns=sum(1 for s in fg_spans if s.aborted),
        arbiter_decisions_count=len(arbiter_decisions),
        arbiter_tier1_conflicts=sum(
            1 for d in arbiter_decisions if d.tier == "tier1" and d.verdict == "conflict"
        ),
        arbiter_tier2_calls=sum(1 for d in arbiter_decisions if d.tier == "tier2"),
        arbiter_fallback_count=arbiter_fallbacks,
        foreground_step_errors=step_errors,
        stream_errors=stream_errors,
        usage=aggregate_usage(usage_records),
        extra=dict(extra or {}),
    )


def write_json(path: Path, data: Any) -> None:
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False), encoding="utf-8")
