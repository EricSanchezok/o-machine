"""Tests for parametric distributions, Gaussian copula correlation, and config serialization."""

from __future__ import annotations

from pathlib import Path

import numpy as np
import pytest

from omachine_experiments.config import SimulationExperimentConfig
from omachine_experiments.distributions import (
    BetaInvalidationDist,
    BimodalDist,
    ConstantDist,
    ExponentialDist,
    IntegerDist,
    LogNormalDist,
    TruncatedNormalDist,
    UniformDist,
    WeibullDist,
    distribution_from_dict,
    sample_float_from_normal_copula,
    sample_int_from_normal_copula,
    sample_unique_slot_indices,
)
from omachine_experiments.simulation.presets import build_preset_config


def test_distribution_sampling_bounds_and_empirical_means() -> None:
    rng = np.random.default_rng(42)

    const = ConstantDist(7.5)
    assert all(const.sample_float(rng) == 7.5 for _ in range(10))

    unif = UniformDist(low=2.0, high=8.0)
    unif_draws = [unif.sample_float(rng) for _ in range(4000)]
    assert min(unif_draws) >= 2.0 and max(unif_draws) <= 8.0
    assert abs(float(np.mean(unif_draws)) - unif.expected_value()) < 0.15

    trunc = TruncatedNormalDist(mean=18.0, std=9.0, low=5.0, high=60.0)
    trunc_draws = [trunc.sample_float(rng) for _ in range(4000)]
    assert min(trunc_draws) >= 5.0 and max(trunc_draws) <= 60.0
    assert abs(float(np.mean(trunc_draws)) - trunc.expected_value()) < 0.4

    logn = LogNormalDist(median=12.0, sigma=0.5, low=1.0, high=600.0)
    logn_draws = [logn.sample_float(rng) for _ in range(4000)]
    assert min(logn_draws) >= 1.0 and max(logn_draws) <= 600.0
    assert abs(float(np.median(logn_draws)) - 12.0) < 0.5

    weib = WeibullDist(mean=75.0, shape=0.72, low=0.0)
    weib_draws = [weib.sample_float(rng) for _ in range(8000)]
    assert abs(float(np.mean(weib_draws)) - 75.0) < 3.5

    beta_inv = BetaInvalidationDist(cancel_probability=0.30, alpha=2.0, beta=3.0)
    beta_draws = [beta_inv.sample_float(rng) for _ in range(6000)]
    assert all(0.05 <= v <= 1.0 for v in beta_draws)
    assert abs(float(np.mean(beta_draws)) - beta_inv.expected_value()) < 0.03

    bimodal = BimodalDist(
        primary=ConstantDist(2.0),
        secondary=ConstantDist(200.0),
        secondary_probability=0.25,
    )
    bimodal_draws = [bimodal.sample_float(rng) for _ in range(4000)]
    assert abs(float(np.mean(bimodal_draws)) - bimodal.expected_value()) < 3.5

    integer_dist = IntegerDist(UniformDist(0.0, 9.0), min_value=0, max_value=8)
    int_draws = [integer_dist.sample_int(rng) for _ in range(500)]
    assert all(isinstance(v, int) and 0 <= v <= 8 for v in int_draws)


def test_gaussian_copula_induces_positive_correlation_while_preserving_marginals() -> None:
    rng = np.random.default_rng(77)
    tool_dist = IntegerDist(LogNormalDist(median=2.5, sigma=1.0, low=0.0, high=24.0), 0, 24)
    think_dist = LogNormalDist(median=15.0, sigma=1.1, low=1.0, high=600.0)
    alpha = 0.65
    orth = float(np.sqrt(1.0 - alpha * alpha))

    tools: list[int] = []
    thinks: list[float] = []
    for _ in range(4000):
        z_task = float(rng.standard_normal())
        z_think = alpha * z_task + orth * float(rng.standard_normal())
        tools.append(sample_int_from_normal_copula(tool_dist, z_task, rng, minimum=0))
        thinks.append(sample_float_from_normal_copula(think_dist, z_think, rng))

    assert abs(float(np.median(thinks)) - 15.0) < 0.8
    corr = float(np.corrcoef(tools, np.log(thinks))[0, 1])
    assert corr > 0.45


def test_zipf_slot_sampler_concentrates_on_hotspot_slots() -> None:
    rng = np.random.default_rng(123)
    hotspot_hits_uniform = sum(
        1 for _ in range(2000) if 0 in sample_unique_slot_indices(rng, 20, 1, zipf_exponent=0.0)
    )
    hotspot_hits_zipf = sum(
        1 for _ in range(2000) if 0 in sample_unique_slot_indices(rng, 20, 1, zipf_exponent=1.3)
    )
    assert hotspot_hits_zipf > hotspot_hits_uniform * 3


def test_config_yaml_roundtrip_and_dot_path_override(tmp_path: Path) -> None:
    original = build_preset_config("threshold_theta_sweep", trials=25)
    yaml_path = tmp_path / "snapshot.yaml"
    original.to_yaml(yaml_path)
    loaded = SimulationExperimentConfig.from_yaml(yaml_path)

    assert loaded.experiment_name == original.experiment_name
    assert loaded.num_monte_carlo_trials == 25
    assert loaded.validator.commutativity_threshold == pytest.approx(
        original.validator.commutativity_threshold
    )

    overridden = loaded.with_override("validator.commutativity_threshold", 0.05)
    assert overridden.validator.commutativity_threshold == pytest.approx(0.05)
    assert loaded.validator.commutativity_threshold == pytest.approx(0.15)

    for dist in (
        ConstantDist(1.0),
        UniformDist(1.0, 3.0),
        TruncatedNormalDist(10.0, 2.0, 1.0, 20.0),
        LogNormalDist(5.0, 0.5, 0.5, 500.0),
        ExponentialDist(4.0, 0.1, 30.0),
        WeibullDist(60.0, 0.72, 1.0, 600.0),
        BetaInvalidationDist(0.30, 2.0, 3.0),
        BimodalDist(ConstantDist(1.0), ConstantDist(5.0), 0.2),
        IntegerDist(ConstantDist(4.0), 0, 10),
    ):
        assert distribution_from_dict(dist.to_dict()) == dist
