"""O-Machine reproducible evaluation and discrete-event simulation suite."""

from omachine_experiments.config import (
    ArrivalStreamConfig,
    ConcurrencyStrategy,
    ImmediateStepPlacement,
    ParameterSweepAxis,
    PrefixCacheCostConfig,
    ProtocolRuntimeConfig,
    RandomizedEnsembleConfig,
    SimulationExperimentConfig,
    StateContentionConfig,
    TaskProfileConfig,
    ValidatorErrorMode,
    ValidatorPredicateConfig,
)
from omachine_experiments.distributions import (
    BimodalDist,
    ConstantDist,
    DistributionSpec,
    ExponentialDist,
    IntegerDist,
    LogNormalDist,
    TruncatedNormalDist,
    UniformDist,
)
from omachine_experiments.metrics import (
    AggregatedStrategyReport,
    EpisodeMetrics,
    MetricSummary,
)

__all__ = [
    "AggregatedStrategyReport",
    "ArrivalStreamConfig",
    "BimodalDist",
    "ConcurrencyStrategy",
    "ConstantDist",
    "DistributionSpec",
    "EpisodeMetrics",
    "ExponentialDist",
    "ImmediateStepPlacement",
    "IntegerDist",
    "LogNormalDist",
    "MetricSummary",
    "ParameterSweepAxis",
    "PrefixCacheCostConfig",
    "ProtocolRuntimeConfig",
    "RandomizedEnsembleConfig",
    "SimulationExperimentConfig",
    "StateContentionConfig",
    "TaskProfileConfig",
    "TruncatedNormalDist",
    "UniformDist",
    "ValidatorErrorMode",
    "ValidatorPredicateConfig",
]
