"""Batch CRN experiment runner and CLI entrypoint (`om-sim`).

Executes single presets, custom YAML configs, or all paper regimes with deterministic
Common Random Numbers, writing self-contained config snapshots, raw episode JSONL, and
aggregated summary CSV files into `experiments/results/`.
"""

from __future__ import annotations

import argparse
import csv
import json
from dataclasses import replace
from pathlib import Path
from typing import Any

import numpy as np

from omachine_experiments.config import SimulationExperimentConfig
from omachine_experiments.distributions import DistributionSpec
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


def run_experiment_suite(
    config: SimulationExperimentConfig,
    output_dir: Path | None = None,
) -> tuple[list[AggregatedStrategyReport], list[EpisodeMetrics]]:
    """Run all Monte Carlo trials across all strategies and sweep points using CRN."""
    config.validate()
    is_ablation_suite = config.experiment_name == "component_ablations"

    sweep_values: list[Any]
    sweep_path: str | None
    if config.sweep_axis is not None:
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

        # Spawn independent deterministic seeds per trial: (workload_seed, validator_seed).
        trial_seqs = point_seed_seqs[point_index].spawn(point_config.num_monte_carlo_trials)
        workloads = []
        validator_seeds = []
        for trial_seq in trial_seqs:
            workload_child, validator_child = trial_seq.spawn(2)
            workload_seed = int(workload_child.generate_state(1, dtype=np.uint64)[0])
            validator_seed = int(validator_child.generate_state(1, dtype=np.uint64)[0])
            workloads.append(generate_episode_workload(point_config, episode_seed=workload_seed))
            validator_seeds.append(validator_seed)

        if is_ablation_suite:
            variants = component_ablation_variants(point_config.protocol)
            for variant in variants:
                variant_cfg = replace(point_config, protocol=variant.protocol)
                variant_episodes = [
                    run_single_episode(
                        config=variant_cfg,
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
                strategy_cfg = point_config.with_strategy(strategy)
                strategy_episodes = [
                    run_single_episode(
                        config=strategy_cfg,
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

    # 1. Exact YAML config snapshot for 100% reproducibility.
    config.to_yaml(exp_dir / "config_snapshot.yaml")

    # 2. Aggregated summary CSV (consumed by plotting scripts and LaTeX tables).
    summary_path = exp_dir / "summary.csv"
    rows = [report.to_flat_row() for report in reports]
    if rows:
        with summary_path.open("w", newline="", encoding="utf-8") as handle:
            writer = csv.DictWriter(handle, fieldnames=list(rows[0].keys()))
            writer.writeheader()
            writer.writerows(rows)

    # 3. Per-episode raw JSONL for deep post-run inspection.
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
        help="List all built-in Section 5.1 & 5.3 experiment presets and exit.",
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
            print(f"  - {name:<26} {cfg.description}")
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
