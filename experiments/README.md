# O-Machine Experiments

Standalone, reproducible Python (`uv`) evaluation suite for studying concurrent execution in persistent AI agent harnesses.

## Structure

- `src/omachine_experiments/config.py` — Single centralized parameter registry containing every tunable probability distribution, contention setting, cost parameter, validator error model, and protocol ablation toggle.
- `src/omachine_experiments/distributions.py` — Unified parametric probability distributions (`Constant`, `Uniform`, `TruncatedNormal`, `LogNormal`, `Exponential`, `Bimodal`, `Integer`, and `Zipf` slot sampling).
- `src/omachine_experiments/metrics.py` — Unified four-metric evaluation records (latency amplification, serializability violation rate, leaked effect count, compute cost amplification) and multi-trial statistical aggregation.
- `src/omachine_experiments/simulation/` — Domain-agnostic discrete-event simulator implementing Algorithm 1, all baseline degenerations, exact ground-truth serializability checking, preset workload regimes, and batch sweep runner.
- `src/omachine_experiments/plotting/` — Publication-ready vector PDF figure generators writing to `../paper/figs/`.
- `tests/` — Automated unit and analytical property tests validating Propositions 1–3 and baseline degenerations.

## Quick Start

```bash
cd experiments

# Run automated unit and theoretical verification tests
uv run pytest -v

# List built-in experiment presets
uv run om-sim --list-presets

# Run a quick smoke simulation across all 6 concurrency strategies
uv run om-sim --preset orthogonal_interleaving --trials 50

# Run all paper presets and generate vector PDF plots
uv run om-sim --preset all --trials 100
uv run om-plot --results-dir results --output-dir ../paper/figs
```
