"""Typed configuration loader for `evals/default.toml` and per-scenario overrides."""

from __future__ import annotations

import os
import shutil
import tomllib
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

EVALS_ROOT = Path(__file__).resolve().parents[2]
REPO_ROOT = EVALS_ROOT.parent
DEFAULT_CONFIG_PATH = EVALS_ROOT / "default.toml"


class ServerConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    storage: Literal["sqlite_fs", "in_memory"] = "sqlite_fs"
    bind_host: str = "127.0.0.1"
    oms_bin: str = "auto"
    om_bin: str = "auto"
    log_level: str = "info"


ReasoningEffort = Literal["off", "low", "medium", "high", "max"]


class OracleConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    discover_from_env: bool = True
    provider: str = "deepseek"
    protocol: Literal["open_ai_chat", "open_ai_responses", "anthropic", "gemini"] = "open_ai_chat"
    base_url: str = "https://api.deepseek.com"
    api_key_env: str = "DEEPSEEK_API_KEY"
    default_model: str = "deepseek/deepseek-flash"
    bot_model: str = "deepseek/deepseek-flash"
    utility_model: str | None = None
    arbiter_model: str = "deepseek/deepseek-flash"
    default_reasoning_effort: ReasoningEffort | None = None
    bot_reasoning_effort: ReasoningEffort | None = None
    utility_reasoning_effort: ReasoningEffort | None = None
    arbiter_reasoning_effort: ReasoningEffort | None = None


class ForegroundConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    max_concurrent_trajectories: int = Field(default=4, ge=1, le=32)
    max_rebase_retries: int = Field(default=3, ge=1, le=16)
    arrival_conflict_threshold: float = Field(default=0.80, gt=0.0, le=1.0)
    validation_conflict_threshold: float = Field(default=0.05, gt=0.0, le=1.0)


class RunConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    runs: int = Field(default=1, ge=1, le=20)
    max_parallel_scenarios: int = Field(default=4, ge=1, le=16)
    scenario_timeout_secs: int = Field(default=180, ge=10, le=1800)
    settle_timeout_secs: int = Field(default=25, ge=2, le=300)
    output_dir: str = "runs"


class EvalConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    server: ServerConfig = Field(default_factory=ServerConfig)
    oracle: OracleConfig = Field(default_factory=OracleConfig)
    foreground: ForegroundConfig = Field(default_factory=ForegroundConfig)
    run: RunConfig = Field(default_factory=RunConfig)

    @model_validator(mode="after")
    def _validate_models(self) -> EvalConfig:
        for field_name in ("default_model", "bot_model", "arbiter_model"):
            val = getattr(self.oracle, field_name).strip()
            if not val:
                raise ValueError(f"oracle.{field_name} must not be empty")
        if self.oracle.utility_model is not None and not self.oracle.utility_model.strip():
            raise ValueError("oracle.utility_model must not be empty when set")
        return self

    def with_overrides(self, overrides: dict[str, Any] | None) -> EvalConfig:
        """Returns a deep-merged copy applying nested scenario/CLI overrides."""
        if not overrides:
            return self.model_copy(deep=True)
        merged = self.model_dump()
        _deep_merge(merged, overrides)
        return EvalConfig.model_validate(merged)

    def resolve_output_dir(self, base_dir: Path | None = None) -> Path:
        root = base_dir if base_dir is not None else EVALS_ROOT
        p = Path(self.run.output_dir)
        return p if p.is_absolute() else (root / p)

    def resolve_binary(self, name: Literal["oms", "om"]) -> Path:
        configured = self.server.oms_bin if name == "oms" else self.server.om_bin
        if configured != "auto":
            candidate = Path(configured).expanduser()
            if candidate.is_file():
                return candidate.resolve()
            found = shutil.which(configured)
            if found:
                return Path(found).resolve()
            raise FileNotFoundError(f"Configured {name} binary not found: {configured}")

        # Prefer installed PATH binary if newer than or equal to workspace build; check cargo bin + repo target.
        candidates: list[Path] = []
        which_path = shutil.which(name)
        if which_path:
            candidates.append(Path(which_path).resolve())
        for rel in (
            REPO_ROOT / "target" / "release" / name,
            REPO_ROOT / "target" / "debug" / name,
        ):
            if rel.is_file():
                candidates.append(rel.resolve())
        if not candidates:
            raise FileNotFoundError(
                f"Could not locate `{name}` binary in PATH or {REPO_ROOT / 'target'}. "
                f"Install via `cargo install --path apps/{'server' if name == 'oms' else 'cli'} --force`."
            )
        # Pick the most recently built executable so fresh local installs/builds always win.
        candidates.sort(key=lambda p: p.stat().st_mtime, reverse=True)
        return candidates[0]

    def require_api_key(self) -> str:
        env_var = self.oracle.api_key_env.strip()
        if not env_var:
            raise ValueError("oracle.api_key_env must not be empty")
        value = os.environ.get(env_var, "").strip()
        if not value:
            raise RuntimeError(
                f"Missing required environment variable `{env_var}` for provider `{self.oracle.provider}`. "
                f"Export `{env_var}` before running live E2E evaluations."
            )
        return value


def load_config(path: Path | None = None) -> EvalConfig:
    """Loads and validates an `EvalConfig` from TOML (defaults to `evals/default.toml`)."""
    cfg_path = path if path is not None else DEFAULT_CONFIG_PATH
    raw = tomllib.loads(cfg_path.read_text(encoding="utf-8"))
    return EvalConfig.model_validate(raw)


def _deep_merge(dst: dict[str, Any], src: dict[str, Any]) -> None:
    for key, value in src.items():
        if isinstance(value, dict) and isinstance(dst.get(key), dict):
            _deep_merge(dst[key], value)
        else:
            dst[key] = value
