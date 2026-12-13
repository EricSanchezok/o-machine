"""Offline unit tests for `evals/default.toml` loading, overrides, and suite auto-discovery."""

from __future__ import annotations

from om_eval.config import DEFAULT_CONFIG_PATH, load_config
from om_eval.registry import list_scenarios
from om_eval.sandbox import _render_oms_config_toml


def test_default_toml_loads_cleanly_and_renders_valid_oms_config() -> None:
    cfg = load_config(DEFAULT_CONFIG_PATH)
    assert cfg.server.storage == "sqlite_fs"
    assert cfg.oracle.default_model == "deepseek/deepseek-flash"
    assert cfg.oracle.arbiter_model == "deepseek/deepseek-flash"
    assert cfg.foreground.max_concurrent_trajectories == 4
    assert cfg.foreground.arrival_conflict_threshold == 0.80
    assert cfg.foreground.validation_conflict_threshold == 0.05

    overridden = cfg.with_overrides(
        {
            "foreground": {"max_concurrent_trajectories": 2},
            "oracle": {
                "utility_model": "deepseek/deepseek-flash",
                "default_reasoning_effort": "max",
                "bot_reasoning_effort": "max",
                "utility_reasoning_effort": "low",
                "arbiter_reasoning_effort": "low",
            },
        }
    )
    assert overridden.foreground.max_concurrent_trajectories == 2
    assert cfg.foreground.max_concurrent_trajectories == 4

    toml_text = _render_oms_config_toml(overridden, "127.0.0.1:19999")
    assert 'backend = "sqlite_fs"' in toml_text
    assert "max_concurrent_trajectories = 2" in toml_text
    assert 'utility_model = "deepseek/deepseek-flash"' in toml_text
    assert 'arbiter_model = "deepseek/deepseek-flash"' in toml_text
    assert 'default_reasoning_effort = "max"' in toml_text
    assert 'bot_reasoning_effort = "max"' in toml_text
    assert 'utility_reasoning_effort = "low"' in toml_text
    assert 'arbiter_reasoning_effort = "low"' in toml_text
    assert "DEEPSEEK_API_KEY" not in toml_text  # uses env discovery without leaking secrets


def test_registry_discovers_both_suites_and_filters_accurately() -> None:
    all_specs = list_scenarios()
    assert len(all_specs) == 12

    conc = list_scenarios(suites=["concurrency"])
    runtime = list_scenarios(suites=["runtime"])
    assert len(conc) == 8
    assert len(runtime) == 4

    by_name = list_scenarios(names=["cli_concurrent_ask_isolation"])
    assert len(by_name) == 1
    assert by_name[0].full_name == "runtime/cli_concurrent_ask_isolation"

    smoke = list_scenarios(tags=["smoke"])
    assert {s.name for s in smoke} == {
        "commute_independent_overtake",
        "cli_concurrent_ask_isolation",
    }
