"""Shared 8K-1M prefix-cache tree, physical prefill/decode timing, and USD ($) billing.

Couples shared-history KV-cache prefix hits directly to BOTH wall-clock prefill latency
(TTFT) and real-world API dollar pricing:
    prefill_seconds = cached_tokens / v_cache + uncached_tokens / v_prefill
    step_llm_seconds = prefill_seconds + generation_thinking_seconds
    weighted_units   = discount * cached_tokens + uncached_tokens + weight_out * output_tokens
    cost_usd         = weighted_units * usd_per_million_uncached_input / 1_000_000
"""

from __future__ import annotations

from dataclasses import dataclass, field

from omachine_experiments.config import PrefixCachePricingConfig


@dataclass(frozen=True)
class EventTokenBlock:
    """One immutable history or branch record occupying `token_count` tokens."""

    block_id: int
    token_count: int


@dataclass(frozen=True)
class StepBilling:
    """Token breakdown, Equation (1) units, USD cost, and wall-clock LLM duration for one step."""

    cached_prefill_tokens: int
    uncached_prefill_tokens: int
    output_tokens: int
    prefill_duration_seconds: float
    generation_duration_seconds: float
    total_llm_duration_seconds: float
    compute_cost_units: float
    cost_usd: float


@dataclass
class _PrefixTrieNode:
    children: dict[int, _PrefixTrieNode] = field(default_factory=dict)


class PrefixCacheTree:
    """Append-only event prefix tree modeling KV-cache reuse across concurrent trajectories."""

    def __init__(
        self,
        pricing_config: PrefixCachePricingConfig,
        initial_history_tokens: int | None = None,
    ) -> None:
        self._pricing = pricing_config
        self._root = _PrefixTrieNode()
        self._next_block_id = 1
        self._total_cached_prefill_tokens = 0
        self._total_prefill_tokens = 0

        root_tokens = (
            int(round(pricing_config.initial_history_tokens.expected_value()))
            if initial_history_tokens is None
            else max(0, int(initial_history_tokens))
        )
        self.initial_history_block = EventTokenBlock(block_id=0, token_count=root_tokens)
        if pricing_config.initial_history_prewarmed and root_tokens > 0:
            self._insert_blocks((self.initial_history_block,))

    def allocate_block(self, token_count: int) -> EventTokenBlock:
        """Create a fresh immutable history block with a unique block identifier."""
        block = EventTokenBlock(block_id=self._next_block_id, token_count=max(0, int(token_count)))
        self._next_block_id += 1
        return block

    @property
    def prefix_cache_hit_ratio(self) -> float:
        """Fraction of total prefill tokens served from warm KV prefix cache."""
        if self._total_prefill_tokens <= 0:
            return 1.0
        return self._total_cached_prefill_tokens / self._total_prefill_tokens

    def _insert_blocks(self, blocks: tuple[EventTokenBlock, ...] | list[EventTokenBlock]) -> None:
        node = self._root
        for block in blocks:
            child = node.children.get(block.block_id)
            if child is None:
                child = _PrefixTrieNode()
                node.children[block.block_id] = child
            node = child

    def peek_cached_and_uncached_tokens(
        self, context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...]
    ) -> tuple[int, int]:
        """Inspect cached vs. uncached prefill tokens without mutating the prefix cache."""
        node = self._root
        cached_tokens = 0
        uncached_tokens = 0
        still_matching = True
        for block in context_blocks:
            if still_matching and block.block_id in node.children:
                cached_tokens += block.token_count
                node = node.children[block.block_id]
            else:
                still_matching = False
                uncached_tokens += block.token_count
        return cached_tokens, uncached_tokens

    def _measure_and_warm_prefix(
        self, context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...]
    ) -> tuple[int, int]:
        node = self._root
        cached_tokens = 0
        uncached_tokens = 0
        still_matching = True

        for block in context_blocks:
            if still_matching and block.block_id in node.children:
                cached_tokens += block.token_count
                node = node.children[block.block_id]
            else:
                still_matching = False
                uncached_tokens += block.token_count
                child = _PrefixTrieNode()
                node.children[block.block_id] = child
                node = child

        self._total_cached_prefill_tokens += cached_tokens
        self._total_prefill_tokens += cached_tokens + uncached_tokens
        return cached_tokens, uncached_tokens

    def _prefill_seconds(self, cached_tokens: int, uncached_tokens: int) -> float:
        return (
            cached_tokens / self._pricing.cached_prefill_tokens_per_second
            + uncached_tokens / self._pricing.uncached_prefill_tokens_per_second
        )

    def preview_step_llm_duration_seconds(
        self,
        context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...],
        generation_thinking_seconds: float,
    ) -> tuple[float, float]:
        """Return `(prefill_seconds, total_llm_seconds)` without warming the prefix tree."""
        cached_tokens, uncached_tokens = self.peek_cached_and_uncached_tokens(context_blocks)
        prefill_s = self._prefill_seconds(cached_tokens, uncached_tokens)
        gen_s = max(0.0, float(generation_thinking_seconds))
        return prefill_s, max(1e-6, prefill_s + gen_s)

    def bill_full_step(
        self,
        context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...],
        output_tokens: int,
        generation_thinking_seconds: float,
    ) -> StepBilling:
        """Warm the prefix tree for a completed LLM step and return exact token & USD billing."""
        cached_tokens, uncached_tokens = self._measure_and_warm_prefix(context_blocks)
        prefill_s = self._prefill_seconds(cached_tokens, uncached_tokens)
        gen_s = max(0.0, float(generation_thinking_seconds))
        compute_units = (
            self._pricing.cached_prefill_discount * cached_tokens
            + float(uncached_tokens)
            + self._pricing.output_token_cost_weight * output_tokens
        )
        return StepBilling(
            cached_prefill_tokens=cached_tokens,
            uncached_prefill_tokens=uncached_tokens,
            output_tokens=output_tokens,
            prefill_duration_seconds=prefill_s,
            generation_duration_seconds=gen_s,
            total_llm_duration_seconds=max(1e-6, prefill_s + gen_s),
            compute_cost_units=compute_units,
            cost_usd=self._pricing.token_units_to_usd(compute_units),
        )

    def bill_partial_preempted_step(
        self,
        context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...],
        planned_output_tokens: int,
        prefill_duration_seconds: float,
        generation_duration_seconds: float,
        elapsed_step_seconds: float,
    ) -> StepBilling:
        """Bill an interrupted LLM call proportionally across prefill and generation phases."""
        elapsed = max(0.0, float(elapsed_step_seconds))
        if prefill_duration_seconds > 0.0 and elapsed < prefill_duration_seconds:
            # Interrupted mid-prefill before decode finished: charge proportional prefill, 0 output.
            prefill_ratio = elapsed / prefill_duration_seconds
            cached_raw, uncached_raw = self.peek_cached_and_uncached_tokens(context_blocks)
            cached_tokens = int(round(cached_raw * prefill_ratio))
            uncached_tokens = int(round(uncached_raw * prefill_ratio))
            self._total_cached_prefill_tokens += cached_tokens
            self._total_prefill_tokens += cached_tokens + uncached_tokens
            partial_output_tokens = 0
            paid_prefill_s = elapsed
            paid_gen_s = 0.0
        else:
            # Prefill completed (warming KV cache); charge full prefill + partial decode tokens.
            cached_tokens, uncached_tokens = self._measure_and_warm_prefix(context_blocks)
            gen_elapsed = max(0.0, elapsed - prefill_duration_seconds)
            gen_ratio = (
                min(1.0, gen_elapsed / generation_duration_seconds)
                if generation_duration_seconds > 0.0
                else 1.0
            )
            partial_output_tokens = int(round(planned_output_tokens * gen_ratio))
            paid_prefill_s = prefill_duration_seconds
            paid_gen_s = min(generation_duration_seconds, gen_elapsed)

        compute_units = (
            self._pricing.cached_prefill_discount * cached_tokens
            + float(uncached_tokens)
            + self._pricing.output_token_cost_weight * partial_output_tokens
        )
        return StepBilling(
            cached_prefill_tokens=cached_tokens,
            uncached_prefill_tokens=uncached_tokens,
            output_tokens=partial_output_tokens,
            prefill_duration_seconds=paid_prefill_s,
            generation_duration_seconds=paid_gen_s,
            total_llm_duration_seconds=paid_prefill_s + paid_gen_s,
            compute_cost_units=compute_units,
            cost_usd=self._pricing.token_units_to_usd(compute_units),
        )


def compute_standalone_reference(
    pricing_config: PrefixCachePricingConfig,
    arrival_input_tokens: int,
    step_quadruples: list[tuple[int, int, float, float]],
    initial_history_tokens: int | None = None,
) -> tuple[float, float, float]:
    """Compute contention-free standalone latency (s), Eq. (1) cost units, and USD ($) cost.

    Each item in `step_quadruples` is:
        (observation_input_tokens, output_generation_tokens, generation_thinking_seconds, tool_seconds)
    """
    cache_tree = PrefixCacheTree(
        pricing_config=pricing_config,
        initial_history_tokens=initial_history_tokens,
    )
    context_blocks: list[EventTokenBlock] = [
        cache_tree.initial_history_block,
        cache_tree.allocate_block(arrival_input_tokens),
    ]
    total_latency_seconds = 0.0
    total_compute_units = 0.0
    total_cost_usd = 0.0

    for obs_tokens, out_tokens, gen_thinking_seconds, tool_seconds in step_quadruples:
        billing = cache_tree.bill_full_step(
            context_blocks=context_blocks,
            output_tokens=out_tokens,
            generation_thinking_seconds=gen_thinking_seconds,
        )
        total_latency_seconds += billing.total_llm_duration_seconds + tool_seconds
        total_compute_units += billing.compute_cost_units
        total_cost_usd += billing.cost_usd
        context_blocks.append(cache_tree.allocate_block(out_tokens + obs_tokens))

    return (
        max(1e-9, total_latency_seconds),
        max(1e-9, total_compute_units),
        max(1e-12, total_cost_usd),
    )
