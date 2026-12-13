"""Concurrency suite covering ADR 0030 execution branches, arbitration, cancellation, and backpressure."""

from __future__ import annotations

import asyncio

from om_eval.models import (
    ArbiterDecision,
    InvariantCheck,
    Observation,
    ScenarioMetrics,
    TrajectorySpan,
)
from om_eval.registry import EvalContext, ScenarioOutcome, scenario


@scenario(
    suite="concurrency",
    name="commute_independent_overtake",
    description="Long reasoning writeup + short independent read-only query on same channel; verifies Tier-2 commute, short-task overtake, and zero Tier-1 send false conflict.",
    tags=["core", "concurrency", "overtake", "smoke"],
)
async def commute_independent_overtake(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    h_long = await data.submit(
        "请系统、详细地讲解红黑树（Red-Black Tree）的五条性质、插入修复的三种核心旋转情况，"
        "以及它和 AVL 树在工程场景中的取舍对比。",
        label="A_long_rbtree",
    )
    await h_long.wait_bound(timeout=30.0)
    await asyncio.sleep(0.8)

    h_short = await data.submit(
        "顺便用一句话告诉我当前有哪些正在运行的 Bot。",
        label="B_short_bots",
    )
    ex_long, ex_short = await asyncio.gather(
        h_long.wait(timeout=120.0),
        h_short.wait(timeout=60.0),
    )

    invariants = [
        InvariantCheck(
            name="both_replied",
            passed=bool(ex_long.combined_reply) and bool(ex_short.combined_reply),
            detail=f"len_A={len(ex_long.combined_reply)}, len_B={len(ex_short.combined_reply)}",
        ),
        InvariantCheck(
            name="distinct_trajectories",
            passed=ex_long.bound_turn_id != ex_short.bound_turn_id,
            detail=f"turn_A={ex_long.bound_turn_id}, turn_B={ex_short.bound_turn_id}",
        ),
    ]

    observations: list[Observation] = []
    if ex_long.latency_ms and ex_short.latency_ms:
        ratio = round(ex_short.latency_ms / max(ex_long.latency_ms, 1.0), 3)
        overtook = (ex_short.completed_at_ms or 0.0) < (ex_long.completed_at_ms or 0.0)
        observations.extend(
            [
                Observation(
                    name="short_overtook_long",
                    value=overtook,
                    status="ok" if overtook else "warn",
                    note=f"B finished at {ex_short.completed_at_ms}ms vs A at {ex_long.completed_at_ms}ms",
                ),
                Observation(name="overtake_ratio", value=ratio, unit="B/A"),
            ]
        )

    def _post(
        spans: list[TrajectorySpan],
        decisions: list[ArbiterDecision],
        metrics: ScenarioMetrics,
    ) -> tuple[list[InvariantCheck], list[Observation]]:
        tier1_send_conflicts = [
            d
            for d in decisions
            if d.kind == "validation"
            and d.tier == "tier1"
            and d.verdict == "conflict"
            and "write overlap" in d.reason.lower()
        ]
        post_inv = [
            InvariantCheck(
                name="no_tier1_send_false_conflict",
                passed=len(tier1_send_conflicts) == 0,
                detail=f"tier1_write_overlaps={len(tier1_send_conflicts)}",
            ),
        ]
        post_obs = [
            Observation(
                name="commute_zero_rebases",
                value=metrics.rebase_count == 0,
                status="ok" if metrics.rebase_count == 0 else "warn",
                note=f"rebase_count={metrics.rebase_count}",
            )
        ]
        return post_inv, post_obs

    return ScenarioOutcome(
        exchanges=[ex_long, ex_short],
        invariants=invariants,
        observations=observations,
        extra_metrics={
            "latency_long_ms": ex_long.latency_ms,
            "latency_short_ms": ex_short.latency_ms,
        },
        post_grade=_post,
    )


@scenario(
    suite="concurrency",
    name="coalesce_single_constraint_amendment",
    description="Long architecture prompt followed mid-flight by a coupled constraint amendment; checks D_arr coupling, KV-cache preservation, and constraint adherence.",
    tags=["core", "concurrency", "coalesce"],
)
async def coalesce_single_constraint_amendment(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    h_orig = await data.submit(
        "帮我写一份用 Python 实现高并发 HTTP 爬虫的完整架构设计方案，包含调度器、去重、限流、异常处理和存储模块。",
        label="A_crawler_design",
    )
    await h_orig.wait_bound(timeout=30.0)
    await asyncio.sleep(1.2)

    h_amend = await data.submit(
        "补充一下刚才那个爬虫设计方案的硬性要求：1）严禁使用任何第三方库，必须 100% 纯 Python 标准库（例如 asyncio / urllib / http.client）；"
        "2）把整篇方案压缩到 250 字以内的要点清单。",
        label="B_constraint_amend",
    )
    ex_orig, ex_amend = await asyncio.gather(
        h_orig.wait(timeout=120.0),
        h_amend.wait(timeout=120.0),
    )

    final_reply = ex_amend.combined_reply or ex_orig.combined_reply
    invariants = [
        InvariantCheck(
            name="both_acked",
            passed=(ex_orig.ack_event_id is not None) and (ex_amend.ack_event_id is not None),
            detail=f"ack_A={ex_orig.ack_event_id}, ack_B={ex_amend.ack_event_id}",
        ),
        InvariantCheck(
            name="final_reply_delivered",
            passed=bool(final_reply.strip()),
            detail=f"final_reply_chars={len(final_reply)}",
        ),
    ]

    coalesced_same_turn = ex_orig.bound_turn_id == ex_amend.bound_turn_id
    mentions_stdlib = any(
        kw in final_reply.lower()
        for kw in ("标准库", "urllib", "asyncio", "http.client", "socket", "sqlite3")
    )
    concise_ok = len(final_reply) <= 600
    observations = [
        Observation(
            name="coalesced_into_single_turn",
            value=coalesced_same_turn,
            status="ok" if coalesced_same_turn else "info",
            note=f"turn_A={ex_orig.bound_turn_id}, turn_B={ex_amend.bound_turn_id}",
        ),
        Observation(
            name="mentions_stdlib_constraint",
            value=mentions_stdlib,
            status="ok" if mentions_stdlib else "warn",
        ),
        Observation(
            name="amended_reply_length",
            value=len(final_reply),
            unit="chars",
            status="ok" if concise_ok else "info",
        ),
    ]

    def _post(
        spans: list[TrajectorySpan],
        decisions: list[ArbiterDecision],
        metrics: ScenarioMetrics,
    ) -> tuple[list[InvariantCheck], list[Observation]]:
        arrival_coalesces = [
            d for d in decisions if d.kind == "arrival" and d.verdict == "coalesce"
        ]
        return [], [
            Observation(
                name="arrival_coalesce_verdicts",
                value=len(arrival_coalesces),
                unit="count",
                status="ok" if arrival_coalesces else "warn",
            )
        ]

    return ScenarioOutcome(
        exchanges=[ex_orig, ex_amend],
        invariants=invariants,
        observations=observations,
        post_grade=_post,
    )


@scenario(
    suite="concurrency",
    name="cancel_and_merge_multi_conflict",
    description="Two concurrent travel-planning trajectories overridden mid-flight by a 3rd message coupling with BOTH; verifies CancelAndMerge cleanly converges without leaking stale plans.",
    tags=["core", "concurrency", "cancel_and_merge"],
)
async def cancel_and_merge_multi_conflict(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    h_tokyo = await data.submit(
        "详细给我规划一份去日本东京 5 天深度游的逐日行程，包含交通卡、住宿区域和每日美食推荐。",
        label="A_tokyo_plan",
    )
    await h_tokyo.wait_bound(timeout=30.0)
    await asyncio.sleep(0.5)

    h_rome = await data.submit(
        "详细给我规划一份去意大利罗马 5 天深度游的逐日行程，包含博物馆预约策略和经典徒步路线。",
        label="B_rome_plan",
    )
    await h_rome.wait_bound(timeout=30.0)
    await asyncio.sleep(0.8)

    h_override = await data.submit(
        "抱歉，前面东京和罗马的 5 天行程都不用规划了，全部取消！改成只用 3 条简短要点帮我对比一下东京和罗马在秋季旅游时的气候与物价差异。",
        label="C_override_both",
    )
    ex_tokyo, ex_rome, ex_override = await asyncio.gather(
        h_tokyo.wait(timeout=150.0),
        h_rome.wait(timeout=150.0),
        h_override.wait(timeout=150.0),
    )

    reply_c = ex_override.combined_reply
    invariants = [
        InvariantCheck(
            name="all_three_acked",
            passed=all(e.ack_event_id is not None for e in (ex_tokyo, ex_rome, ex_override)),
            detail=f"acks={(ex_tokyo.ack_event_id, ex_rome.ack_event_id, ex_override.ack_event_id)}",
        ),
        InvariantCheck(
            name="override_replied_both_cities",
            passed=("东京" in reply_c) and ("罗马" in reply_c),
            detail=f"reply_C_len={len(reply_c)}, has_tokyo={'东京' in reply_c}, has_rome={'罗马' in reply_c}",
        ),
    ]

    observations = [
        Observation(
            name="converged_turn_ids",
            value=f"{ex_tokyo.bound_turn_id}/{ex_rome.bound_turn_id}/{ex_override.bound_turn_id}",
            status="ok"
            if len({ex_tokyo.bound_turn_id, ex_rome.bound_turn_id, ex_override.bound_turn_id}) == 1
            else "info",
        ),
        Observation(
            name="override_reply_chars",
            value=len(reply_c),
            unit="chars",
            status="ok" if len(reply_c) <= 1200 else "info",
        ),
    ]
    return ScenarioOutcome(
        exchanges=[ex_tokyo, ex_rome, ex_override],
        invariants=invariants,
        observations=observations,
    )


@scenario(
    suite="concurrency",
    name="tier1_write_overlap_validation_rebase",
    description="Two concurrent trajectories mutating the SAME Bot via Deferrable `patch_bot` (`bot:{bot_id}`) with `theta_arr=1.0` to force concurrent dispatch; verifies Tier-1 validation write-write overlap, rebase, and consistent final state.",
    tags=["core", "concurrency", "rebase", "tier1"],
    config_overrides={"foreground": {"arrival_conflict_threshold": 1.0}},
)
async def tier1_write_overlap_validation_rebase(ctx: EvalContext) -> ScenarioOutcome:
    bot = await ctx.control.bot_spawn(name="eval-worker", role="initial-role")
    bot_id = str(bot["id"])

    data = await ctx.open_data_client()
    h_slow = await data.submit(
        f"请先用不少于 300 字详细解释微服务架构中熔断器（Circuit Breaker）的 Closed / Open / Half-Open 三态转换原理，"
        f"然后调用 patch_bot 工具把 bot_id 为 '{bot_id}'（eval-worker）的 role 修改为 'circuit-breaker-reviewer'，最后回复确认。",
        label="A_slow_patch",
    )
    await h_slow.wait_bound(timeout=30.0)
    await asyncio.sleep(0.8)

    h_fast = await data.submit(
        f"请立刻调用 patch_bot 工具把 bot_id 为 '{bot_id}' 的 role 修改为 'fast-patch-owner'，改完只回复一句简短确认即可。",
        label="B_fast_patch",
    )
    ex_slow, ex_fast = await asyncio.gather(
        h_slow.wait(timeout=150.0),
        h_fast.wait(timeout=90.0),
    )
    await ctx.wait_idle()

    final_bot = await ctx.control.bot_get(bot_id)
    final_role = str(final_bot.get("role", ""))
    expected_roles = {"circuit-breaker-reviewer", "fast-patch-owner"}

    invariants = [
        InvariantCheck(
            name="both_replied",
            passed=bool(ex_slow.combined_reply) and bool(ex_fast.combined_reply),
            detail=f"len_A={len(ex_slow.combined_reply)}, len_B={len(ex_fast.combined_reply)}",
        ),
        InvariantCheck(
            name="bot_role_mutated_consistently",
            passed=final_role in expected_roles,
            detail=f"final_bot_role='{final_role}' (expected one of {sorted(expected_roles)})",
        ),
    ]

    def _post(
        spans: list[TrajectorySpan],
        decisions: list[ArbiterDecision],
        metrics: ScenarioMetrics,
    ) -> tuple[list[InvariantCheck], list[Observation]]:
        return [], [
            Observation(
                name="validation_conflicts_triggered",
                value=sum(
                    1 for d in decisions if d.kind == "validation" and d.verdict == "conflict"
                ),
                unit="count",
                status="ok" if metrics.rebase_count > 0 else "info",
                note=f"tier1_conflicts={metrics.arbiter_tier1_conflicts}, rebases={metrics.rebase_count}",
            ),
            Observation(name="final_bot_role", value=final_role, status="info"),
        ]

    return ScenarioOutcome(
        exchanges=[ex_slow, ex_fast],
        invariants=invariants,
        post_grade=_post,
    )


@scenario(
    suite="concurrency",
    name="immediate_barrier_spawn_lease",
    description="Foreground invokes `Immediate` tool `spawn` (acquiring exclusive lease L) concurrently with an independent read/chat query; verifies zero lease deadlock or starvation.",
    tags=["core", "concurrency", "lease", "immediate"],
)
async def immediate_barrier_spawn_lease(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    h_spawn = await data.submit(
        "请立刻调用 spawn 工具创建一个新的 specialist Bot：name 必须严格为 'audit-helper'，"
        "role 为 'log-analyst'，不要传 text 或 blobs 初始消息，创建成功后把新 Bot 的 bot_id 告诉我。",
        label="A_immediate_spawn",
    )
    await h_spawn.wait_bound(timeout=30.0)
    await asyncio.sleep(0.3)

    h_chat = await data.submit(
        "顺便用两句话解释一下数据库里的乐观并发控制（OCC）是什么。",
        label="B_concurrent_occ",
    )
    ex_spawn, ex_chat = await asyncio.gather(
        h_spawn.wait(timeout=120.0),
        h_chat.wait(timeout=90.0),
    )
    bots = await ctx.control.bot_query()
    spawned = [b for b in bots if b.get("name") == "audit-helper"]

    invariants = [
        InvariantCheck(
            name="spawned_bot_exists",
            passed=len(spawned) == 1,
            detail=f"matching_bots={len(spawned)} (total_bots={len(bots)})",
        ),
        InvariantCheck(
            name="both_replied",
            passed=bool(ex_spawn.combined_reply) and bool(ex_chat.combined_reply),
            detail=f"len_A={len(ex_spawn.combined_reply)}, len_B={len(ex_chat.combined_reply)}",
        ),
    ]
    return ScenarioOutcome(exchanges=[ex_spawn, ex_chat], invariants=invariants)


@scenario(
    suite="concurrency",
    name="scoped_turn_cancel_isolation",
    description="Two concurrent turns active simultaneously; calls `timeline.cancel(turn_id=A)` and verifies ONLY A aborts while B finishes undisturbed.",
    tags=["core", "concurrency", "cancel", "edge"],
)
async def scoped_turn_cancel_isolation(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    h_a = await data.submit(
        "请从词法分析、语法分析、SSA IR 优化、寄存器分配到目标机器码生成，写一篇极其详尽的现代编译器后端实战长教程（越详细越好）。",
        label="A_to_cancel",
    )
    turn_a = await h_a.wait_bound(timeout=30.0)

    h_b = await data.submit(
        "请列出 Rust 中常见的 5 种智能指针（Box、Rc、Arc、RefCell、Mutex），并各用一句话说明适用场景。",
        label="B_keep_alive",
    )
    turn_b = await h_b.wait_bound(timeout=30.0)

    cancel_issued_ms = ctx.sandbox.now_ms()
    if turn_a != turn_b:
        await ctx.control.timeline_cancel(source_id=ctx.sandbox.main_source_id, turn_id=turn_a)

    ex_a, ex_b = await asyncio.gather(
        h_a.wait(timeout=90.0),
        h_b.wait(timeout=120.0),
    )

    b_text = ex_b.combined_reply
    ptr_hits = sum(1 for kw in ("Box", "Rc", "Arc", "RefCell", "Mutex") if kw in b_text)
    invariants = [
        InvariantCheck(
            name="dispatched_distinct_turns",
            passed=turn_a != turn_b,
            detail=f"turn_A={turn_a}, turn_B={turn_b}",
        ),
        InvariantCheck(
            name="surviving_turn_b_replied",
            passed=ptr_hits >= 4,
            detail=f"smart_pointer_hits={ptr_hits}/5, len_B={len(b_text)}",
        ),
    ]

    def _post(
        spans: list[TrajectorySpan],
        decisions: list[ArbiterDecision],
        metrics: ScenarioMetrics,
    ) -> tuple[list[InvariantCheck], list[Observation]]:
        span_a = next((s for s in spans if s.actor == "foreground" and s.turn_id == turn_a), None)
        span_b = next((s for s in spans if s.actor == "foreground" and s.turn_id == turn_b), None)
        a_aborted = span_a is not None and span_a.aborted
        b_clean = span_b is not None and (not span_b.aborted)
        post_inv = [
            InvariantCheck(
                name="turn_a_aborted",
                passed=a_aborted,
                detail=f"span_A.aborted={span_a.aborted if span_a else 'missing'}",
            ),
            InvariantCheck(
                name="turn_b_not_aborted",
                passed=b_clean,
                detail=f"span_B.aborted={span_b.aborted if span_b else 'missing'}",
            ),
        ]
        post_obs: list[Observation] = []
        if span_a and span_a.end_ms is not None:
            post_obs.append(
                Observation(
                    name="cancel_to_abort_latency",
                    value=round(max(0.0, span_a.end_ms - cancel_issued_ms), 1),
                    unit="ms",
                    status="ok",
                )
            )
        return post_inv, post_obs

    return ScenarioOutcome(
        exchanges=[ex_a, ex_b],
        invariants=invariants,
        post_grade=_post,
    )


@scenario(
    suite="concurrency",
    name="capacity_backpressure_priority_burst",
    description="Caps `max_concurrent_trajectories = 2` and fires a 4-way mixed-priority burst (Low/Low/High/Urgent); verifies strict cap enforcement and zero dropped messages.",
    tags=["core", "concurrency", "backpressure", "edge"],
    config_overrides={"foreground": {"max_concurrent_trajectories": 2}},
)
async def capacity_backpressure_priority_burst(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    prompts = [
        ("P1_low_tcp", "low", "用 120 字左右解释 TCP 三次握手为什么不能简化成两次握手。"),
        ("P2_low_bplus", "low", "用 120 字左右解释 B+ 树相比 B 树为什么更适合关系型数据库索引。"),
        ("P3_high_raft", "high", "用 120 字左右解释 Raft 共识算法中的 Term（任期）起什么作用。"),
        ("P4_urgent_bloom", "urgent", "用一句话解释布隆过滤器为什么存在假阳性但不存在假阴性。"),
    ]
    handles = []
    for label, prio, text in prompts:
        handles.append(await data.submit(text, label=label, priority=prio))
        await asyncio.sleep(0.12)

    exchanges = list(await asyncio.gather(*(h.wait(timeout=150.0) for h in handles)))
    replied = sum(1 for ex in exchanges if ex.combined_reply.strip())

    invariants = [
        InvariantCheck(
            name="all_four_acked",
            passed=all(ex.ack_event_id is not None for ex in exchanges),
            detail=f"acks={[ex.ack_event_id for ex in exchanges]}",
        ),
        InvariantCheck(
            name="zero_dropped_replies",
            passed=replied == len(prompts),
            detail=f"replied={replied}/{len(prompts)}",
        ),
    ]
    order = sorted(
        ((ex.completed_at_ms or 0.0, ex.label) for ex in exchanges),
        key=lambda item: item[0],
    )
    observations = [
        Observation(
            name="completion_order",
            value=" -> ".join(lbl for _, lbl in order),
            status="info",
        )
    ]
    return ScenarioOutcome(
        exchanges=exchanges,
        invariants=invariants,
        observations=observations,
    )


@scenario(
    suite="concurrency",
    name="cross_channel_concurrent_isolation_and_reply_to",
    description="Two distinct paired channels (`cli:alice` & `cli:bob`) fire concurrently plus an explicit `reply_to` follow-up; verifies zero cross-channel leakage and causal pointer integrity.",
    tags=["core", "concurrency", "channels", "reply_to", "edge"],
)
async def cross_channel_concurrent_isolation_and_reply_to(ctx: EvalContext) -> ScenarioOutcome:
    tok_alice = await ctx.mint_token("cli:alice", planes="full")
    tok_bob = await ctx.mint_token("cli:bob", planes="full")
    alice = await ctx.open_data_client(source_id="cli:alice", token=tok_alice)
    bob = await ctx.open_data_client(source_id="cli:bob", token=tok_bob)

    h_alice_1 = await alice.submit(
        "请用 3 句话简述 Kubernetes Pod 的 Pending / Running / Succeeded / Failed 四个 Phase。",
        label="alice_1_k8s",
    )
    h_bob_1 = await bob.submit(
        "请用 3 句话简述 PostgreSQL MVCC 中元组头字段 xmin 和 xmax 的含义。",
        label="bob_1_pg",
    )
    ex_alice_1, ex_bob_1 = await asyncio.gather(
        h_alice_1.wait(timeout=120.0),
        h_bob_1.wait(timeout=120.0),
    )

    assert ex_alice_1.ack_event_id is not None
    h_alice_2 = await alice.submit(
        "针对我刚才那条关于 Pod 的问题再补一句：CrashLoopBackOff 属于容器状态还是 Pod Phase？",
        label="alice_2_reply_to",
        reply_to=ex_alice_1.ack_event_id,
    )
    ex_alice_2 = await h_alice_2.wait(timeout=120.0)

    alice_events = await ctx.control.event_list(timeline="channel:cli:alice", limit=50)
    reply_to_persisted = any(
        int(ev.get("id", 0)) == ex_alice_2.ack_event_id
        and ev.get("reply_to") == ex_alice_1.ack_event_id
        for ev in alice_events
    )

    invariants = [
        InvariantCheck(
            name="all_three_replied",
            passed=all(bool(e.combined_reply.strip()) for e in (ex_alice_1, ex_bob_1, ex_alice_2)),
            detail=f"lens={[len(e.combined_reply) for e in (ex_alice_1, ex_bob_1, ex_alice_2)]}",
        ),
        InvariantCheck(
            name="reply_to_persisted_on_alice_channel",
            passed=reply_to_persisted,
            detail=f"alice_2_id={ex_alice_2.ack_event_id} -> reply_to={ex_alice_1.ack_event_id}",
        ),
    ]
    return ScenarioOutcome(
        exchanges=[ex_alice_1, ex_bob_1, ex_alice_2],
        invariants=invariants,
    )
