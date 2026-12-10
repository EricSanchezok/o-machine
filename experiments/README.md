# O-Machine Experiments

Standalone, reproducible Python (`uv`) evaluation suite for studying asynchronous concurrent execution in persistent AI agent harnesses.

## Structure

- `src/omachine_experiments/config.py` — Single centralized parameter registry containing every tunable probability distribution, evolving Pitman-Yor + temporal-recency world parameter on $\mathbb{S}^{d-1}$, 8K–1M KV-prefix pricing model, geometry-driven validator parameter, and protocol ablation toggle.
- `src/omachine_experiments/distributions.py` — Unified parametric probability distributions (`Constant`, `Uniform`, `TruncatedNormal`, `LogNormal`, `Exponential`, `Weibull`, `BetaInvalidation`, `Bimodal`, `Integer`, and Gaussian copula helpers).
- `src/omachine_experiments/metrics.py` — Unified physical-unit (seconds, USD `$`, evolved resource count `|S(T)|`) and dimensionless Section 2.3 evaluation records with multi-trial 95% CI aggregation.
- `src/omachine_experiments/simulation/` — First-principles discrete-event simulator implementing Algorithm 1, all five Table 1 baseline degenerations, exact ground-truth serializability checking, preset workload regimes, and 17-D Latin-hypercube ensemble runner.
- `src/omachine_experiments/plotting/` — Publication-ready physical-unit vector PDF figure generators (`om-plot`).
- `tests/` — Automated unit and analytical property tests validating Propositions 1–4, organic Pitman-Yor resource growth, cross-domain $\mathbb{S}^{15}$ arrival invariance, and baseline degenerations.

## Quick Start

```bash
cd experiments

# Run automated unit and theoretical verification tests
uv run pytest -v

# List built-in experiment presets
uv run om-sim --list-presets

# Run a quick smoke simulation across all 6 concurrency strategies
uv run om-sim --preset canonical_mixed_stream --trials 50

# Run all paper presets at low CPU priority and generate vector PDF plots
nice -n 10 uv run om-sim --preset all --output-dir results
uv run om-plot --results-dir results --output-dir results/plots
```
