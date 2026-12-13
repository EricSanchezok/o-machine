"""Declarative `@scenario` registry with automatic suite discovery under `om_eval.suites`."""

from __future__ import annotations

import importlib
import pkgutil
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from om_eval.client import ControlClient, DataClient, OmCliRunner, SignalRecorder
from om_eval.config import EvalConfig
from om_eval.models import (
    ArbiterDecision,
    ExchangeRecord,
    InvariantCheck,
    Observation,
    ScenarioMetrics,
    TrajectorySpan,
)
from om_eval.sandbox import OmsSandbox

PostGradeHook = Callable[
    [list[TrajectorySpan], list[ArbiterDecision], ScenarioMetrics],
    tuple[list[InvariantCheck], list[Observation]],
]


@dataclass
class ScenarioOutcome:
    """Structured return payload from a scenario coroutine."""

    exchanges: list[ExchangeRecord] = field(default_factory=list)
    invariants: list[InvariantCheck] = field(default_factory=list)
    observations: list[Observation] = field(default_factory=list)
    extra_metrics: dict[str, Any] = field(default_factory=dict)
    allow_stream_errors: bool = False
    wait_bots_on_settle: bool = False
    post_grade: PostGradeHook | None = None


@dataclass
class EvalContext:
    """Isolated runtime context injected into every live scenario execution."""

    cfg: EvalConfig
    sandbox: OmsSandbox
    artifact_dir: Path

    @property
    def control(self) -> ControlClient:
        assert self.sandbox.control is not None
        return self.sandbox.control

    @property
    def signals(self) -> SignalRecorder:
        assert self.sandbox.signals is not None
        return self.sandbox.signals

    @property
    def admin_cli(self) -> OmCliRunner:
        return self.sandbox.admin_cli

    async def open_data_client(
        self,
        *,
        source_id: str | None = None,
        token: str | None = None,
        kind: str = "cli",
    ) -> DataClient:
        return await self.sandbox.open_data_client(source_id=source_id, token=token, kind=kind)

    async def mint_token(self, source_id: str, planes: str = "full") -> str:
        return await self.sandbox.mint_token(source_id, planes=planes)

    async def restart_server(self) -> float:
        return await self.sandbox.restart()

    async def wait_idle(
        self, timeout: float | None = None, *, wait_bots: bool = False
    ) -> dict[str, Any]:
        return await self.sandbox.wait_idle(timeout=timeout, wait_bots=wait_bots)


ScenarioFn = Callable[[EvalContext], Awaitable[ScenarioOutcome]]


@dataclass(frozen=True)
class ScenarioSpec:
    """Registered live E2E scenario metadata and entrypoint."""

    suite: str
    name: str
    description: str
    fn: ScenarioFn
    tags: tuple[str, ...] = ()
    config_overrides: dict[str, Any] = field(default_factory=dict)

    @property
    def full_name(self) -> str:
        return f"{self.suite}/{self.name}"


_REGISTRY: dict[str, ScenarioSpec] = {}
_DISCOVERED = False


def scenario(
    *,
    suite: str,
    name: str,
    description: str,
    tags: list[str] | tuple[str, ...] = (),
    config_overrides: dict[str, Any] | None = None,
) -> Callable[[ScenarioFn], ScenarioFn]:
    """Registers an async live E2E scenario under `<suite>/<name>`."""

    def _decorator(fn: ScenarioFn) -> ScenarioFn:
        spec = ScenarioSpec(
            suite=suite,
            name=name,
            description=description,
            fn=fn,
            tags=tuple(tags),
            config_overrides=dict(config_overrides or {}),
        )
        if spec.full_name in _REGISTRY:
            raise ValueError(f"Duplicate scenario registration: {spec.full_name}")
        _REGISTRY[spec.full_name] = spec
        return fn

    return _decorator


def discover_suites() -> None:
    """Imports every module under `om_eval.suites` once to populate the scenario registry."""
    global _DISCOVERED
    if _DISCOVERED:
        return
    import om_eval.suites as suites_pkg

    for mod_info in pkgutil.iter_modules(suites_pkg.__path__):
        if mod_info.name.startswith("_"):
            continue
        importlib.import_module(f"om_eval.suites.{mod_info.name}")
    _DISCOVERED = True


def list_scenarios(
    *,
    suites: list[str] | None = None,
    names: list[str] | None = None,
    tags: list[str] | None = None,
) -> list[ScenarioSpec]:
    """Returns registered scenarios filtered by optional suite, name (`suite/name` or `name`), or tag."""
    discover_suites()
    suite_set = set(suites) if suites else None
    name_set = set(names) if names else None
    tag_set = set(tags) if tags else None

    selected: list[ScenarioSpec] = []
    for spec in _REGISTRY.values():
        if suite_set is not None and spec.suite not in suite_set:
            continue
        if name_set is not None and spec.name not in name_set and spec.full_name not in name_set:
            continue
        if tag_set is not None and not (tag_set & set(spec.tags)):
            continue
        selected.append(spec)
    return selected
