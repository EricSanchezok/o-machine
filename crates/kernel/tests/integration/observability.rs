// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Observability, controlled `StaticSlot` / `ContextHook` `Zone 3A` extensions, and graceful
//! `Kernel::run` + `shutdown()` drain verification.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::KernelError;
use kernel::gateway::TokenPolicy;
use kernel::hook::{BeforeInferOutput, Hook, HookContext, HookMeta, HookPoint};
use kernel::runtime::StaticSlot;
use kernel::store::BlobStore;
use kernel::telemetry::Telemetry;
use proto::event::{BlobData, EventKind, Part};
use proto::hook::{HookInput, HookOutput};
use proto::{Actor, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, TestHarness, call_turn, concat_parts_text, send_text_frame, text_turn,
};

struct MemoryRecallHook;

#[async_trait]
impl Hook for MemoryRecallHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        let HookInput::BeforeInfer(payload) = input else {
            return Err(KernelError::InvalidArgument("unexpected point".to_owned()));
        };
        let text = match payload.actor {
            Actor::Foreground => "fg-memory: user likes Rust".to_owned(),
            Actor::Bot { name, .. } => format!("bot-memory for {name}"),
            other => format!("other-memory for {other}"),
        };
        Ok(HookOutput::BeforeInfer(BeforeInferOutput {
            inject_texts: vec![text],
        }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_slots_sort_deterministically_hooks_target_zone_3a_and_kernel_shuts_down()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.static_slots = vec![
        StaticSlot::new("20-style", "Be concise."),
        StaticSlot::new("10-persona", "You are Emily."),
    ];
    cfg.metrics_sample_interval = Duration::from_millis(15);

    let h = Arc::new(TestHarness::with_config(cfg));
    h.kernel.hooks().register(
        "memory",
        HookMeta::new("recall", HookPoint::BeforeInfer),
        Arc::new(MemoryRecallHook),
    )?;

    let (session, _rx) = h.connect_channel("cli:obs", "cli", "tok-obs")?;
    send_text_frame(&h, &session, "o1", "hello").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("hi")));

    let h_run = Arc::clone(&h);
    let run_handle = tokio::spawn(async move { h_run.kernel.run().await });

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let has_usage = !h
                .telemetry
                .query_usage(0, i64::MAX, Some("foreground"), 1)
                .await
                .unwrap_or_default()
                .is_empty();
            let has_metrics = !h
                .telemetry
                .query_metrics(0, i64::MAX, 1)
                .await
                .unwrap_or_default()
                .is_empty();
            if !h.oracle.recorded_requests().is_empty() && has_usage && has_metrics {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    h.kernel.shutdown();
    run_handle.await??;

    // 1. StaticSlots sorted lexicographically (`10-persona` before `20-style`) in Zone 0 (`system`),
    // while `ContextHook` injected strictly into Zone 3 (`items` tail), never into `system`!
    let reqs = h.oracle.recorded_requests();
    let sys_txt = concat_parts_text(&reqs[0].system);
    assert!(sys_txt.contains(
        "<static_slot id=\"10-persona\" source=\"operator\">\nYou are Emily.\n</static_slot>"
    ));
    assert!(sys_txt.contains(
        "<static_slot id=\"20-style\" source=\"operator\">\nBe concise.\n</static_slot>"
    ));
    assert!(sys_txt.contains("<static_slot source=\"operator\">"));
    let pos_10 = sys_txt.find("You are Emily.").ok_or("missing 10-persona")?;
    let pos_20 = sys_txt.find("Be concise.").ok_or("missing 20-style")?;
    assert!(pos_10 < pos_20);
    assert!(!sys_txt.contains("fg-memory: user likes Rust"));

    let all_items_txt = reqs[0]
        .items
        .iter()
        .map(|i| match i {
            proto::event::EventKind::User { parts } => concat_parts_text(parts),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_items_txt.contains("fg-memory: user likes Rust"));
    assert!(all_items_txt.contains("<runtime_snapshot>"));
    assert!(all_items_txt.contains("\"now_utc\":\""));

    // 2. Telemetry captured Usage (time-series + summary), periodic Metrics samples, and flushed on shutdown.
    let usage_records = h
        .telemetry
        .query_usage(0, i64::MAX, Some("foreground"), 16)
        .await?;
    assert_eq!(usage_records.len(), 1);
    assert_eq!(usage_records[0].caller, "foreground");
    assert_eq!(usage_records[0].usage.model, "foreground");
    let usage = h
        .telemetry
        .summarize_usage(0, i64::MAX, Some("foreground"))
        .await?;
    assert_eq!(usage.calls, 1);
    let metrics_points = h.telemetry.query_metrics(0, i64::MAX, 16).await?;
    assert!(
        !metrics_points.is_empty(),
        "expected sampled runtime metrics points"
    );
    assert_eq!(h.telemetry.flush_count(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_static_slots_and_runtime_config_apply_on_next_turn_without_restart()
-> TestResult {
    let h = TestHarness::new();
    let admin = SourceId::new("ctl:hot")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-hot", TokenPolicy::control_only(admin))?;
    let (session, _rx) = h.connect_channel("cli:hot", "cli", "tok-cli")?;

    // 1. Hot-add persona via Control Plane `slot.put` and switch models + `max_inline_result_bytes` via `config.patch`.
    let put = h
        .control(
            "tok-hot",
            "slot.put",
            json!({ "slot_id": "10-persona", "content": "You are Nova v2." }),
        )
        .await;
    assert!(put.ok);
    let patched = h
        .control(
            "tok-hot",
            "config.patch",
            json!({
                "default_model": "fg-v2",
                "bot_model": "bot-v2",
                "max_inline_result_bytes": 300
            }),
        )
        .await;
    assert!(patched.ok);
    assert_eq!(h.kernel.resolve_slot(proto::ModelSlot::Default).0, "fg-v2");
    assert_eq!(h.kernel.resolve_slot(proto::ModelSlot::Bot).0, "bot-v2");

    // 2. Next Foreground turn immediately sees the hot-updated persona and new model route,
    // and `read_blob` respects the hot-updated 300-byte slice cap!
    let blob_id = h
        .blobs
        .put(BlobData::new("text/plain", None, "A".repeat(800)))
        .await?;
    send_text_frame(&h, &session, "h1", "read big blob").await?;
    h.oracle.push_step(
        "fg-v2",
        ScriptedStep::turn(call_turn(
            "rb_hot",
            "read_blob",
            json!({ "id": blob_id, "offset": 0, "limit": 9999 }),
        )),
    );
    h.oracle
        .push_step("fg-v2", ScriptedStep::turn(text_turn("read done")));
    h.kernel.step().await?;

    let reqs = h.oracle.recorded_requests();
    assert_eq!(reqs[0].model, "fg-v2");
    assert!(concat_parts_text(&reqs[0].system).contains("You are Nova v2."));
    let read_result_txt = reqs[1]
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult { call_id, parts, .. } if call_id == "rb_hot" => {
                Some(concat_parts_text(parts))
            }
            _ => None,
        })
        .ok_or("missing read_blob result")?;
    assert!(read_result_txt.contains("bytes=0..300/800 eof=false next_offset=300"));

    // 3. Hot-delete persona and clear `bot_model` back to fallback `default_model` (`null` merge patch),
    // then verify a spawned Bot immediately inherits the cleared slot and fallback `fg-v2` model.
    assert!(
        h.control("tok-hot", "slot.delete", json!({ "slot_id": "10-persona" }))
            .await
            .ok
    );
    assert!(
        h.control("tok-hot", "config.patch", json!({ "bot_model": null }))
            .await
            .ok
    );
    assert_eq!(h.kernel.resolve_slot(proto::ModelSlot::Bot).0, "fg-v2");

    h.oracle
        .push_step("fg-v2", ScriptedStep::turn(text_turn("bot done")));
    let _bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("hot-bot", "Hot reload checker")
                .with_parts(vec![Part::text("check live config")]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let last = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing bot request")?;
    assert_eq!(last.model, "fg-v2");
    assert!(!concat_parts_text(&last.system).contains("You are Nova v2."));
    Ok(())
}

struct FailingContextHook;

#[async_trait]
impl Hook for FailingContextHook {
    async fn call(&self, _input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        Err(KernelError::InvalidArgument(
            "rag backend timeout".to_owned(),
        ))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failing_context_hook_degrades_gracefully_with_trace_and_preserves_healthy_hooks()
-> TestResult {
    let h = TestHarness::new();
    h.kernel.hooks().register(
        "broken",
        HookMeta::new("rag", HookPoint::BeforeInfer).with_priority(-10),
        Arc::new(FailingContextHook),
    )?;
    h.kernel.hooks().register(
        "memory",
        HookMeta::new("recall", HookPoint::BeforeInfer).with_priority(10),
        Arc::new(MemoryRecallHook),
    )?;
    let (session, _rx) = h.connect_channel("cli:hook", "cli", "tok-hook")?;
    send_text_frame(&h, &session, "hk1", "hello").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("still works")));
    h.kernel.step().await?;

    let reqs = h.oracle.recorded_requests();
    assert_eq!(reqs.len(), 1);
    let items_txt = reqs[0]
        .items
        .iter()
        .map(|i| match i {
            EventKind::User { parts } => concat_parts_text(parts),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(items_txt.contains("fg-memory: user likes Rust"));

    let traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("hook.failed"), 8)
        .await?;
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].payload["owner"], "broken");
    assert_eq!(traces[0].payload["hook_id"], "rag");
    assert_eq!(traces[0].payload["point"], "before_infer");
    assert!(traces[0].payload["elapsed_ms"].is_u64());

    h.kernel.sample_metrics();
    let points = h.telemetry.query_metrics(0, i64::MAX, 8).await?;
    let snap = &points.last().ok_or("missing sampled metrics")?.snapshot;
    assert_eq!(snap.hook_calls_total, 2);
    assert_eq!(snap.hook_errors_total, 1);
    Ok(())
}

struct SlowContextHook {
    delay: Duration,
}

#[async_trait]
impl Hook for SlowContextHook {
    async fn call(&self, _input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        tokio::time::sleep(self.delay).await;
        Ok(HookOutput::BeforeInfer(BeforeInferOutput {
            inject_texts: vec!["slow-but-ok".to_owned()],
        }))
    }
}

#[tokio::test(start_paused = true)]
async fn slow_succeeding_hook_emits_hook_slow_trace_without_incrementing_hook_errors() -> TestResult
{
    let h = TestHarness::new();
    h.kernel.hooks().register(
        "slow_ext",
        HookMeta::new("slow_recall", HookPoint::BeforeInfer).with_timeout_ms(500),
        Arc::new(SlowContextHook {
            delay: Duration::from_millis(280),
        }),
    )?;
    let (session, _rx) = h.connect_channel("cli:slow", "cli", "tok-slow")?;
    send_text_frame(&h, &session, "sl1", "hello slow hook").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok")));
    h.kernel.step().await?;

    let slow_traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("hook.slow"), 8)
        .await?;
    assert_eq!(slow_traces.len(), 1);
    assert_eq!(slow_traces[0].payload["owner"], "slow_ext");
    assert_eq!(slow_traces[0].payload["hook_id"], "slow_recall");
    assert_eq!(slow_traces[0].payload["point"], "before_infer");
    assert_eq!(slow_traces[0].payload["timeout_ms"], 500);
    assert!(
        slow_traces[0].payload["elapsed_ms"]
            .as_u64()
            .is_some_and(|ms| ms >= 250)
    );

    h.kernel.sample_metrics();
    let points = h.telemetry.query_metrics(0, i64::MAX, 8).await?;
    let snap = &points.last().ok_or("missing sampled metrics")?.snapshot;
    assert_eq!(snap.hook_calls_total, 1);
    assert_eq!(snap.hook_errors_total, 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn kernel_run_periodic_blob_sweeper_reclaims_expired_blobs() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.metrics_sample_interval = Duration::ZERO;
    cfg.blob_sweep_interval = Duration::from_millis(15);
    cfg.ephemeral_blob_ttl = Duration::from_millis(100);
    let h = Arc::new(TestHarness::with_config(cfg));

    let ephemeral_id = h
        .blobs
        .put(BlobData::new("text/plain", None, "ephemeral data"))
        .await?;
    h.clock.advance_ms(500);

    let h_run = Arc::clone(&h);
    let run_handle = tokio::spawn(async move { h_run.kernel.run().await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.blobs.head(&ephemeral_id).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    h.kernel.shutdown();
    run_handle.await??;
    assert!(h.blobs.head(&ephemeral_id).await.is_err());
    Ok(())
}

#[test]
fn dropping_kernel_releases_bots_gateway_and_registry_without_arc_cycles() {
    let h = TestHarness::new();
    let weak_bots = Arc::downgrade(h.kernel.bots());
    let weak_gateway = Arc::downgrade(h.kernel.gateway());
    let weak_caps = Arc::downgrade(h.kernel.capabilities());
    let weak_hooks = Arc::downgrade(h.kernel.hooks());
    let weak_signals = Arc::downgrade(h.kernel.signals());
    let weak_skills = Arc::downgrade(h.kernel.skills());

    drop(h);

    assert!(
        weak_bots.upgrade().is_none(),
        "BotPool leaked after Kernel drop (Arc cycle)"
    );
    assert!(
        weak_gateway.upgrade().is_none(),
        "Gateway leaked after Kernel drop (Arc cycle)"
    );
    assert!(
        weak_caps.upgrade().is_none(),
        "CapabilityRegistry leaked after Kernel drop (Arc cycle)"
    );
    assert!(
        weak_hooks.upgrade().is_none(),
        "HookRegistry leaked after Kernel drop (Arc cycle)"
    );
    assert!(
        weak_signals.upgrade().is_none(),
        "SignalBus leaked after Kernel drop (Arc cycle)"
    );
    assert!(
        weak_skills.upgrade().is_none(),
        "SkillRegistry leaked after Kernel drop (Arc cycle)"
    );
}

fn last_system_prompt(h: &TestHarness) -> Result<String, &'static str> {
    let reqs = h.oracle.recorded_requests();
    let last = reqs.last().ok_or("missing recorded request")?;
    Ok(last
        .system
        .iter()
        .filter_map(|p| match p {
            proto::event::Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_slot_exposure_isolates_foreground_bot_and_both_with_bot_policy() -> TestResult {
    use proto::AgentExposure;
    use proto::policy::{BotPolicy, BotPolicyLayer, PolicyRule, SlotSelector};

    let h = TestHarness::new();
    h.kernel
        .gateway()
        .set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:slot-exp")?))?;

    for payload in [
        json!({ "slot_id": "s_fg", "content": "FG_ONLY_MARKER", "exposure": "foreground" }),
        json!({ "slot_id": "s_bot", "content": "BOT_ONLY_MARKER", "exposure": "bot" }),
        json!({ "slot_id": "s_both", "content": "BOTH_MARKER" }),
    ] {
        assert!(h.control("tok-op", "slot.put", payload).await.ok);
    }
    let listed: Vec<StaticSlot> = serde_json::from_value(
        h.control("tok-op", "slot.list", json!({})).await.payload["slots"].clone(),
    )?;
    assert_eq!(
        listed.iter().map(|s| s.exposure).collect::<Vec<_>>(),
        vec![
            AgentExposure::Bot,
            AgentExposure::Both,
            AgentExposure::Foreground
        ]
    );

    // 1. Foreground sees FG_ONLY and BOTH, never BOT_ONLY.
    let (session, _rx) = h.connect_channel("cli:slot-fg", "cli", "tok-slot-fg")?;
    send_text_frame(&h, &session, "slot-1", "check slots").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok")));
    h.kernel.step().await?;
    let fg_sys = last_system_prompt(&h)?;
    assert!(fg_sys.contains("FG_ONLY_MARKER") && fg_sys.contains("BOTH_MARKER"));
    assert!(!fg_sys.contains("BOT_ONLY_MARKER"));

    // 2. Default-policy Bot sees BOT_ONLY and BOTH, never FG_ONLY.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot done")));
    let _default_bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("slot-default-bot", "tester")
                .with_parts(vec![proto::event::Part::text("run")]),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let bot_sys = last_system_prompt(&h)?;
    assert!(bot_sys.contains("BOT_ONLY_MARKER") && bot_sys.contains("BOTH_MARKER"));
    assert!(!bot_sys.contains("FG_ONLY_MARKER"));

    // 3. Stage-2 BotPolicy intersects cleanly on top of Stage-1 exposure.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("scoped done")));
    let mut restricted_policy = BotPolicy::default();
    restricted_policy.layers.insert(
        "scope".to_owned(),
        BotPolicyLayer {
            static_slots: Some(PolicyRule::AllowOnly {
                allow: vec![SlotSelector::Slot("s_bot".to_owned())],
                deny: Vec::new(),
            }),
            ..BotPolicyLayer::default()
        },
    );
    let _scoped_bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("slot-scoped-bot", "tester")
                .with_parts(vec![proto::event::Part::text("run")])
                .with_policy(restricted_policy),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let scoped_sys = last_system_prompt(&h)?;
    assert!(scoped_sys.contains("BOT_ONLY_MARKER"));
    assert!(!scoped_sys.contains("BOTH_MARKER") && !scoped_sys.contains("FG_ONLY_MARKER"));
    Ok(())
}
