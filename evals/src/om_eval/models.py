"""Immutable data models for scenarios, telemetry reconstruction, grading, and run reports."""

from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, Field


class InvariantCheck(BaseModel):
    """Binary correctness assertion: ANY failure marks the scenario as FAILED (real bug)."""

    name: str
    passed: bool
    detail: str = ""


class Observation(BaseModel):
    """Continuous metric or soft diagnostic check (NEVER converts stress load into false failures)."""

    name: str
    value: float | int | str | bool
    unit: str = ""
    status: Literal["ok", "info", "warn"] = "info"
    note: str = ""


class ExchangeRecord(BaseModel):
    """One submitted user prompt and its observed replies/timings."""

    label: str
    source_id: str
    prompt: str
    priority: str = "high"
    reply_to: int | None = None
    submitted_at_ms: float
    ack_event_id: int | None = None
    bound_turn_id: int | None = None
    first_reply_at_ms: float | None = None
    completed_at_ms: float | None = None
    latency_ms: float | None = None
    reply_event_ids: list[int] = Field(default_factory=list)
    reply_texts: list[str] = Field(default_factory=list)
    error: str | None = None

    @property
    def combined_reply(self) -> str:
        return "\n\n".join(t for t in self.reply_texts if t.strip())


class TrajectorySpan(BaseModel):
    """Reconstructed wall-clock execution span for one Foreground or Bot turn."""

    actor: str  # "foreground" or "bot:<id>"
    turn_id: int
    start_ms: float
    first_token_ms: float | None = None
    end_ms: float | None = None
    base_version: int | None = None
    trigger_event_ids: list[int] = Field(default_factory=list)
    rebase_marks_ms: list[float] = Field(default_factory=list)
    coalesce_absorb_marks_ms: list[float] = Field(default_factory=list)
    coalesced_into_turn_id: int | None = None
    coalesced_at_ms: float | None = None
    send_marks_ms: list[float] = Field(default_factory=list)
    tool_calls: list[str] = Field(default_factory=list)
    aborted: bool = False
    error: str | None = None

    @property
    def duration_ms(self) -> float | None:
        if self.end_ms is None:
            return None
        return max(0.0, self.end_ms - self.start_ms)

    @property
    def ttft_ms(self) -> float | None:
        if self.first_token_ms is None:
            return None
        return max(0.0, self.first_token_ms - self.start_ms)


class ArbiterDecision(BaseModel):
    """Structured `foreground.arbiter_decision` trace entry."""

    t_ms: float
    kind: str  # "arrival" | "validation"
    tier: str  # "tier1" | "tier2"
    verdict: str  # "commute" | "coalesce" | "conflict"
    threshold: float
    conflict_probability: float | None = None
    revoked_count: int = 0
    reason: str = ""


class UsageTotals(BaseModel):
    """Aggregated token, cache, and cost metrics for one scenario trial."""

    calls: int = 0
    arbiter_calls: int = 0
    input_tokens: int = 0
    cached_read_tokens: int = 0
    cached_write_tokens: int = 0
    output_tokens: int = 0
    reasoning_tokens: int = 0
    arbiter_input_tokens: int = 0
    arbiter_output_tokens: int = 0
    cost_usd: float = 0.0
    avg_ttft_ms: float | None = None
    p95_infer_latency_ms: float | None = None

    @property
    def total_input_tokens(self) -> int:
        return self.input_tokens + self.cached_read_tokens + self.cached_write_tokens

    @property
    def total_output_tokens(self) -> int:
        return self.output_tokens + self.reasoning_tokens

    @property
    def total_tokens(self) -> int:
        return self.total_input_tokens + self.total_output_tokens

    @property
    def kv_cache_hit_ratio(self) -> float:
        denom = self.total_input_tokens
        return (self.cached_read_tokens / denom) if denom > 0 else 0.0

    @property
    def arbiter_token_share(self) -> float:
        denom = self.total_tokens
        arb = self.arbiter_input_tokens + self.arbiter_output_tokens
        return (arb / denom) if denom > 0 else 0.0


class ScenarioMetrics(BaseModel):
    """Normalized quantitative metrics extracted from a single scenario execution."""

    wall_time_ms: float
    max_in_flight_foreground: int = 0
    foreground_turns: int = 0
    bot_turns: int = 0
    rebase_count: int = 0
    coalesced_trajectories: int = 0
    aborted_turns: int = 0
    arbiter_decisions_count: int = 0
    arbiter_tier1_conflicts: int = 0
    arbiter_tier2_calls: int = 0
    arbiter_fallback_count: int = 0
    foreground_step_errors: int = 0
    stream_errors: int = 0
    usage: UsageTotals = Field(default_factory=UsageTotals)
    extra: dict[str, Any] = Field(default_factory=dict)


class ScenarioResult(BaseModel):
    """Complete graded result for one scenario trial."""

    suite: str
    name: str
    trial: int = 1
    description: str = ""
    tags: list[str] = Field(default_factory=list)
    passed: bool
    error: str | None = None
    invariants: list[InvariantCheck] = Field(default_factory=list)
    observations: list[Observation] = Field(default_factory=list)
    exchanges: list[ExchangeRecord] = Field(default_factory=list)
    trajectories: list[TrajectorySpan] = Field(default_factory=list)
    arbiter_decisions: list[ArbiterDecision] = Field(default_factory=list)
    metrics: ScenarioMetrics
    artifact_subdir: str = ""

    @property
    def full_id(self) -> str:
        base = f"{self.suite}/{self.name}"
        return f"{base}#r{self.trial}" if self.trial > 1 else base


class RunManifest(BaseModel):
    """Immutable metadata identifying the code revision, binaries, and configuration."""

    run_id: str
    started_at_utc: str
    finished_at_utc: str
    git_sha: str
    git_dirty: bool
    platform: str
    oms_version: str
    om_version: str
    config: dict[str, Any]
    total_wall_time_s: float


class RunReport(BaseModel):
    """Top-level serializable report written to `metrics.json` and rendered into charts/HTML."""

    manifest: RunManifest
    results: list[ScenarioResult]

    @property
    def passed_count(self) -> int:
        return sum(1 for r in self.results if r.passed)

    @property
    def failed_count(self) -> int:
        return sum(1 for r in self.results if not r.passed)

    @property
    def all_passed(self) -> bool:
        return self.failed_count == 0
