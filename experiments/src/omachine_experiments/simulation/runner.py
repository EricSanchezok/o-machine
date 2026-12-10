"""Batch CRN experiment runner and CLI entrypoint (`om-sim`).

Executes single presets, custom YAML configs, randomized parameter ensembles, or all paper
suites with deterministic Common Random Numbers, writing config snapshots, raw episode JSONL,
and aggregated summary CSV files into `experiments/results/`.
"""

from __future__ import annotations

import argparse
import csv
import json
from dataclasses import replace
from pathlib import Path
from typing import Any

import numpy as np

from omachine_experiments.config import (
    ImmediateStepPlacement,
    RandomizedEnsembleConfig,
    SimulationExperimentConfig,
)
from omachine_experiments.distributions import (
    BimodalDist,
    DistributionSpec,
    ExponentialDist,
    IntegerDist,
    LogNormalDist,
    TruncatedNormalDist,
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
    list_preset_names,
)
from omachine_experiments.simulation.workload import generate_episode_workload


def _format_sweep_value_label(value: Any) -> Any:
    """Convert DistributionSpec sweep points (e.g. ConstantDist(0.25)) into clean scalar labels."""
    if isinstance(value, DistributionSpec):
        return round(value.expected_value(), 6)
    return value


def _build_thinking_distribution(
    family: str, mean_seconds: float, max_seconds: float
) -> DistributionSpec:
    """Construct a thinking-duration distribution of the requested family around `mean_seconds`."""
    if family == "log_normal":
        # Heavy-tailed right-skewed thinking latency (median below mean, long upper tail).
        return LogNormalDist(
            median=max(0.4, 0.80 * mean_seconds),
            sigma=0.55,
            low=0.3,
            high=max_seconds,
        )
    if family == "bimodal":
        # Fast conversational response (75%) mixed with deep reasoning spikes (25%).
        fast = TruncatedNormalDist(
            mean=max(0.4, 0.55 * mean_seconds),
            std=0.20 * mean_seconds,
            low=0.3,
            high=max_seconds,
        )
        deep = TruncatedNormalDist(
            mean=min(max_seconds * 0.9, 2.35 * mean_seconds),
            std=0.45 * mean_seconds,
            low=0.5,
            high=max_seconds,
        )
        return BimodalDist(primary=fast, secondary=deep, secondary_probability=0.25)

    # Default: TruncatedNormalDist
    return TruncatedNormalDist(
        mean=mean_seconds,
        std=0.35 * mean_seconds,
        low=max(0.3, 0.25 * mean_seconds),
        high=max_seconds,
    )


def sample_randomized_world_config(
    base_config: SimulationExperimentConfig,
    ensemble: RandomizedEnsembleConfig,
    world_seed: int,
) -> SimulationExperimentConfig:
    """Sample one complete operating-world configuration from `RandomizedEnsembleConfig`."""
    rng = np.random.default_rng(world_seed)
    family_idx = int(rng.integers(0, len(ensemble.thinking_distribution_families)))
    family = ensemble.thinking_distribution_families[family_idx]

    arrival_count = int(
        rng.integers(ensemble.arrival_count_range[0], ensemble.arrival_count_range[1] + 1)
    )
    mean_iat = float(rng.uniform(*ensemble.mean_inter_arrival_seconds_range))
    long_prob = float(rng.uniform(*ensemble.long_task_probability_range))
    long_steps_mean = float(rng.uniform(*ensemble.long_task_mean_steps_range))
    long_think_mean = float(rng.uniform(*ensemble.long_task_mean_thinking_seconds_range))
    short_think_mean = float(rng.uniform(*ensemble.short_task_mean_thinking_seconds_range))
    p_conf = float(rng.uniform(*ensemble.pairwise_conflict_probability_range))
    implicit_prob = float(rng.uniform(*ensemble.implicit_dependency_probability_range))
    rev_prob = float(rng.uniform(*ensemble.mid_flight_revision_probability_range))
    p_imm = float(rng.uniform(*ensemble.immediate_write_fraction_range))
    gamma = float(rng.uniform(*ensemble.cached_prefill_discount_range))
    omega = float(rng.uniform(*ensemble.output_token_cost_weight_range))
    tier2_mean_lat = float(rng.uniform(*ensemble.tier2_mean_latency_seconds_range))

    sampled_cfg = replace(
        base_config,
        arrival_stream=replace(
            base_config.arrival_stream,
            arrival_count=arrival_count,
            inter_arrival_seconds=ExponentialDist(mean=mean_iat, low=0.2, high=mean_iat * 6.0),
            long_task_probability=long_prob,
            mid_flight_revision_probability=rev_prob,
        ),
        short_task_profile=replace(
            base_config.short_task_profile,
            thinking_duration_seconds=_build_thinking_distribution(
                family=family, mean_seconds=short_think_mean, max_seconds=18.0
            ),
        ),
        long_task_profile=replace(
            base_config.long_task_profile,
            step_count=IntegerDist(
                TruncatedNormalDist(mean=long_steps_mean, std=2.0, low=3.0, high=20.0),
                min_value=3,
                max_value=20,
            ),
            thinking_duration_seconds=_build_thinking_distribution(
                family=family, mean_seconds=long_think_mean, max_seconds=60.0
            ),
            immediate_fraction_of_writes=p_imm,
            immediate_step_placement=ImmediateStepPlacement.FINAL_STEP,
        ),
        state_contention=replace(
            base_config.state_contention,
            explicit_pairwise_conflict_probability=p_conf,
            implicit_dependency_probability=implicit_prob,
        ),
        prefix_cache_cost=replace(
            base_config.prefix_cache_cost,
            cached_prefill_discount=gamma,
            output_token_cost_weight=omega,
        ),
        validator=replace(
            base_config.validator,
            tier2_latency_seconds=TruncatedNormalDist(
                mean=tier2_mean_lat,
                std=0.25 * tier2_mean_lat,
                low=0.04,
                high=tier2_mean_lat * 2.5,
            ),
        ),
    )
    sampled_cfg.validate()
    return sampled_cfg


def run_experiment_suite(
    config: SimulationExperimentConfig,
    output_dir: Path | None = None,
) -> tuple[list[AggregatedStrategyReport], list[EpisodeMetrics]]:
    """Run all Monte Carlo trials across all strategies and sweep points using CRN."""
    config.validate()
    is_ablation_suite = config.experiment_name == "component_ablations"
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

        # Spawn independent deterministic seeds per trial: (world_seed, workload_seed, validator_seed).
        trial_seqs = point_seed_seqs[point_index].spawn(point_config.num_monte_carlo_trials)
        trial_configs: list[SimulationExperimentConfig] = []
        workloads = []
        validator_seeds: list[int] = []

        for trial_seq in trial_seqs:
            world_child, workload_child, validator_child = trial_seq.spawn(3)
            world_seed = int(world_child.generate_state(1, dtype=np.uint64)[0])
            workload_seed = int(workload_child.generate_state(1, dtype=np.uint64)[0])
            validator_seed = int(validator_child.generate_state(1, dtype=np.uint64)[0])

            trial_cfg = (
                sample_randomized_world_config(
                    point_config, point_config.randomized_ensemble, world_seed
                )
                if is_randomized_ensemble and point_config.randomized_ensemble is not None
                else point_config
            )
            trial_configs.append(trial_cfg)
            workloads.append(generate_episode_workload(trial_cfg, episode_seed=workload_seed))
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
            print(f"  - {name:<30} {cfg.description}")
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
