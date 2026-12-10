"""Unified parametric probability distributions and Gaussian-copula samplers.

Every stochastic quantity in the simulator (bursty inter-arrival gaps, tool-call counts,
LLM reasoning durations, tool execution delays, observation tokens, revision invalidation
ratios, and validator latencies) accepts any `DistributionSpec` below so distribution
shapes and tail heaviness can be varied purely through configuration.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Any, Protocol, runtime_checkable

import numpy as np
from scipy.stats import norm, truncnorm


@runtime_checkable
class DistributionSpec(Protocol):
    """Common interface implemented by all configurable probability distributions."""

    def sample_float(self, rng: np.random.Generator) -> float:
        """Draw one floating-point realization from this distribution."""
        ...

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        """Draw one rounded integer realization clamped below by `minimum`."""
        ...

    def expected_value(self) -> float:
        """Return an analytic or approximate mean for planning and diagnostics."""
        ...

    def to_dict(self) -> dict[str, Any]:
        """Serialize this distribution into a YAML/JSON-friendly dictionary."""
        ...


@dataclass(frozen=True)
class ConstantDist:
    """Deterministic constant value (zero variance)."""

    value: float

    def __post_init__(self) -> None:
        if not math.isfinite(self.value):
            raise ValueError(f"ConstantDist.value must be finite, got {self.value}")

    def sample_float(self, rng: np.random.Generator) -> float:
        del rng
        return float(self.value)

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        return float(self.value)

    def to_dict(self) -> dict[str, Any]:
        return {"kind": "constant", "value": float(self.value)}


@dataclass(frozen=True)
class UniformDist:
    """Continuous uniform distribution over [low, high]."""

    low: float
    high: float

    def __post_init__(self) -> None:
        if not (math.isfinite(self.low) and math.isfinite(self.high)):
            raise ValueError("UniformDist bounds must be finite.")
        if self.low > self.high:
            raise ValueError(f"UniformDist requires low <= high, got [{self.low}, {self.high}]")

    def sample_float(self, rng: np.random.Generator) -> float:
        if self.low == self.high:
            return float(self.low)
        return float(rng.uniform(self.low, self.high))

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        return 0.5 * (self.low + self.high)

    def to_dict(self) -> dict[str, Any]:
        return {"kind": "uniform", "low": float(self.low), "high": float(self.high)}


@dataclass(frozen=True)
class TruncatedNormalDist:
    """Exact truncated Gaussian distribution over [low, high]."""

    mean: float
    std: float
    low: float = 0.0
    high: float | None = None

    def __post_init__(self) -> None:
        if self.std < 0.0:
            raise ValueError(f"TruncatedNormalDist.std must be >= 0, got {self.std}")
        if self.high is not None and self.low > self.high:
            raise ValueError(
                f"TruncatedNormalDist requires low <= high, got [{self.low}, {self.high}]"
            )

    def sample_float(self, rng: np.random.Generator) -> float:
        if self.std == 0.0:
            clipped = max(self.low, self.mean)
            return float(min(clipped, self.high) if self.high is not None else clipped)

        lower_z = (self.low - self.mean) / self.std
        upper_z = (self.high - self.mean) / self.std if self.high is not None else float("inf")

        cdf_low = 0.5 * math.erfc(-lower_z / math.sqrt(2.0))
        cdf_high = 1.0 if math.isinf(upper_z) else 0.5 * math.erfc(-upper_z / math.sqrt(2.0))
        if cdf_high - cdf_low >= 0.05:
            while True:
                z = float(rng.standard_normal())
                if lower_z <= z <= upper_z:
                    return self.mean + self.std * z

        draw = truncnorm.rvs(lower_z, upper_z, loc=self.mean, scale=self.std, random_state=rng)
        return float(draw)

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        if self.std == 0.0:
            clipped = max(self.low, self.mean)
            return float(min(clipped, self.high) if self.high is not None else clipped)
        lower_z = (self.low - self.mean) / self.std
        upper_z = (self.high - self.mean) / self.std if self.high is not None else float("inf")
        return float(truncnorm.mean(lower_z, upper_z, loc=self.mean, scale=self.std))

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "truncated_normal",
            "mean": float(self.mean),
            "std": float(self.std),
            "low": float(self.low),
            "high": None if self.high is None else float(self.high),
        }


@dataclass(frozen=True)
class LogNormalDist:
    """Right-skewed heavy-tailed log-normal distribution parameterized by median and log-sigma."""

    median: float
    sigma: float
    low: float = 0.0
    high: float | None = None

    def __post_init__(self) -> None:
        if self.median <= 0.0:
            raise ValueError(f"LogNormalDist.median must be > 0, got {self.median}")
        if self.sigma < 0.0:
            raise ValueError(f"LogNormalDist.sigma must be >= 0, got {self.sigma}")
        if self.high is not None and self.low > self.high:
            raise ValueError(f"LogNormalDist requires low <= high, got [{self.low}, {self.high}]")

    def sample_float(self, rng: np.random.Generator) -> float:
        if self.sigma == 0.0:
            raw = self.median
        else:
            raw = float(rng.lognormal(mean=math.log(self.median), sigma=self.sigma))
        clipped = max(self.low, raw)
        return float(min(clipped, self.high) if self.high is not None else clipped)

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        raw_mean = self.median * math.exp(0.5 * self.sigma * self.sigma)
        clipped = max(self.low, raw_mean)
        return float(min(clipped, self.high) if self.high is not None else clipped)

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "log_normal",
            "median": float(self.median),
            "sigma": float(self.sigma),
            "low": float(self.low),
            "high": None if self.high is None else float(self.high),
        }


@dataclass(frozen=True)
class ExponentialDist:
    """Exponential distribution (memoryless Poisson gaps), parameterized by its mean."""

    mean: float
    low: float = 0.0
    high: float | None = None

    def __post_init__(self) -> None:
        if self.mean <= 0.0:
            raise ValueError(f"ExponentialDist.mean must be > 0, got {self.mean}")
        if self.high is not None and self.low > self.high:
            raise ValueError(f"ExponentialDist requires low <= high, got [{self.low}, {self.high}]")

    def sample_float(self, rng: np.random.Generator) -> float:
        raw = float(rng.exponential(scale=self.mean))
        clipped = max(self.low, raw)
        return float(min(clipped, self.high) if self.high is not None else clipped)

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        clipped = max(self.low, self.mean)
        return float(min(clipped, self.high) if self.high is not None else clipped)

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "exponential",
            "mean": float(self.mean),
            "low": float(self.low),
            "high": None if self.high is None else float(self.high),
        }


@dataclass(frozen=True)
class WeibullDist:
    """Weibull distribution parameterized by exact mean and burstiness shape.

    `shape < 1.0` produces bursty clustered arrivals interspersed with long quiet gaps;
    `shape == 1.0` recovers the memoryless Exponential distribution.
    """

    mean: float
    shape: float = 0.75
    low: float = 0.0
    high: float | None = None

    def __post_init__(self) -> None:
        if self.mean <= 0.0:
            raise ValueError(f"WeibullDist.mean must be > 0, got {self.mean}")
        if self.shape <= 0.0:
            raise ValueError(f"WeibullDist.shape must be > 0, got {self.shape}")
        if self.high is not None and self.low > self.high:
            raise ValueError(f"WeibullDist requires low <= high, got [{self.low}, {self.high}]")

    @property
    def scale(self) -> float:
        return self.mean / math.gamma(1.0 + 1.0 / self.shape)

    def sample_float(self, rng: np.random.Generator) -> float:
        raw = self.scale * float(rng.weibull(self.shape))
        clipped = max(self.low, raw)
        return float(min(clipped, self.high) if self.high is not None else clipped)

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        clipped = max(self.low, self.mean)
        return float(min(clipped, self.high) if self.high is not None else clipped)

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "weibull",
            "mean": float(self.mean),
            "shape": float(self.shape),
            "low": float(self.low),
            "high": None if self.high is None else float(self.high),
        }


@dataclass(frozen=True)
class BetaInvalidationDist:
    """Continuous revision invalidation severity in (0, 1] with point mass at 1.0 (full cancel).

    Unifies minor edits (beta ~ 0.15), major pivots (beta ~ 0.75), and full task cancellations
    (beta = 1.0) into one continuous probability distribution without binary hard cuts.
    """

    cancel_probability: float = 0.30
    alpha: float = 2.0
    beta: float = 3.0

    def __post_init__(self) -> None:
        if not 0.0 <= self.cancel_probability <= 1.0:
            raise ValueError("BetaInvalidationDist.cancel_probability must be in [0.0, 1.0]")
        if self.alpha <= 0.0 or self.beta <= 0.0:
            raise ValueError("BetaInvalidationDist alpha and beta must be > 0")

    def sample_float(self, rng: np.random.Generator) -> float:
        if float(rng.random()) < self.cancel_probability:
            return 1.0
        draw = float(rng.beta(self.alpha, self.beta))
        return max(0.05, min(0.98, draw))

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        beta_mean = self.alpha / (self.alpha + self.beta)
        return self.cancel_probability * 1.0 + (1.0 - self.cancel_probability) * beta_mean

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "beta_invalidation",
            "cancel_probability": float(self.cancel_probability),
            "alpha": float(self.alpha),
            "beta": float(self.beta),
        }


@dataclass(frozen=True)
class BimodalDist:
    """Two-component mixture distribution (e.g., fast responses mixed with deep reasoning bursts)."""

    primary: DistributionSpec
    secondary: DistributionSpec
    secondary_probability: float

    def __post_init__(self) -> None:
        if not 0.0 <= self.secondary_probability <= 1.0:
            raise ValueError(
                "BimodalDist.secondary_probability must be in [0.0, 1.0], "
                f"got {self.secondary_probability}"
            )

    def sample_float(self, rng: np.random.Generator) -> float:
        if float(rng.random()) < self.secondary_probability:
            return self.secondary.sample_float(rng)
        return self.primary.sample_float(rng)

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        return max(minimum, int(round(self.sample_float(rng))))

    def expected_value(self) -> float:
        return (
            (1.0 - self.secondary_probability) * self.primary.expected_value()
            + self.secondary_probability * self.secondary.expected_value()
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "bimodal",
            "primary": self.primary.to_dict(),
            "secondary": self.secondary.to_dict(),
            "secondary_probability": float(self.secondary_probability),
        }


@dataclass(frozen=True)
class IntegerDist:
    """Discrete integer wrapper around any underlying distribution, clamped to [min_value, max_value]."""

    underlying: DistributionSpec
    min_value: int = 0
    max_value: int | None = None

    def __post_init__(self) -> None:
        if self.max_value is not None and self.min_value > self.max_value:
            raise ValueError(
                f"IntegerDist requires min_value <= max_value, "
                f"got [{self.min_value}, {self.max_value}]"
            )

    def sample_float(self, rng: np.random.Generator) -> float:
        return float(self.sample_int(rng, minimum=self.min_value))

    def sample_int(self, rng: np.random.Generator, minimum: int = 0) -> int:
        raw = int(round(self.underlying.sample_float(rng)))
        lower = max(minimum, self.min_value)
        clamped = max(lower, raw)
        if self.max_value is not None:
            clamped = min(clamped, self.max_value)
        return clamped

    def expected_value(self) -> float:
        approx = max(float(self.min_value), self.underlying.expected_value())
        if self.max_value is not None:
            approx = min(approx, float(self.max_value))
        return approx

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": "integer",
            "underlying": self.underlying.to_dict(),
            "min_value": int(self.min_value),
            "max_value": None if self.max_value is None else int(self.max_value),
        }


def sample_float_from_normal_copula(
    dist: DistributionSpec,
    standard_normal_z: float,
    rng: np.random.Generator,
) -> float:
    """Map a standard Gaussian score `z ~ N(0, 1)` to `dist` while preserving exact marginals.

    Enables smooth continuous correlation (Gaussian copula) between task tool-call count M
    and per-step thinking depth without distorting either variable's marginal distribution.
    """
    if isinstance(dist, ConstantDist):
        return dist.value

    if isinstance(dist, LogNormalDist):
        raw = dist.median * math.exp(dist.sigma * standard_normal_z)
        clipped = max(dist.low, raw)
        return float(min(clipped, dist.high) if dist.high is not None else clipped)

    if isinstance(dist, IntegerDist):
        inner = sample_float_from_normal_copula(dist.underlying, standard_normal_z, rng)
        clamped = max(dist.min_value, int(round(inner)))
        if dist.max_value is not None:
            clamped = min(clamped, dist.max_value)
        return float(clamped)

    u = min(1.0 - 1e-12, max(1e-12, 0.5 * math.erfc(-standard_normal_z / math.sqrt(2.0))))

    if isinstance(dist, UniformDist):
        return float(dist.low + u * (dist.high - dist.low))

    if isinstance(dist, ExponentialDist):
        raw = -dist.mean * math.log(1.0 - u)
        clipped = max(dist.low, raw)
        return float(min(clipped, dist.high) if dist.high is not None else clipped)

    if isinstance(dist, WeibullDist):
        raw = dist.scale * ((-math.log(1.0 - u)) ** (1.0 / dist.shape))
        clipped = max(dist.low, raw)
        return float(min(clipped, dist.high) if dist.high is not None else clipped)

    if isinstance(dist, TruncatedNormalDist):
        if dist.std == 0.0:
            clipped = max(dist.low, dist.mean)
            return float(min(clipped, dist.high) if dist.high is not None else clipped)
        lower_z = (dist.low - dist.mean) / dist.std
        upper_z = (dist.high - dist.mean) / dist.std if dist.high is not None else float("inf")
        cdf_low = 0.5 * math.erfc(-lower_z / math.sqrt(2.0))
        cdf_high = 1.0 if math.isinf(upper_z) else 0.5 * math.erfc(-upper_z / math.sqrt(2.0))
        target_p = min(1.0 - 1e-12, max(1e-12, cdf_low + u * max(0.0, cdf_high - cdf_low)))
        return float(dist.mean + dist.std * float(norm.ppf(target_p)))

    if isinstance(dist, BimodalDist):
        p_primary = 1.0 - dist.secondary_probability
        if u < p_primary and p_primary > 0.0:
            sub_u = min(1.0 - 1e-12, max(1e-12, u / p_primary))
            return sample_float_from_normal_copula(dist.primary, float(norm.ppf(sub_u)), rng)
        sub_u = min(
            1.0 - 1e-12,
            max(1e-12, (u - p_primary) / max(1e-12, dist.secondary_probability)),
        )
        return sample_float_from_normal_copula(dist.secondary, float(norm.ppf(sub_u)), rng)

    return dist.sample_float(rng)


def sample_int_from_normal_copula(
    dist: DistributionSpec,
    standard_normal_z: float,
    rng: np.random.Generator,
    minimum: int = 0,
) -> int:
    """Integer counterpart of `sample_float_from_normal_copula`."""
    return max(minimum, int(round(sample_float_from_normal_copula(dist, standard_normal_z, rng))))


def distribution_from_dict(payload: dict[str, Any]) -> DistributionSpec:
    """Deserialize a DistributionSpec from a plain YAML/JSON dictionary."""
    kind = payload.get("kind")
    if kind == "constant":
        return ConstantDist(value=float(payload["value"]))
    if kind == "uniform":
        return UniformDist(low=float(payload["low"]), high=float(payload["high"]))
    if kind == "truncated_normal":
        return TruncatedNormalDist(
            mean=float(payload["mean"]),
            std=float(payload["std"]),
            low=float(payload.get("low", 0.0)),
            high=None if payload.get("high") is None else float(payload["high"]),
        )
    if kind == "log_normal":
        return LogNormalDist(
            median=float(payload["median"]),
            sigma=float(payload["sigma"]),
            low=float(payload.get("low", 0.0)),
            high=None if payload.get("high") is None else float(payload["high"]),
        )
    if kind == "exponential":
        return ExponentialDist(
            mean=float(payload["mean"]),
            low=float(payload.get("low", 0.0)),
            high=None if payload.get("high") is None else float(payload["high"]),
        )
    if kind == "weibull":
        return WeibullDist(
            mean=float(payload["mean"]),
            shape=float(payload.get("shape", 0.75)),
            low=float(payload.get("low", 0.0)),
            high=None if payload.get("high") is None else float(payload["high"]),
        )
    if kind == "beta_invalidation":
        return BetaInvalidationDist(
            cancel_probability=float(payload.get("cancel_probability", 0.30)),
            alpha=float(payload.get("alpha", 2.0)),
            beta=float(payload.get("beta", 3.0)),
        )
    if kind == "bimodal":
        return BimodalDist(
            primary=distribution_from_dict(payload["primary"]),
            secondary=distribution_from_dict(payload["secondary"]),
            secondary_probability=float(payload["secondary_probability"]),
        )
    if kind == "integer":
        return IntegerDist(
            underlying=distribution_from_dict(payload["underlying"]),
            min_value=int(payload.get("min_value", 0)),
            max_value=None if payload.get("max_value") is None else int(payload["max_value"]),
        )
    raise ValueError(f"Unsupported distribution kind: {kind!r}")


def sample_unique_slot_indices(
    rng: np.random.Generator,
    total_slots: int,
    sample_count: int,
    zipf_exponent: float = 0.0,
) -> tuple[int, ...]:
    """Sample distinct abstract state-slot indices in [0, total_slots - 1].

    When `zipf_exponent == 0.0`, slots are sampled uniformly.
    When `zipf_exponent > 0.0`, lower-numbered slots act as realistic hot-spots
    with probability proportional to 1 / (slot_id + 1) ** zipf_exponent.
    """
    if total_slots <= 0 or sample_count <= 0:
        return ()
    effective_count = min(total_slots, sample_count)
    if zipf_exponent <= 0.0:
        chosen = rng.choice(total_slots, size=effective_count, replace=False)
        return tuple(sorted(int(slot) for slot in chosen))

    ranks = np.arange(1, total_slots + 1, dtype=np.float64)
    weights = np.power(ranks, -zipf_exponent)
    probabilities = weights / np.sum(weights)
    chosen = rng.choice(total_slots, size=effective_count, replace=False, p=probabilities)
    return tuple(sorted(int(slot) for slot in chosen))
