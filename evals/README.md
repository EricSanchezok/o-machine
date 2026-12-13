# O-Machine Live E2E Evaluation Suite (`evals/`)

Manual, live-LLM end-to-end verification, concurrency telemetry, and visual regression suite for O-Machine.

- **Decoupled from Rust CI & `Cargo.toml`**: Never runs in `cargo test` or PR CI; trigger manually after core runtime/algorithm changes or before releases.
- **Orthogonal to `experiments/`**: `experiments/` houses the academic discrete-event simulator; `evals/` drives real compiled `oms` + `om` binaries over all three wire planes (`POST /v1/control`, `WS /v1/data`, `WS /v1/signal`) with zero kernel test backdoors.
- **Isolated parallel sandboxes**: Every scenario boots its own ephemeral localhost `oms` instance + temporary `sqlite_fs` data directory so `--jobs N` runs multiple scenarios concurrently with zero interference.
- **Hard bugs vs. stress telemetry**: Binary **Hard Invariants** (`PASS`/`FAIL`) catch real correctness defects (panics, unhandled errors, leaked turns/leases, concurrency cap breaches, cross-channel leakage, broken cancellation/persistence). Continuous **Observations** (latency, token spend, KV-cache hit rate, rebase counts under heavy stress) are measured and graphed honestly without causing false failures.

## Prerequisites

1. Compiled `oms` and `om` binaries in `PATH` (e.g. `cargo install --path apps/server --force && cargo install --path apps/cli --force`) or `target/release/`.
2. `uv` (`>= 0.5`) and Python `>= 3.12`.
3. Provider API key exported in the environment referenced by `evals/default.toml` (default: `DEEPSEEK_API_KEY`).

## Quickstart

```bash
# List all registered suites and scenarios
uv run --project evals om-eval list

# Run the full 12-scenario suite in parallel (uses evals/default.toml: sqlite_fs + deepseek/deepseek-flash)
uv run --project evals om-eval run

# Run only the ADR 0030 concurrency suite (or a single scenario x3 trials)
uv run --project evals om-eval run --suite concurrency
uv run --project evals om-eval run --scenario coalesce_single_constraint_amendment --runs 3

# Compare two runs and render a regression delta chart
uv run --project evals om-eval compare evals/runs/<baseline_run> evals/runs/latest --chart-out /tmp/diff.png

# Re-render charts and report.html from saved raw artifacts (0 LLM calls)
uv run --project evals om-eval report evals/runs/latest
```

## Outputs (`evals/runs/<timestamp>_<git_sha>/`)

Every run writes an immutable gitignored directory containing:

- `report.html` — self-contained interactive visual dashboard (open directly in any browser).
- `charts/01_trajectory_swimlanes.png` — millisecond-accurate Gantt swimlanes of overlapping Foreground/Bot trajectories, TTFT, `send()`, rebases, and coalesces.
- `charts/02_arbiter_calibration.png` — `D_arr` and `D_val` conflict probability scatter vs. configured thresholds ($\theta_{\text{arr}}$, $\theta_{\text{val}}$).
- `charts/03_token_and_cache_economics.png` — disjoint token breakdown + KV prefix cache hit ratio per scenario.
- `charts/04_latency_and_scorecard.png` — wall-time vs. TTFT comparison and invariant scorecard.
- `metrics.json` & `manifest.json` — machine-readable snapshot for `om-eval compare`.
- `scenarios/<suite>__<name>/` — raw `oms.log`, `signals.jsonl`, `traces.json`, `usage.json`, `events.json`, and `transcript.json`.

## Adding a New Suite or Scenario

Create a new module under `evals/src/om_eval/suites/<domain>.py` (auto-discovered at import time) and register async coroutines with `@scenario(...)`:

```python
from om_eval.models import InvariantCheck
from om_eval.registry import EvalContext, ScenarioOutcome, scenario

@scenario(
    suite="extensions",
    name="memory_recall_roundtrip",
    description="Verifies hot-pluggable memory recall under concurrent turns.",
    tags=["extensions", "memory"],
)
async def memory_recall_roundtrip(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    ex = await (await data.submit("...", label="A")).wait()
    return ScenarioOutcome(
        exchanges=[ex],
        invariants=[InvariantCheck(name="replied", passed=bool(ex.combined_reply))],
    )
```

## Offline Self-Tests (0 LLM Calls)

```bash
uv run --project evals pytest evals/tests
uv run --project evals ruff check evals/src evals/tests
```
