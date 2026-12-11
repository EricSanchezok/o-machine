"""Two-tier grading: universal hard bug invariants vs. non-failing diagnostic observations."""

from __future__ import annotations

import re
from typing import Any

from om_eval.config import EvalConfig
from om_eval.models import (
    ArbiterDecision,
    InvariantCheck,
    Observation,
    ScenarioMetrics,
)

PANIC_RE = re.compile(r"thread '.*' panicked at|RUST_BACKTRACE|fatal runtime error|SIGSEGV")


def evaluate_universal_invariants(
    *,
    cfg: EvalConfig,
    oms_log: str,
    final_status: dict[str, Any],
    metrics: ScenarioMetrics,
    channel_events_by_client: dict[str, list[dict[str, Any]]],
    allow_stream_errors: bool = False,
) -> list[InvariantCheck]:
    """Runs kernel-wide correctness invariants that MUST hold on every scenario."""
    checks: list[InvariantCheck] = []

    # 1. Daemon log must contain zero Rust panics or fatal runtime errors.
    panic_match = PANIC_RE.search(oms_log)
    checks.append(
        InvariantCheck(
            name="server_no_panic",
            passed=panic_match is None,
            detail=(
                "zero Rust panics in oms.log"
                if panic_match is None
                else f"panic detected in oms.log: {panic_match.group(0)}"
            ),
        )
    )

    # 2. Zero internal Foreground step or emergency compaction errors.
    checks.append(
        InvariantCheck(
            name="zero_foreground_step_errors",
            passed=metrics.foreground_step_errors == 0,
            detail=f"foreground_step_errors={metrics.foreground_step_errors}",
        )
    )

    # 3. Zero unexpected StreamFrame::Error emissions.
    if not allow_stream_errors:
        checks.append(
            InvariantCheck(
                name="zero_unexpected_stream_errors",
                passed=metrics.stream_errors == 0,
                detail=f"stream_errors={metrics.stream_errors}",
            )
        )

    # 4. System settles cleanly to idle with zero leaked inbox entries or leases.
    m = final_status.get("metrics", {})
    busy = bool(m.get("foreground_busy", False))
    inbox = int(m.get("foreground_inbox_depth", 0))
    leases = int(m.get("active_leases", 0))
    checks.append(
        InvariantCheck(
            name="settled_idle_no_leaks",
            passed=(not busy) and inbox == 0 and leases == 0,
            detail=f"foreground_busy={busy}, inbox_depth={inbox}, active_leases={leases}",
        )
    )

    # 5. Peak active Foreground trajectories never exceed configured concurrency cap.
    cap = cfg.foreground.max_concurrent_trajectories
    checks.append(
        InvariantCheck(
            name="concurrency_cap_respected",
            passed=metrics.max_in_flight_foreground <= cap,
            detail=f"peak_in_flight={metrics.max_in_flight_foreground} <= cap={cap}",
        )
    )

    # 6. Strict channel isolation & same-channel causal `reply_to` integrity.
    leak_detail = ""
    reply_detail = ""
    for expected_source_id, events in channel_events_by_client.items():
        seen_ids: set[int] = set()
        for ev in events:
            ev_id = int(ev.get("id", 0))
            stream = ev.get("stream", {})
            if stream.get("type") == "channel":
                stream_src = stream.get("id")
                if stream_src != expected_source_id:
                    leak_detail = (
                        f"client '{expected_source_id}' received event #{ev_id} "
                        f"from foreign channel '{stream_src}'"
                    )
                    break
            reply_to = ev.get("reply_to")
            if reply_to is not None and (
                not isinstance(reply_to, int) or reply_to <= 0 or reply_to >= ev_id
            ):
                reply_detail = (
                    f"event #{ev_id} on '{expected_source_id}' has invalid reply_to={reply_to}"
                )
                break
            seen_ids.add(ev_id)
        if leak_detail or reply_detail:
            break

    checks.append(
        InvariantCheck(
            name="channel_isolation",
            passed=not leak_detail,
            detail=leak_detail or f"verified across {len(channel_events_by_client)} channel(s)",
        )
    )
    checks.append(
        InvariantCheck(
            name="reply_to_integrity",
            passed=not reply_detail,
            detail=reply_detail or "all reply_to pointers causally valid",
        )
    )
    return checks


def build_default_observations(
    metrics: ScenarioMetrics, arbiter_decisions: list[ArbiterDecision]
) -> list[Observation]:
    """Produces non-failing performance, cache, and arbiter telemetry observations."""
    u = metrics.usage
    obs = [
        Observation(name="wall_time", value=round(metrics.wall_time_ms / 1000.0, 2), unit="s"),
        Observation(name="peak_concurrency", value=metrics.max_in_flight_foreground, unit="turns"),
        Observation(name="total_tokens", value=u.total_tokens, unit="tok"),
        Observation(
            name="kv_cache_hit_ratio",
            value=round(u.kv_cache_hit_ratio * 100.0, 1),
            unit="%",
            status="ok" if u.kv_cache_hit_ratio >= 0.25 else "info",
        ),
        Observation(
            name="arbiter_token_share",
            value=round(u.arbiter_token_share * 100.0, 1),
            unit="%",
        ),
        Observation(
            name="rebases",
            value=metrics.rebase_count,
            unit="count",
            status="warn" if metrics.rebase_count >= 3 else "info",
        ),
    ]
    if metrics.arbiter_fallback_count > 0:
        obs.append(
            Observation(
                name="arbiter_fallbacks",
                value=metrics.arbiter_fallback_count,
                unit="count",
                status="warn",
                note="Tier-2 arbiter fell back fail-closed (timeout/parse); inspect traces.json",
            )
        )
    if u.cost_usd > 0:
        obs.append(Observation(name="estimated_cost", value=round(u.cost_usd, 5), unit="USD"))
    if arbiter_decisions:
        probs = [
            d.conflict_probability for d in arbiter_decisions if d.conflict_probability is not None
        ]
        if probs:
            obs.append(
                Observation(
                    name="arbiter_max_prob",
                    value=round(max(probs), 3),
                    unit="p",
                )
            )
    return obs
