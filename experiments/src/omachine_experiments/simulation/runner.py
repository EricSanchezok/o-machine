"""Batch CRN experiment runner, 17-D Latin-Hypercube sampler, and CLI entrypoint (`om-sim`).

Executes single presets, custom YAML configs, 2,000-world Latin-hypercube parameter ensembles,
or all paper suites with deterministic Common Random Numbers, writing config snapshots, raw
episode JSONL, and aggregated summary CSV files into `experiments/results/`.
"""

from __future__ import annotations

import argparse
import csv
import json
import math
from dataclasses import replace
from pathlib import Path
from typing import Any

import numpy as np
from scipy.stats import qmc

from omachine_experiments.config import (
    RandomizedEnsembleConfig,
    SimulationExperimentConfig,
)
from omachine_experiments.distributions import (
    BimodalDist,
    ConstantDist,
    DistributionSpec,
    IntegerDist,
    LogNormalDist,
    TruncatedNormalDist,
    WeibullDist,
)
from omachine_experiments.metrics import (
    AggregatedStrategyReport,
    EpisodeMetrics,
    aggregate_episodes,
    format_comparison_table,
)
from omachine_experiments.simulation.engine import run_single_episode
from omachine_experiments.simulation.presets import (
    build_preset_config,
    component_ablation_variants,
    judge_cost_footprint_variants,
    list_preset_names,
)
from omachine_experiments.simulation.workload import generate_episode_workload


def _format_sweep_value_label(value: Any) -> Any:
    """Convert DistributionSpec sweep points into clean scalar labels (e.g. median or mean)."""
    if isinstance(value, LogNormalDist):
        return round(value.median, 6)
    if isinstance(value, WeibullDist):
        return round(value.mean, 6)
    if isinstance(value, DistributionSpec):
        return round(value.expected_value(), 6)
    return value


def _build_thinking_distribution(
    family: str,
    median_seconds: float,
    max_seconds: float = 600.0,
) -> DistributionSpec:
    """Construct a 1s-600s thinking-duration distribution of the requested family."""
    if family == "bimodal":
        # Fast conversational turns (75%) mixed with deep 100s-600s reasoning episodes (25%).
        fast = LogNormalDist(
            median=max(1.2, 0.55 * median_seconds),
            sigma=0.65,
            low=1.0,
            high=max_seconds,
        )
        deep = LogNormalDist(
            median=min(max_seconds * 0.75, max(35.0, 4.2 * median_seconds)),
            sigma=0.60,
            low=10.0,
            high=max_seconds,
        )
        return BimodalDist(primary=fast, secondary=deep, secondary_probability=0.25)

    if family == "truncated_normal":
        return TruncatedNormalDist(
            mean=median_seconds * 1.35,
            std=0.85 * median_seconds,
            low=1.0,
            high=max_seconds,
        )

    # Default: heavy-tailed right-skewed LogNormal spanning [1s, 600s].
    return LogNormalDist(
        median=max(1.0, median_seconds),
        sigma=1.15,
        low=1.0,
        high=max_seconds,
    )


def sample_lhs_world_configs(
    base_config: SimulationExperimentConfig,
    ensemble: RandomizedEnsembleConfig,
    num_worlds: int,
    master_seed: int,
) -> list[SimulationExperimentConfig]:
    """Generate `num_worlds` space-filling operating worlds via 17-D Latin Hypercube Sampling."""
    sampler = qmc.LatinHypercube(d=17, seed=master_seed)
    unit_hypercube = sampler.random(n=num_worlds)
    rng = np.random.default_rng(master_seed)

    num_families = len(ensemble.thinking_distribution_families)
    family_indices = np.arange(num_worlds) % num_families
    rng.shuffle(family_indices)

    def _scale(col: int, bounds: tuple[float, float]) -> np.ndarray:
        low, high = bounds
        return low + unit_hypercube[:, col] * (high - low)

    def _log_scale_float(col: int, bounds: tuple[float, float]) -> np.ndarray:
        log_low = math.log(max(1e-6, bounds[0]))
        log_high = math.log(max(1e-6, bounds[1]))
        return np.exp(log_low + unit_hypercube[:, col] * (log_high - log_low))

    def _log_scale_int(col: int, bounds: tuple[int, int]) -> np.ndarray:
        log_low = math.log(max(1, bounds[0]))
        log_high = math.log(max(1, bounds[1]))
        return np.round(np.exp(log_low + unit_hypercube[:, col] * (log_high - log_low))).astype(int)

    arr_low, arr_high = ensemble.arrival_count_range
    arrival_counts = np.floor(
        arr_low + unit_hypercube[:, 0] * (arr_high - arr_low + 0.999999)
    ).astype(int)
    mean_iats = _scale(1, ensemble.mean_inter_arrival_seconds_range)
    tool_medians = _scale(2, ensemble.tool_call_median_range)
    think_medians = _scale(3, ensemble.step_thinking_median_seconds_range)
    alphas = _scale(4, ensemble.complexity_correlation_range)
    tool_exec_medians = _scale(5, ensemble.tool_execution_median_seconds_range)
    history_tokens = _log_scale_int(6, ensemble.initial_history_tokens_range)
    decode_speeds = _scale(7, ensemble.decode_tokens_per_second_range)
    crp_thetas = _log_scale_float(8, ensemble.crp_innovation_concentration_range)
    py_discounts = _scale(9, ensemble.pitman_yor_discount_range)
    recency_weights = _scale(10, ensemble.temporal_recency_weight_range)
    implicit_probs = _scale(11, ensemble.implicit_dependency_probability_range)
    rev_hazards = _scale(12, ensemble.revision_hazard_rate_range)
    write_probs = _scale(13, ensemble.write_effect_probability_range)
    imm_fracs = _scale(14, ensemble.immediate_write_fraction_range)
    tier2_medians = _scale(15, ensemble.tier2_median_latency_seconds_range)
    judge_accs = _scale(16, ensemble.target_judge_accuracy_range)

    configs: list[SimulationExperimentConfig] = []
    for idx in range(num_worlds):
        family = ensemble.thinking_distribution_families[int(family_indices[idx])]
        mean_iat = float(mean_iats[idx])
        tier2_med = float(tier2_medians[idx])

        cfg = replace(
            base_config,
            task=replace(
                base_config.task,
                tool_call_count=IntegerDist(
                    LogNormalDist(
                        median=float(tool_medians[idx]),
                        sigma=1.05,
                        low=0.0,
                        high=25.0,
                    ),
                    min_value=0,
                    max_value=25,
                ),
                step_thinking_seconds=_build_thinking_distribution(
                    family=family,
                    median_seconds=float(think_medians[idx]),
                    max_seconds=600.0,
                ),
                complexity_thinking_correlation=float(alphas[idx]),
                tool_execution_seconds=LogNormalDist(
                    median=float(tool_exec_medians[idx]),
                    sigma=1.40,
                    low=0.2,
                    high=3000.0,
                ),
                write_effect_probability=float(write_probs[idx]),
                immediate_write_fraction=float(imm_fracs[idx]),
            ),
            arrival_stream=replace(
                base_config.arrival_stream,
                arrival_count=int(arrival_counts[idx]),
                inter_arrival_seconds=WeibullDist(
                    mean=mean_iat,
                    shape=0.72,
                    low=1.5,
                    high=mean_iat * 8.0,
                ),
                revision_hazard_rate=float(rev_hazards[idx]),
            ),
            state_contention=replace(
                base_config.state_contention,
                crp_innovation_concentration=float(crp_thetas[idx]),
                pitman_yor_discount=float(py_discounts[idx]),
                temporal_recency_weight=float(recency_weights[idx]),
                implicit_dependency_probability=float(implicit_probs[idx]),
            ),
            pricing=replace(
                base_config.pricing,
                initial_history_tokens=ConstantDist(float(history_tokens[idx])),
                decode_tokens_per_second=float(decode_speeds[idx]),
            ),
            validator=replace(
                base_config.validator,
                target_judge_accuracy=float(judge_accs[idx]),
                tier2_latency_seconds=LogNormalDist(
                    median=tier2_med,
                    sigma=0.35,
                    low=1.0,
                    high=10.0,
                ),
            ),
        )
        cfg.validate()
        configs.append(cfg)

    return configs


def run_experiment_suite(
    config: SimulationExperimentConfig,
    output_dir: Path | None = None,
) -> tuple[list[AggregatedStrategyReport], list[EpisodeMetrics]]:
    """Run all Monte Carlo trials across all strategies and sweep points using CRN."""
    config.validate()
    is_ablation_suite = config.experiment_name == "component_ablations"
    is_judge_cost_suite = config.experiment_name == "judge_cost_footprint_ablation"
    is_randomized_ensemble = (
        config.randomized_ensemble is not None and config.randomized_ensemble.enabled
    )

    sweep_values: list[Any]
    sweep_path: str | None
    if config.sweep_axis is not None and not is_randomized_ensemble:
        sweep_path = config.sweep_axis.parameter_path
        sweep_values = list(config.sweep_axis.values)
    else:
        sweep_path = None
        sweep_values = [None]

    root_seed_seq = np.random.SeedSequence(config.base_random_seed)
    point_seed_seqs = root_seed_seq.spawn(len(sweep_values))

    all_reports: list[AggregatedStrategyReport] = []
    all_episodes: list[EpisodeMetrics] = []

    for point_index, raw_sweep_value in enumerate(sweep_values):
        point_config = (
            config.with_override(sweep_path, raw_sweep_value) if sweep_path is not None else config
        )
        sweep_label_value = _format_sweep_value_label(raw_sweep_value)

        lhs_child, trials_parent = point_seed_seqs[point_index].spawn(2)
        lhs_master_seed = int(lhs_child.generate_state(1, dtype=np.uint64)[0])
        trial_seqs = trials_parent.spawn(point_config.num_monte_carlo_trials)

        if is_randomized_ensemble and point_config.randomized_ensemble is not None:
            trial_configs = sample_lhs_world_configs(
                base_config=point_config,
                ensemble=point_config.randomized_ensemble,
                num_worlds=point_config.num_monte_carlo_trials,
                master_seed=lhs_master_seed,
            )
        else:
            trial_configs = [point_config] * point_config.num_monte_carlo_trials

        workloads = []
        validator_seeds: list[int] = []

        for idx, trial_seq in enumerate(trial_seqs):
            workload_child, validator_child = trial_seq.spawn(2)
            workload_seed = int(workload_child.generate_state(1, dtype=np.uint64)[0])
            validator_seed = int(validator_child.generate_state(1, dtype=np.uint64)[0])
            workloads.append(
                generate_episode_workload(trial_configs[idx], episode_seed=workload_seed)
            )
            validator_seeds.append(validator_seed)

        if is_ablation_suite:
            variants = component_ablation_variants(point_config.protocol)
            for variant in variants:
                variant_episodes = [
                    run_single_episode(
                        config=replace(trial_configs[t], protocol=variant.protocol),
                        workload=workloads[t],
                        trial_index=t,
                        validator_seed=validator_seeds[t],
                        strategy_label=variant.variant_label,
                    )
                    for t in range(point_config.num_monte_carlo_trials)
                ]
                all_episodes.extend(variant_episodes)
                all_reports.append(
                    aggregate_episodes(
                        experiment_name=config.experiment_name,
                        strategy_label=variant.variant_label,
                        episodes=variant_episodes,
                        sweep_parameter_path=sweep_path,
                        sweep_parameter_value=sweep_label_value,
                    )
                )
        elif is_judge_cost_suite:
            cost_variants = judge_cost_footprint_variants(point_config.validator)
            for variant in cost_variants:
                variant_episodes = [
                    run_single_episode(
                        config=(
                            replace(
                                trial_configs[t].with_strategy(variant.strategy),
                                validator=variant.validator,
                            )
                            if variant.validator is not None
                            else trial_configs[t].with_strategy(variant.strategy)
                        ),
                        workload=workloads[t],
                        trial_index=t,
                        validator_seed=validator_seeds[t],
                        strategy_label=variant.variant_label,
                    )
                    for t in range(point_config.num_monte_carlo_trials)
                ]
                all_episodes.extend(variant_episodes)
                all_reports.append(
                    aggregate_episodes(
                        experiment_name=config.experiment_name,
                        strategy_label=variant.variant_label,
                        episodes=variant_episodes,
                        sweep_parameter_path=sweep_path,
                        sweep_parameter_value=sweep_label_value,
                    )
                )
        else:
            for strategy in point_config.compared_strategies:
                strategy_episodes = [
                    run_single_episode(
                        config=trial_configs[t].with_strategy(strategy),
                        workload=workloads[t],
                        trial_index=t,
                        validator_seed=validator_seeds[t],
                        strategy_label=strategy.value,
                    )
                    for t in range(point_config.num_monte_carlo_trials)
                ]
                all_episodes.extend(strategy_episodes)
                all_reports.append(
                    aggregate_episodes(
                        experiment_name=config.experiment_name,
                        strategy_label=strategy.value,
                        episodes=strategy_episodes,
                        sweep_parameter_path=sweep_path,
                        sweep_parameter_value=sweep_label_value,
                    )
                )

    if output_dir is not None:
        _persist_experiment_outputs(
            config=config,
            reports=all_reports,
            episodes=all_episodes,
            output_dir=output_dir,
        )

    return all_reports, all_episodes


def _persist_experiment_outputs(
    config: SimulationExperimentConfig,
    reports: list[AggregatedStrategyReport],
    episodes: list[EpisodeMetrics],
    output_dir: Path,
) -> None:
    exp_dir = output_dir / config.experiment_name
    exp_dir.mkdir(parents=True, exist_ok=True)

    config.to_yaml(exp_dir / "config_snapshot.yaml")

    summary_path = exp_dir / "summary.csv"
    rows = [report.to_flat_row() for report in reports]
    if rows:
        with summary_path.open("w", newline="", encoding="utf-8") as handle:
            writer = csv.DictWriter(handle, fieldnames=list(rows[0].keys()))
            writer.writeheader()
            writer.writerows(rows)

    episodes_path = exp_dir / "episodes.jsonl"
    with episodes_path.open("w", encoding="utf-8") as handle:
        for episode in episodes:
            handle.write(json.dumps(episode.to_dict(), sort_keys=False) + "\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="om-sim",
        description="Run parameterized discrete-event simulations for concurrent agent harnesses.",
    )
    parser.add_argument(
        "--list-presets",
        action="store_true",
        help="List all built-in simulation presets and exit.",
    )
    parser.add_argument(
        "--preset",
        type=str,
        default=None,
        help="Built-in preset name or 'all' to run every preset.",
    )
    parser.add_argument(
        "--config-yaml",
        type=Path,
        default=None,
        help="Path to a custom SimulationExperimentConfig YAML file.",
    )
    parser.add_argument(
        "--trials",
        type=int,
        default=None,
        help="Override num_monte_carlo_trials from the preset or YAML config.",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=None,
        help="Override base_random_seed from the preset or YAML config.",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("results"),
        help="Directory where config snapshots, summary CSV, and episode JSONL are saved.",
    )
    parser.add_argument(
        "--dump-config",
        type=Path,
        default=None,
        help="Export the resolved preset configuration to a YAML file and exit.",
    )

    args = parser.parse_args(argv)

    if args.list_presets:
        print("Available simulation presets:")
        for name in list_preset_names():
            cfg = build_preset_config(name, trials=10)
            print(f"  - {name:<32} {cfg.description}")
        return 0

    configs_to_run: list[SimulationExperimentConfig] = []
    if args.config_yaml is not None:
        cfg = SimulationExperimentConfig.from_yaml(args.config_yaml)
        configs_to_run.append(cfg)
    elif args.preset == "all":
        for name in list_preset_names():
            configs_to_run.append(build_preset_config(name))
    elif args.preset is not None:
        configs_to_run.append(build_preset_config(args.preset))
    else:
        parser.error("Specify one of --list-presets, --preset <name|all>, or --config-yaml <path>.")

    resolved_configs: list[SimulationExperimentConfig] = []
    for cfg in configs_to_run:
        updated = cfg
        if args.trials is not None:
            updated = replace(updated, num_monte_carlo_trials=args.trials)
        if args.seed is not None:
            updated = replace(updated, base_random_seed=args.seed)
        resolved_configs.append(updated)

    if args.dump_config is not None:
        if len(resolved_configs) != 1:
            parser.error("--dump-config requires a single preset or YAML config.")
        resolved_configs[0].to_yaml(args.dump_config)
        print(f"Wrote configuration snapshot to {args.dump_config}")
        return 0

    for cfg in resolved_configs:
        print(f"\n=== Running {cfg.experiment_name} ({cfg.num_monte_carlo_trials} trials) ===")
        reports, _ = run_experiment_suite(cfg, output_dir=args.output_dir)
        print(format_comparison_table(reports))
        print(f"Saved results to {(args.output_dir / cfg.experiment_name).resolve()}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
