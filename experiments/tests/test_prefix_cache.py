"""Tests for the 8K-1M prefix-cache tree, physical prefill TTFT, and USD ($) billing."""

from __future__ import annotations

import pytest

from omachine_experiments.config import PrefixCachePricingConfig
from omachine_experiments.distributions import ConstantDist
from omachine_experiments.simulation.prefix_cache import PrefixCacheTree


def test_million_token_prefix_caching_ttft_and_usd_billing() -> None:
    pricing = PrefixCachePricingConfig(
        initial_history_tokens=ConstantDist(1_000_000.0),
        initial_history_prewarmed=True,
        usd_per_million_uncached_input_tokens=2.50,
        cached_prefill_discount=0.10,
        output_token_cost_weight=4.0,
        uncached_prefill_tokens_per_second=20_000.0,
        cached_prefill_tokens_per_second=200_000.0,
    )
    tree = PrefixCacheTree(pricing)
    h0 = tree.initial_history_block

    # Step 1 on branch A: 1M cached ($0.25) + 10K uncached ($0.025) + 5K output ($0.05) = $0.325.
    x1 = tree.allocate_block(10_000)
    step1 = tree.bill_full_step([h0, x1], output_tokens=5_000, generation_thinking_seconds=80.0)
    assert step1.cached_prefill_tokens == 1_000_000
    assert step1.uncached_prefill_tokens == 10_000
    assert step1.prefill_duration_seconds == pytest.approx(
        1_000_000 / 200_000.0 + 10_000 / 20_000.0
    )
    assert step1.total_llm_duration_seconds == pytest.approx(5.5 + 80.0)
    assert step1.cost_usd == pytest.approx(0.25 + 0.025 + 0.05)

    # Concurrent branch B from immutable H_0 + x_2 still gets full 1M KV-cache hit!
    x2 = tree.allocate_block(1_000)
    step_b = tree.bill_full_step([h0, x2], output_tokens=200, generation_thinking_seconds=3.0)
    assert step_b.cached_prefill_tokens == 1_000_000
    assert step_b.uncached_prefill_tokens == 1_000

    # Append-only revocation note + revision on branch A preserves cache on H_0 + x_1 + y_1!
    y1 = tree.allocate_block(8_000)
    _ = tree.bill_full_step([h0, x1, y1], output_tokens=1_000, generation_thinking_seconds=15.0)
    rev_note = tree.allocate_block(48)
    x3 = tree.allocate_block(200)
    step3 = tree.bill_full_step(
        [h0, x1, y1, rev_note, x3], output_tokens=400, generation_thinking_seconds=6.0
    )
    assert step3.cached_prefill_tokens == 1_018_000
    assert step3.uncached_prefill_tokens == 248


def test_partial_preemption_billing_across_prefill_and_decode_phases() -> None:
    pricing = PrefixCachePricingConfig(
        initial_history_tokens=ConstantDist(100_000.0),
        initial_history_prewarmed=True,
        usd_per_million_uncached_input_tokens=2.00,
        cached_prefill_discount=0.10,
        output_token_cost_weight=5.0,
    )
    tree = PrefixCacheTree(pricing)
    x1 = tree.allocate_block(10_000)

    # Prefill = 2.0s, generation = 40.0s; interrupted at t = 12.0s (25% through decode).
    partial = tree.bill_partial_preempted_step(
        context_blocks=[tree.initial_history_block, x1],
        planned_output_tokens=2_000,
        prefill_duration_seconds=2.0,
        generation_duration_seconds=40.0,
        elapsed_step_seconds=12.0,
    )
    assert partial.cached_prefill_tokens == 100_000
    assert partial.uncached_prefill_tokens == 10_000
    assert partial.output_tokens == 500
    expected_units = 0.10 * 100_000 + 10_000 + 5.0 * 500
    assert partial.compute_cost_units == pytest.approx(expected_units)
    assert partial.cost_usd == pytest.approx(pricing.token_units_to_usd(expected_units))
