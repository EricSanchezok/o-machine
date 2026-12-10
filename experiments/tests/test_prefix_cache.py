"""Tests for the prefix-cache tree and Equation (1) compute cost accounting."""

from __future__ import annotations

import pytest

from omachine_experiments.config import PrefixCacheCostConfig
from omachine_experiments.simulation.prefix_cache import PrefixCacheTree


def test_equation_one_prefix_caching_and_concurrent_branch_reuse() -> None:
    cost_cfg = PrefixCacheCostConfig(
        initial_history_tokens=1000,
        initial_history_prewarmed=True,
        cached_prefill_discount=0.1,
        output_token_cost_weight=4.0,
    )
    tree = PrefixCacheTree(cost_cfg)
    h0 = tree.initial_history_block

    # Step 1 on branch A: H_0 (1000 cached) + x_1 (100 uncached) -> output 200.
    x1 = tree.allocate_block(100)
    step1 = tree.bill_full_step([h0, x1], output_tokens=200, sampled_thinking_seconds=5.0)
    assert step1.cached_prefill_tokens == 1000
    assert step1.uncached_prefill_tokens == 100
    assert step1.compute_cost == pytest.approx(0.1 * 1000 + 100 + 4.0 * 200)

    # Concurrent branch B starts from immutable H_0 + x_2: still gets full cache hit on H_0!
    x2 = tree.allocate_block(50)
    step_b = tree.bill_full_step([h0, x2], output_tokens=100, sampled_thinking_seconds=2.0)
    assert step_b.cached_prefill_tokens == 1000
    assert step_b.uncached_prefill_tokens == 50
    assert step_b.compute_cost == pytest.approx(0.1 * 1000 + 50 + 4.0 * 100)

    # Step 2 on branch A appends y_1 (300 tokens): H_0 + x_1 (1100 tokens) are now cached!
    y1 = tree.allocate_block(300)
    step2 = tree.bill_full_step([h0, x1, y1], output_tokens=150, sampled_thinking_seconds=5.0)
    assert step2.cached_prefill_tokens == 1100
    assert step2.uncached_prefill_tokens == 300
    assert step2.compute_cost == pytest.approx(0.1 * 1100 + 300 + 4.0 * 150)

    # Append-only revocation note + revision on branch A preserves cache on H_0 + x_1 + y_1 (1400)!
    rev_note = tree.allocate_block(32)
    x3 = tree.allocate_block(80)
    step3 = tree.bill_full_step(
        [h0, x1, y1, rev_note, x3], output_tokens=120, sampled_thinking_seconds=4.0
    )
    assert step3.cached_prefill_tokens == 1400
    assert step3.uncached_prefill_tokens == 112


def test_partial_preemption_billing_scales_output_tokens_linearly() -> None:
    cost_cfg = PrefixCacheCostConfig(
        initial_history_tokens=500,
        initial_history_prewarmed=True,
        cached_prefill_discount=0.2,
        output_token_cost_weight=5.0,
    )
    tree = PrefixCacheTree(cost_cfg)
    x1 = tree.allocate_block(100)

    partial = tree.bill_partial_preempted_step(
        context_blocks=[tree.initial_history_block, x1],
        planned_output_tokens=400,
        elapsed_thinking_ratio=0.25,
    )
    assert partial.cached_prefill_tokens == 500
    assert partial.uncached_prefill_tokens == 100
    assert partial.output_tokens == 100
    assert partial.compute_cost == pytest.approx(0.2 * 500 + 100 + 5.0 * 100)
