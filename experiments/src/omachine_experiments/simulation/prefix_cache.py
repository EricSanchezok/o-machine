"""Shared prefix-cache tree and Equation (1) token/compute cost model.

Tracks exact cached vs uncached event-block prefixes across concurrent trajectories:
    cost(H, y) = cached_prefill_discount * l(H_pre)
                 + l(H_suf)
                 + output_token_cost_weight * l(y)
"""

from __future__ import annotations

from dataclasses import dataclass, field

from omachine_experiments.config import PrefixCacheCostConfig


@dataclass(frozen=True)
class EventTokenBlock:
    """One immutable history or branch record occupying `token_count` tokens."""

    block_id: int
    token_count: int


@dataclass(frozen=True)
class StepBilling:
    """Token breakdown, compute cost, and thinking latency for one model invocation."""

    cached_prefill_tokens: int
    uncached_prefill_tokens: int
    output_tokens: int
    compute_cost: float
    thinking_duration_seconds: float


@dataclass
class _PrefixTrieNode:
    children: dict[int, _PrefixTrieNode] = field(default_factory=dict)


class PrefixCacheTree:
    """Append-only event prefix tree modeling KV-cache reuse across trajectories."""

    def __init__(
        self,
        cost_config: PrefixCacheCostConfig,
        initial_history_tokens: int | None = None,
    ) -> None:
        self._cost_config = cost_config
        self._root = _PrefixTrieNode()
        self._next_block_id = 1
        self._total_cached_prefill_tokens = 0
        self._total_prefill_tokens = 0

        root_tokens = (
            cost_config.initial_history_tokens
            if initial_history_tokens is None
            else initial_history_tokens
        )
        self.initial_history_block = EventTokenBlock(block_id=0, token_count=root_tokens)
        if cost_config.initial_history_prewarmed and root_tokens > 0:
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

    def preview_thinking_duration_seconds(
        self,
        context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...],
        planned_output_tokens: int,
        sampled_thinking_seconds: float,
    ) -> float:
        """Estimate step thinking duration without mutating cache state."""
        if not self._cost_config.couple_thinking_time_to_tokens:
            return max(0.0, float(sampled_thinking_seconds))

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

        prefill_seconds = (
            cached_tokens / self._cost_config.cached_prefill_tokens_per_second
            + uncached_tokens / self._cost_config.uncached_prefill_tokens_per_second
        )
        decode_seconds = planned_output_tokens / self._cost_config.decode_tokens_per_second
        return max(1e-6, prefill_seconds + decode_seconds)

    def bill_full_step(
        self,
        context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...],
        output_tokens: int,
        sampled_thinking_seconds: float,
    ) -> StepBilling:
        """Record a completed model step in the prefix tree and return exact Eq. (1) cost."""
        cached_tokens, uncached_tokens = self._measure_and_warm_prefix(context_blocks)
        compute_cost = (
            self._cost_config.cached_prefill_discount * cached_tokens
            + float(uncached_tokens)
            + self._cost_config.output_token_cost_weight * output_tokens
        )
        if self._cost_config.couple_thinking_time_to_tokens:
            thinking_seconds = max(
                1e-6,
                cached_tokens / self._cost_config.cached_prefill_tokens_per_second
                + uncached_tokens / self._cost_config.uncached_prefill_tokens_per_second
                + output_tokens / self._cost_config.decode_tokens_per_second,
            )
        else:
            thinking_seconds = max(0.0, float(sampled_thinking_seconds))

        return StepBilling(
            cached_prefill_tokens=cached_tokens,
            uncached_prefill_tokens=uncached_tokens,
            output_tokens=output_tokens,
            compute_cost=compute_cost,
            thinking_duration_seconds=thinking_seconds,
        )

    def bill_partial_preempted_step(
        self,
        context_blocks: list[EventTokenBlock] | tuple[EventTokenBlock, ...],
        planned_output_tokens: int,
        elapsed_thinking_ratio: float,
    ) -> StepBilling:
        """Bill an interrupted model step that already paid prefill and partial output tokens."""
        clamped_ratio = max(0.0, min(1.0, float(elapsed_thinking_ratio)))
        partial_output_tokens = int(round(planned_output_tokens * clamped_ratio))
        cached_tokens, uncached_tokens = self._measure_and_warm_prefix(context_blocks)
        compute_cost = (
            self._cost_config.cached_prefill_discount * cached_tokens
            + float(uncached_tokens)
            + self._cost_config.output_token_cost_weight * partial_output_tokens
        )
        return StepBilling(
            cached_prefill_tokens=cached_tokens,
            uncached_prefill_tokens=uncached_tokens,
            output_tokens=partial_output_tokens,
            compute_cost=compute_cost,
            thinking_duration_seconds=0.0,
        )


def compute_standalone_reference(
    cost_config: PrefixCacheCostConfig,
    arrival_input_tokens: int,
    step_triples: list[tuple[int, int, float, float]],
) -> tuple[float, float]:
    """Compute exact contention-free standalone latency (tau_i) and compute cost C_ideal(x_i).

    Each item in `step_triples` is:
        (observation_input_tokens, output_generation_tokens, thinking_seconds, tool_seconds)
    """
    cache_tree = PrefixCacheTree(cost_config=cost_config)
    context_blocks: list[EventTokenBlock] = [
        cache_tree.initial_history_block,
        cache_tree.allocate_block(arrival_input_tokens),
    ]
    total_latency_seconds = 0.0
    total_compute_cost = 0.0

    for obs_tokens, out_tokens, thinking_seconds, tool_seconds in step_triples:
        billing = cache_tree.bill_full_step(
            context_blocks=context_blocks,
            output_tokens=out_tokens,
            sampled_thinking_seconds=thinking_seconds,
        )
        total_latency_seconds += billing.thinking_duration_seconds + tool_seconds
        total_compute_cost += billing.compute_cost
        context_blocks.append(cache_tree.allocate_block(out_tokens + obs_tokens))

    return max(1e-9, total_latency_seconds), max(1e-9, total_compute_cost)
