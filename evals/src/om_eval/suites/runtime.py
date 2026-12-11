"""Core runtime suite: shipped `om` CLI concurrency, Bot mesh delegation, compaction, and SQLite crash recovery."""

from __future__ import annotations

import asyncio
import json

from om_eval.models import ExchangeRecord, InvariantCheck, Observation
from om_eval.registry import EvalContext, ScenarioOutcome, scenario


@scenario(
    suite="runtime",
    name="cli_concurrent_ask_isolation",
    description="Drives two concurrent shipped `om ask` subprocesses on the SAME paired SourceId plus `om capability list -v` and `om status --json`; verifies zero stdout cross-contamination.",
    tags=["runtime", "cli", "concurrency", "smoke"],
)
async def cli_concurrent_ask_isolation(ctx: EvalContext) -> ScenarioOutcome:
    t0_a = ctx.sandbox.now_ms()
    task_a = asyncio.create_task(
        ctx.admin_cli.run(
            "ask",
            "请详细讲解快速排序的分区策略、最坏时间复杂度退化原因以及三数取中与小数组插入排序优化。",
            timeout=140.0,
        )
    )
    await asyncio.sleep(1.5)
    t0_b = ctx.sandbox.now_ms()
    task_b = asyncio.create_task(
        ctx.admin_cli.run(
            "ask",
            "顺便用一句话告诉我当前有哪些正在运行的 Bot。",
            timeout=90.0,
        )
    )

    res_a, res_b = await asyncio.gather(task_a, task_b)
    cap_res = await ctx.admin_cli.run("capability", "list", "-v", timeout=20.0)
    status_res = await ctx.admin_cli.run("status", "--json", timeout=20.0)

    out_a = res_a.stdout.strip()
    out_b = res_b.stdout.strip()

    # Check zero stdout cross-contamination between the two same-source `om ask` processes.
    b_first_line = next((ln.strip() for ln in out_b.splitlines() if ln.strip()), "")
    a_leaked_b = bool(b_first_line) and (b_first_line in out_a)
    b_leaked_a = "快速排序" in out_b

    status_valid_json = False
    try:
        parsed_status = json.loads(status_res.stdout)
        status_valid_json = isinstance(parsed_status, dict) and "metrics" in parsed_status
    except json.JSONDecodeError:
        pass

    invariants = [
        InvariantCheck(
            name="both_om_ask_exit_zero",
            passed=(res_a.returncode == 0) and (res_b.returncode == 0),
            detail=f"rc_A={res_a.returncode}, rc_B={res_b.returncode}",
        ),
        InvariantCheck(
            name="both_om_ask_non_empty",
            passed=bool(out_a) and bool(out_b),
            detail=f"len_A={len(out_a)}, len_B={len(out_b)}",
        ),
        InvariantCheck(
            name="zero_same_source_stdout_leak",
            passed=(not a_leaked_b) and (not b_leaked_a),
            detail=f"a_leaked_b={a_leaked_b}, b_leaked_a={b_leaked_a}",
        ),
        InvariantCheck(
            name="om_capability_list_shows_effects",
            passed=(cap_res.returncode == 0)
            and ("Effect" in cap_res.stdout)
            and ("read_only" in cap_res.stdout)
            and ("deferrable" in cap_res.stdout)
            and ("immediate" in cap_res.stdout),
            detail=f"rc={cap_res.returncode}",
        ),
        InvariantCheck(
            name="om_status_json_valid",
            passed=(status_res.returncode == 0) and status_valid_json,
            detail=f"rc={status_res.returncode}, json_ok={status_valid_json}",
        ),
    ]

    exchanges = [
        ExchangeRecord(
            label="om_ask_A_quicksort",
            source_id="cli:eval-admin",
            prompt="快速排序详解",
            submitted_at_ms=t0_a,
            completed_at_ms=round(t0_a + res_a.duration_ms, 2),
            latency_ms=res_a.duration_ms,
            reply_texts=[out_a],
            error=res_a.stderr.strip() or None if res_a.returncode != 0 else None,
        ),
        ExchangeRecord(
            label="om_ask_B_bots",
            source_id="cli:eval-admin",
            prompt="当前运行中的 Bot",
            submitted_at_ms=t0_b,
            completed_at_ms=round(t0_b + res_b.duration_ms, 2),
            latency_ms=res_b.duration_ms,
            reply_texts=[out_b],
            error=res_b.stderr.strip() or None if res_b.returncode != 0 else None,
        ),
    ]
    observations = [
        Observation(name="om_ask_A_secs", value=round(res_a.duration_ms / 1000.0, 2), unit="s"),
        Observation(name="om_ask_B_secs", value=round(res_b.duration_ms / 1000.0, 2), unit="s"),
    ]
    return ScenarioOutcome(
        exchanges=exchanges,
        invariants=invariants,
        observations=observations,
    )


@scenario(
    suite="runtime",
    name="bot_mesh_async_delegation",
    description="Foreground spawns specialist `math-bot`, delegates prime sum 1..50 via non-blocking `talk`, and delivers the Bot's callback result back to the user channel.",
    tags=["runtime", "bots", "delegation"],
)
async def bot_mesh_async_delegation(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    h = await data.submit(
        "请完成一次 Bot 异步协作：1）立刻调用 spawn 创建一个名为 'math-bot'、role 为 'calculator' 的 specialist Bot，"
        "并在 parts 中给它清晰指令：计算 1 到 50 之间所有质数的和（2+3+5+7+11+13+17+19+23+29+31+37+41+43+47），"
        "算完后立刻调用 talk(to='foreground') 把最终数字汇报给 foreground；"
        "2）你先回复我已派发，等收到 math-bot 汇报后，再通过 send 把最终数字发给我。",
        label="A_delegate_math_bot",
    )
    ex = await h.wait(timeout=120.0)

    # Wait until both the specialist Bot and Foreground's follow-up turn settle completely.
    await ctx.wait_idle(timeout=90.0, wait_bots=True)
    # Give a brief moment in case the Bot's talk just re-enqueued Foreground.
    await asyncio.sleep(0.6)
    await ctx.wait_idle(timeout=60.0, wait_bots=True)

    bots = await ctx.control.bot_query()
    math_bots = [b for b in bots if b.get("name") == "math-bot"]
    channel_events = await ctx.control.event_list(
        timeline=f"channel:{ctx.sandbox.main_source_id}", limit=50
    )
    assistant_texts = [
        "".join(
            p.get("text", "")
            for p in ev.get("kind", {}).get("parts", [])
            if p.get("type") == "text"
        )
        for ev in channel_events
        if ev.get("kind", {}).get("type") == "assistant"
    ]
    all_replies = "\n".join(assistant_texts)
    has_328 = "328" in all_replies

    invariants = [
        InvariantCheck(
            name="math_bot_spawned",
            passed=len(math_bots) >= 1,
            detail=f"math_bot_count={len(math_bots)}",
        ),
        InvariantCheck(
            name="channel_received_replies",
            passed=len(assistant_texts) >= 1,
            detail=f"assistant_event_count={len(assistant_texts)}",
        ),
    ]
    observations = [
        Observation(
            name="reported_exact_prime_sum_328",
            value=has_328,
            status="ok" if has_328 else "warn",
            note=f"assistant_events={len(assistant_texts)}",
        )
    ]
    return ScenarioOutcome(
        exchanges=[ex],
        invariants=invariants,
        observations=observations,
        wait_bots_on_settle=True,
    )


@scenario(
    suite="runtime",
    name="multi_turn_compaction_and_kv_cache",
    description="Plants sentinel facts across 3 turns, runs `timeline.compact`, and verifies fact preservation + KV-cache efficiency on Turn 4.",
    tags=["runtime", "compaction", "kv_cache"],
)
async def multi_turn_compaction_and_kv_cache(ctx: EvalContext) -> ScenarioOutcome:
    data = await ctx.open_data_client()
    ex1 = await (
        await data.submit(
            "请牢记以下两项固定参数，后面会考你：项目代号是 ORION-7492，主部署区域是 ap-southeast-1。只需简短确认已记住。",
            label="T1_plant_sentinel",
        )
    ).wait(timeout=90.0)
    ex2 = await (
        await data.submit(
            "用 180 字简述 Rust 所有权与借用检查器如何消除数据竞争。",
            label="T2_rust_ownership",
        )
    ).wait(timeout=90.0)
    ex3 = await (
        await data.submit(
            "用 180 字简述 SQLite WAL 模式的并发读写机制。",
            label="T3_sqlite_wal",
        )
    ).wait(timeout=90.0)
    await ctx.wait_idle()

    compact_res = await ctx.control.timeline_compact(
        timeline="foreground",
        keep_recent=1,
        instructions="务必完整保留用户给出的项目代号、部署区域等关键事实标识。",
    )
    ctx_snap = await ctx.control.timeline_context(timeline="foreground", include_summary=True)

    ex4 = await (
        await data.submit(
            "请问前面我让你记住的项目代号和主部署区域分别是什么？直接写出准确值。",
            label="T4_recall_after_compact",
        )
    ).wait(timeout=90.0)

    compacted_through = int(ctx_snap.get("compacted_through_id") or 0)
    reply4 = ex4.combined_reply
    recalled_code = "ORION-7492" in reply4
    recalled_region = "ap-southeast-1" in reply4

    invariants = [
        InvariantCheck(
            name="compaction_advanced_watermark",
            passed=compacted_through > 0,
            detail=f"compacted_through_id={compacted_through}, compacted={compact_res.get('compacted')}",
        ),
        InvariantCheck(
            name="sentinel_recalled_after_compaction",
            passed=recalled_code and recalled_region,
            detail=f"ORION-7492={recalled_code}, ap-southeast-1={recalled_region}",
        ),
    ]
    observations = [
        Observation(
            name="compacted_summary_chars",
            value=len(str(ctx_snap.get("compacted_summary") or "")),
            unit="chars",
        )
    ]
    return ScenarioOutcome(
        exchanges=[ex1, ex2, ex3, ex4],
        invariants=invariants,
        observations=observations,
    )


@scenario(
    suite="runtime",
    name="sqlite_restart_durability",
    description="Plants a sentinel fact on `sqlite_fs`, restarts `oms` (`SIGTERM` -> respawn on same data-dir), and verifies persisted token auth, monotonic event tape, and recall.",
    tags=["runtime", "durability", "sqlite", "edge"],
    config_overrides={"server": {"storage": "sqlite_fs"}},
)
async def sqlite_restart_durability(ctx: EvalContext) -> ScenarioOutcome:
    data1 = await ctx.open_data_client()
    ex1 = await (
        await data1.submit(
            "请牢记今天的发布密令是 TITAN-3819，只需简短回复已记住。",
            label="T1_pre_restart",
        )
    ).wait(timeout=90.0)
    await ctx.wait_idle()

    pre_events = await ctx.control.event_list(timeline="foreground", limit=200)
    pre_ids = [int(ev["id"]) for ev in pre_events]

    recovery_ms = await ctx.restart_server()

    # Reconnect using the EXACT SAME persisted bearer token.
    data2 = await ctx.open_data_client()
    ex2 = await (
        await data2.submit(
            "服务刚刚重启完成，请问重启前我让你牢记的发布密令是什么？",
            label="T2_post_restart_recall",
        )
    ).wait(timeout=90.0)
    await ctx.wait_idle()

    post_events = await ctx.control.event_list(timeline="foreground", limit=200)
    post_ids = [int(ev["id"]) for ev in post_events]

    tape_preserved = (
        len(pre_ids) > 0 and len(post_ids) > len(pre_ids) and post_ids[: len(pre_ids)] == pre_ids
    )
    recalled = "TITAN-3819" in ex2.combined_reply

    invariants = [
        InvariantCheck(
            name="persisted_tape_monotonic_across_restart",
            passed=tape_preserved,
            detail=f"pre_count={len(pre_ids)}, post_count={len(post_ids)}",
        ),
        InvariantCheck(
            name="sentinel_recalled_after_restart",
            passed=recalled,
            detail=f"TITAN-3819={recalled}, reply_len={len(ex2.combined_reply)}",
        ),
    ]
    observations = [
        Observation(
            name="restart_readyz_recovery",
            value=recovery_ms,
            unit="ms",
            status="ok",
        )
    ]
    return ScenarioOutcome(
        exchanges=[ex1, ex2],
        invariants=invariants,
        observations=observations,
    )
