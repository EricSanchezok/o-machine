// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end `Bot` lifecycle verification: `spawn` -> `talk` -> explicit `send`, three-timeline
//! isolation, multi-turn `Idle -> Running -> Idle` resumption, mid-flight `Normal` vs `Urgent`
//! `talk` (`EventKind::User`), peer `Bot <-> Bot` collaboration without auto-echo loops,
//! `Running`-first 64-slot roster, `close` archiving, and `Kernel::recover()` crash convergence.

use std::collections::BTreeMap;
use std::sync::Arc;

use kernel::bot::BotSender;
use kernel::capability::{Caller, CapabilityGroupMeta};
use kernel::store::{
    BlobStore, BotAnchor, BotPatch, BotQuery, BotRecord, BotStatus, BotStore, EventStore, Timeline,
};
use kernel::telemetry::{Telemetry, Usage, UsageSummary};
use kernel::{KernelError, OracleErrorKind};
use proto::capability::{AgentExposure, CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, Priority};
use proto::{BlobId, BotId, SourceId};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_text_frame,
    text_turn,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_talk_explicit_report_and_send_keep_three_timelines_disjoint() -> TestResult {
    let h = TestHarness::new();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "db".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("SQLite query engine".to_owned()),
            instructions: Some("Run read-only SQL.".to_owned()),
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "query".to_owned(),
                description: "run sql".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            output: "rows=42".to_owned(),
        })],
    )?;

    let (session, _rx) = h.connect_channel("tg:chat1", "telegram", "tok-tg")?;
    send_text_frame(&h, &session, "msg-1", "how many users?").await?;

    // Turn 1 (Foreground): spawns `sql-bot` with initial message and finishes turn silently.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp1",
            "spawn",
            json!({
                "name": "sql-bot",
                "role": "Database analyst",
                "instructions": "Count rows accurately.",
                "text": "Count active users and report back."
            }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("delegated to sql-bot")),
    );

    // Gate `sql-bot`'s first step until Foreground's Turn 1 finishes cleanly so Turn 2 always
    // receives the Bot's explicit `talk` report deterministically under parallel test load.
    let bot_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: None,
            release: Arc::clone(&bot_release),
            turn: call_turn("q1", "db__query", json!({"sql": "SELECT COUNT(*)"})),
        },
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn(
            "t1",
            "talk",
            json!({ "to": "foreground", "text": "Active users = 42" }),
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Counted 42 users.")));

    // Turn 2 (Foreground, woken by Bot's `talk`): explicitly calls `send` to `tg:chat1`!
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "s1",
            "send",
            json!({ "target": "tg:chat1", "text": "There are 42 active users." }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("replied")));

    h.kernel.step().await?;
    bot_release.notify_one();
    h.wait_until_bots_idle().await;
    h.kernel.step().await?;

    // 1. Timeline::Channel("tg:chat1") contains ONLY User("how many users?") + Assistant("There are 42 active users.").
    let ch_events = h
        .events
        .list_since(Timeline::Channel("tg:chat1"), 0, 32)
        .await?;
    assert_eq!(ch_events.len(), 2);
    assert!(matches!(&ch_events[0].kind, EventKind::User { .. }));
    assert!(matches!(
        &ch_events[1].kind,
        EventKind::Assistant(t) if concat_parts_text(&t.parts) == "There are 42 active users."
    ));

    // 2. BotRecord transitioned Running -> Idle with `status_note` saved, and no duplicate echo queued!
    let roster = h.kernel.bots().roster_snapshot();
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].status, BotStatus::Idle);
    assert_eq!(roster[0].status_note.as_deref(), Some("Counted 42 users."));
    assert!(h.kernel.foreground_inbox().is_empty());

    // 3. Timeline::Bot(bot_id) holds the isolated Bot trajectory.
    let bot_events = h
        .events
        .list_since(Timeline::Bot(roster[0].id.as_str()), 0, 32)
        .await?;
    assert_eq!(bot_events.len(), 6);
    Ok(())
}

async fn spawn_idle_bot(
    h: &TestHarness,
    name: &str,
    role: &str,
) -> Result<BotRecord, Box<dyn std::error::Error>> {
    Ok(h.kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new(name, role),
        )
        .await?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_flight_talk_uses_user_role_peer_talk_avoids_echo_and_enforces_hops() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot.max_bot_hops = 2;
    let h = TestHarness::with_config(cfg);

    let bot_a = spawn_idle_bot(&h, "bot-a", "Planner").await?;
    let bot_b = spawn_idle_bot(&h, "bot-b", "Reviewer").await?;

    // Gate Bot A's first step so we can inject a mid-flight Normal `talk` from Foreground.
    let step1_started = Arc::new(Notify::new());
    let step1_release = Arc::new(Notify::new());
    let target_b = format!("bot:{}", bot_b.id);
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&step1_started)),
            release: Arc::clone(&step1_release),
            turn: call_turn(
                "peer_1",
                "talk",
                json!({
                    "to": target_b,
                    "text": "please review draft v1"
                }),
            ),
        },
    );
    // Step 2 of Bot A receives the mid-flight `talk` as `EventKind::User` before finishing!
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot-a done")));
    // Bot B wakes from Bot A's `talk` and emits final_response WITHOUT calling `talk`:
    // must return silently to `Idle` without auto-echoing back to Bot A!
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("draft v1 looks good")));

    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot_a.id,
            vec![Part::text("start planning")],
            Priority::Normal,
            None,
        )
        .await?;
    step1_started.notified().await;
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot_a.id,
            vec![Part::text("include security section")],
            Priority::Normal,
            None,
        )
        .await?;
    step1_release.notify_one();
    h.wait_until_bots_idle().await;

    let a_events = h
        .events
        .list_since(Timeline::Bot(bot_a.id.as_str()), 0, 32)
        .await?;
    // Verify mid-flight message landed strictly as EventKind::User with `[from: foreground]`.
    assert!(a_events.iter().any(|ev| match &ev.kind {
        EventKind::User { parts } => {
            let txt = concat_parts_text(parts);
            txt.contains("[from: foreground]") && txt.contains("include security section")
        }
        _ => false,
    }));
    // Verify Bot B woke up on Bot A's `"bot:<id>"` peer talk and returned silently to `Idle` without auto-echoing!
    let b_events = h
        .events
        .list_since(Timeline::Bot(bot_b.id.as_str()), 0, 32)
        .await?;
    assert_eq!(b_events.len(), 2);
    assert_eq!(
        h.kernel.bots().get(&bot_a.id).await?.map(|r| r.status),
        Some(BotStatus::Idle)
    );
    assert_eq!(
        h.kernel.bots().get(&bot_b.id).await?.map(|r| r.status),
        Some(BotStatus::Idle)
    );
    assert!(h.kernel.foreground_inbox().is_empty());

    // Enforcing `max_bot_hops = 2`: hop=2 trying to relay a 3rd hop fails with `BotHopLimitExceeded`.
    let hop_err = h
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Bot {
                id: bot_a.id.clone(),
                name: "bot-a".to_owned(),
                hop: 2,
            }),
            &bot_b.id,
            vec![Part::text("loop")],
            Priority::Normal,
            None,
        )
        .await
        .err()
        .ok_or("expected hop limit error")?;
    assert_eq!(hop_err.code(), "bot_hop_limit_exceeded");
    Ok(())
}

#[tokio::test]
async fn soft_closing_bot_evicts_from_live_roster_and_recover_converges_stale_running() -> TestResult
{
    let h = TestHarness::new();
    let idle_bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("older-idle", "Archive helper"),
        )
        .await?;
    h.clock.advance_ms(1_000);

    // Seed a simulated pre-crash `Running` Bot directly in `BotStore` with older `updated_at`
    // than a newer `Idle` Bot to prove `Running`-first roster ordering + `recover()` convergence.
    let stale_id = BotId::new("bot_stale_1")?;
    h.bots
        .create(&BotRecord {
            id: stale_id.clone(),
            owner: None,
            name: "crashed-worker".to_owned(),
            role: "Long indexer".to_owned(),
            instructions: None,
            policy: kernel::store::BotPolicy::default(),
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            status: BotStatus::Running,
            status_note: None,
            compacted_through_id: 0,
            compacted_summary: None,
            anchor: None,
            total_usage: UsageSummary::default(),
            created_at: 100,
            updated_at: 100,
        })
        .await?;

    // Soft-closing `idle_bot` evicts it from live roster and rejects new `talk`, while keeping it queryable!
    let closed = h.kernel.bots().close(&idle_bot.id).await?;
    assert_eq!(closed.status, BotStatus::Closed);
    let closed_talk = h
        .kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &idle_bot.id,
            vec![Part::text("wake")],
            Priority::Normal,
            None,
        )
        .await
        .err()
        .ok_or("expected BotClosed")?;
    assert_eq!(closed_talk.code(), "bot_closed");

    let archived_page = h
        .kernel
        .bots()
        .query(&BotQuery {
            status: Some(BotStatus::Closed),
            keyword: Some("archive".to_owned()),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert_eq!(archived_page.items.len(), 1);
    assert_eq!(archived_page.items[0].id, idle_bot.id);

    // `Kernel::recover()` converges stale `Running` Bot -> `Failed` and delivers `[from: kernel]` alert!
    let recovered = h.kernel.recover().await?;
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].id, stale_id);
    assert_eq!(recovered[0].status, BotStatus::Failed);
    assert_eq!(h.kernel.foreground_inbox().len(), 1);
    let alert_batch = h.kernel.foreground_inbox().drain_ready();
    assert_eq!(alert_batch[0].priority, Priority::High);
    assert!(concat_parts_text(&alert_batch[0].parts).contains("[from: kernel]"));
    Ok(())
}

async fn talk_and_read_bot(
    h: &TestHarness,
    bot_id: &BotId,
    message: &str,
) -> kernel::Result<BotRecord> {
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            bot_id,
            vec![Part::text(message)],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;
    h.kernel
        .bots()
        .get(bot_id)
        .await?
        .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))
}

fn drain_signals(sub: &mut kernel::signal::SignalSubscription) -> Vec<Arc<proto::signal::Signal>> {
    let mut out = Vec::new();
    while let Some(kernel::signal::SignalRecv::Signal(sig)) = sub.try_recv() {
        out.push(sig);
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_bot_response_distills_status_note_via_utility_model_and_falls_back_on_error()
-> TestResult {
    use proto::signal::{Signal, SignalFilter, SignalTopic};

    let h = TestHarness::new();
    let mut sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Bots]));
    let long_report = "Detailed audit finding across 12 modules: ".repeat(12);
    assert!(long_report.len() > 240);

    // 1. Long report (>240B) transitions immediately to Idle with a truncated fallback note while
    //    `utility_model` distills asynchronously, then silently upgrades via `Signal::BotUpdated`.
    let utility_started = Arc::new(Notify::new());
    let utility_release = Arc::new(Notify::new());
    let expected_refined = "Audited 12 modules; all invariants passed with zero regressions.";
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn(&long_report)));
    h.oracle.push_step(
        "utility",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&utility_started)),
            release: Arc::clone(&utility_release),
            turn: text_turn(expected_refined),
        },
    );
    let auditor = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("auditor", "Code auditor")
                .with_parts(vec![Part::text("Audit all modules")]),
        )
        .await?;

    // Bot must finish & enter Idle immediately WITHOUT waiting for the gated utility call!
    h.wait_until_bots_idle().await;
    let immediate = h
        .kernel
        .bots()
        .get(&auditor.id)
        .await?
        .ok_or("missing auditor record")?;
    assert_eq!(immediate.status, BotStatus::Idle);
    let immediate_note = immediate.status_note.as_deref().ok_or("missing fallback")?;
    assert!(immediate_note.len() <= 240 && immediate_note.ends_with("..."));
    let idle_updated_at = immediate.updated_at;

    let idle_signals = drain_signals(&mut sub);
    assert!(idle_signals.iter().any(|sig| matches!(
        sig.as_ref(),
        Signal::BotStatusChanged {
            bot_id,
            status: BotStatus::Idle,
            status_note: Some(note),
            ..
        } if *bot_id == auditor.id && note.ends_with("...")
    )));

    // Release async utility distillation and await background completion.
    utility_started.notified().await;
    utility_release.notify_one();
    h.kernel.bots().flush_background().await;

    let saved = h
        .kernel
        .bots()
        .get(&auditor.id)
        .await?
        .ok_or("missing auditor record")?;
    assert_eq!(saved.status, BotStatus::Idle);
    assert_eq!(saved.status_note.as_deref(), Some(expected_refined));
    assert_eq!(saved.updated_at, idle_updated_at);

    // Refinement must emit Signal::BotUpdated without a duplicate BotStatusChanged(Idle).
    let refine_signals = drain_signals(&mut sub);
    assert!(refine_signals.iter().any(|sig| matches!(
        sig.as_ref(),
        Signal::BotUpdated { bot }
            if bot.id == auditor.id && bot.status_note.as_deref() == Some(expected_refined)
    )));
    assert!(!refine_signals.iter().any(|sig| matches!(
        sig.as_ref(),
        Signal::BotStatusChanged {
            bot_id,
            status: BotStatus::Idle,
            ..
        } if *bot_id == auditor.id
    )));

    let note_usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("kernel:bot_status_note:"), 16)
        .await?;
    assert_eq!(note_usage.len(), 1);
    assert_eq!(note_usage[0].usage.model, "utility");

    assert_status_note_fallback_and_short_bypass(&h, &auditor.id).await
}

async fn assert_status_note_fallback_and_short_bypass(
    h: &TestHarness,
    bot_id: &BotId,
) -> TestResult {
    // Utility model failure gracefully preserves UTF-8-safe truncation without failing the Bot.
    let long_cjk = "深度审计报告结论：已完成核心存储层并发竞态修复并通过回归验证。".repeat(6);
    assert!(long_cjk.len() > 240);
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn(&long_cjk)));
    h.oracle.push_step(
        "utility",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::Unavailable,
            "utility endpoint overloaded",
        )),
    );
    let degraded = talk_and_read_bot(h, bot_id, "Run Chinese audit").await?;
    h.kernel.bots().flush_background().await;
    assert_eq!(degraded.status, BotStatus::Idle);
    let fallback_note = degraded.status_note.as_deref().ok_or("missing fallback")?;
    assert!(fallback_note.len() <= 240 && fallback_note.ends_with("..."));
    let traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("bot.status_note_fallback"), 16)
        .await?;
    assert_eq!(traces.len(), 1);

    // Short response (<=240B) stores directly with zero additional utility calls.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Short OK.")));
    let short = talk_and_read_bot(h, bot_id, "Ping").await?;
    h.kernel.bots().flush_background().await;
    assert_eq!(short.status_note.as_deref(), Some("Short OK."));
    let utility_calls = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "utility")
        .count();
    assert_eq!(utility_calls, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn utility_model_defaults_to_default_model_when_unconfigured() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.utility_model = None;
    cfg.default_reasoning_effort = Some(proto::ReasoningEffort::Max);
    cfg.utility_reasoning_effort = Some(proto::ReasoningEffort::Low);
    let h = TestHarness::with_config(cfg);

    assert_eq!(
        h.kernel.resolve_slot(proto::ModelSlot::Default),
        ("foreground".to_owned(), Some(proto::ReasoningEffort::Max))
    );
    assert_eq!(
        h.kernel.resolve_slot(proto::ModelSlot::Bot),
        ("bot".to_owned(), None)
    );
    assert_eq!(
        h.kernel.resolve_slot(proto::ModelSlot::Utility),
        ("foreground".to_owned(), Some(proto::ReasoningEffort::Low))
    );

    let long_report = "Long status line fallback verification. ".repeat(10);
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn(&long_report)));
    h.oracle.push_step(
        "generate:foreground",
        ScriptedStep::turn(text_turn("Distilled by default_model fallback.")),
    );

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("fallback-bot", "Fallback test")
                .with_parts(vec![Part::text("Generate long report")]),
        )
        .await?;
    h.wait_until_bots_idle().await;
    h.kernel.bots().flush_background().await;

    let saved = h
        .kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing fallback bot")?;
    assert_eq!(
        saved.status_note.as_deref(),
        Some("Distilled by default_model fallback.")
    );
    let note_usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("kernel:bot_status_note:"), 8)
        .await?;
    assert_eq!(note_usage.len(), 1);
    assert_eq!(note_usage[0].usage.model, "foreground");
    let reqs = h.oracle.recorded_requests();
    let bot_req = reqs
        .iter()
        .find(|r| r.model == "bot")
        .ok_or("missing bot request")?;
    assert_eq!(
        bot_req.reasoning_effort, None,
        "default_reasoning_effort must never leak into bot"
    );
    let distill_req = reqs
        .iter()
        .find(|r| r.is_generate && r.model == "foreground")
        .ok_or("missing utility distillation request")?;
    assert_eq!(
        distill_req.reasoning_effort,
        Some(proto::ReasoningEffort::Low),
        "distill_status_note must forward utility_reasoning_effort independently of default_reasoning_effort"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn talk_arriving_during_async_status_note_cancels_stale_refinement_and_executes() -> TestResult
{
    let h = TestHarness::new();
    let long_run1 =
        "Long completion report triggering async utility status_note distillation. ".repeat(6);
    assert!(long_run1.len() > 240);

    let note_started = Arc::new(Notify::new());
    let note_release = Arc::new(Notify::new());
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn(&long_run1)));
    h.oracle.push_step(
        "utility",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&note_started)),
            release: Arc::clone(&note_release),
            turn: text_turn("stale run 1 summary"),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Run 2 executed!")));

    let worker = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("restart-bot", "Async status_note race verifier")
                .with_parts(vec![Part::text("Run 1 task")]),
        )
        .await?;

    // Run 1 finishes immediately while its async utility distillation is still blocked on the gate.
    h.wait_until_bots_idle().await;
    note_started.notified().await;

    // Delivering Run 2 must cancel Run 1's stale distillation (and CAS-guard against any late write).
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &worker.id,
            vec![Part::text("Run 2 follow-up task")],
            Priority::Normal,
            None,
        )
        .await?;
    note_release.notify_one();
    h.wait_until_bots_idle().await;
    h.kernel.bots().flush_background().await;

    let saved = h
        .kernel
        .bots()
        .get(&worker.id)
        .await?
        .ok_or("missing worker record")?;
    assert_eq!(saved.status, BotStatus::Idle);
    assert_eq!(
        saved.status_note.as_deref(),
        Some("Run 2 executed!"),
        "stale Run 1 async status_note refinement must never overwrite Run 2"
    );
    assert_eq!(saved.total_usage.calls, 2);
    Ok(())
}

struct GateFirstStatusUpdateBotStore {
    inner: Arc<crate::harness::TestBotStore>,
    target_status: BotStatus,
    gate_once: std::sync::atomic::AtomicBool,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait::async_trait]
impl BotStore for GateFirstStatusUpdateBotStore {
    async fn create(&self, record: &BotRecord) -> kernel::Result<()> {
        self.inner.create(record).await
    }

    async fn get(&self, id: &BotId) -> kernel::Result<Option<BotRecord>> {
        self.inner.get(id).await
    }

    async fn update_status(
        &self,
        id: &BotId,
        status: BotStatus,
        status_note: Option<&str>,
        updated_at: i64,
    ) -> kernel::Result<()> {
        if status == self.target_status
            && self
                .gate_once
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.started.notify_one();
            self.release.notified().await;
        }
        self.inner
            .update_status(id, status, status_note, updated_at)
            .await
    }

    async fn update_status_note(
        &self,
        id: &BotId,
        expected_status: BotStatus,
        expected_note: &str,
        new_note: &str,
    ) -> kernel::Result<bool> {
        self.inner
            .update_status_note(id, expected_status, expected_note, new_note)
            .await
    }

    async fn patch(
        &self,
        id: &BotId,
        patch: &BotPatch,
        updated_at: i64,
    ) -> kernel::Result<BotRecord> {
        self.inner.patch(id, patch, updated_at).await
    }

    async fn update_anchor(
        &self,
        id: &BotId,
        anchor: &BotAnchor,
        updated_at: i64,
    ) -> kernel::Result<()> {
        self.inner.update_anchor(id, anchor, updated_at).await
    }

    async fn update_compaction(
        &self,
        id: &BotId,
        through_id: u64,
        summary: &str,
        updated_at: i64,
    ) -> kernel::Result<bool> {
        self.inner
            .update_compaction(id, through_id, summary, updated_at)
            .await
    }

    async fn record_usage(&self, id: &BotId, usage: &Usage, updated_at: i64) -> kernel::Result<()> {
        self.inner.record_usage(id, usage, updated_at).await
    }

    async fn list_roster(&self, limit: usize) -> kernel::Result<Vec<kernel::store::BotSummary>> {
        self.inner.list_roster(limit).await
    }

    async fn query(&self, query: &BotQuery) -> kernel::Result<kernel::store::BotPage> {
        self.inner.query(query).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn talk_arriving_during_finalize_update_status_restarts_instead_of_vanishing() -> TestResult {
    let inner_bots = Arc::new(crate::harness::TestBotStore::default());
    let finalize_started = Arc::new(Notify::new());
    let finalize_release = Arc::new(Notify::new());
    let gated_bots: Arc<dyn BotStore> = Arc::new(GateFirstStatusUpdateBotStore {
        inner: Arc::clone(&inner_bots),
        target_status: BotStatus::Idle,
        gate_once: std::sync::atomic::AtomicBool::new(true),
        started: Arc::clone(&finalize_started),
        release: Arc::clone(&finalize_release),
    });
    let h = TestHarness::with_custom_bot_store(TestHarness::default_config(), gated_bots);

    let long_run1 =
        "Long output whose async note should be skipped when Run 2 restarts. ".repeat(6);
    assert!(long_run1.len() > 240);
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn(&long_run1)));
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Run 2 executed!")));

    let worker = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("finalize-race-bot", "Finalize race verifier")
                .with_parts(vec![Part::text("Run 1 task")]),
        )
        .await?;

    // Pause inside `finalize_bot_run`'s `update_status(Idle)` while the worker slot is still Active,
    // then enqueue Run 2. Worker must restart cleanly and skip wasting a utility call for Run 1!
    finalize_started.notified().await;
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &worker.id,
            vec![Part::text("Run 2 follow-up task")],
            Priority::Normal,
            None,
        )
        .await?;
    finalize_release.notify_one();
    h.wait_until_bots_idle().await;
    h.kernel.bots().flush_background().await;

    let saved = h
        .kernel
        .bots()
        .get(&worker.id)
        .await?
        .ok_or("missing worker record")?;
    assert_eq!(saved.status, BotStatus::Idle);
    assert_eq!(saved.status_note.as_deref(), Some("Run 2 executed!"));
    assert_eq!(saved.total_usage.calls, 2);
    let utility_calls = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "utility")
        .count();
    assert_eq!(
        utility_calls, 0,
        "when Run 2 is already queued in inbox, Run 1 must skip async utility status_note distillation"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn talk_arriving_after_stop_mints_fresh_turn_abort_and_executes() -> TestResult {
    let inner_bots = Arc::new(crate::harness::TestBotStore::default());
    let cancel_started = Arc::new(Notify::new());
    let cancel_release = Arc::new(Notify::new());
    let gated_bots: Arc<dyn BotStore> = Arc::new(GateFirstStatusUpdateBotStore {
        inner: Arc::clone(&inner_bots),
        target_status: BotStatus::Cancelled,
        gate_once: std::sync::atomic::AtomicBool::new(true),
        started: Arc::clone(&cancel_started),
        release: Arc::clone(&cancel_release),
    });
    let h = TestHarness::with_custom_bot_store(TestHarness::default_config(), gated_bots);
    let long_partial = "Partial long work emitted right before stop cancellation. ".repeat(6);
    assert!(long_partial.len() > 240);

    let run1_started = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&run1_started),
            reasoning_prefix: None,
            text_prefix: Some(long_partial),
            uncommitted_calls: Vec::new(),
            output_tokens: 40,
        },
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(text_turn("Completed fresh task after stop")),
    );

    let worker = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("stop-restart-bot", "Stop race verifier")
                .with_parts(vec![Part::text("Long run 1")]),
        )
        .await?;

    run1_started.notified().await;
    assert!(h.kernel.bots().stop(&worker.id).await?);

    // Wait inside `finalize_bot_run` (`update_status(Cancelled)` while worker still holds cancelled
    // `turn_abort`), then `talk` -> must mint a fresh `turn_abort` and execute without calling utility.
    cancel_started.notified().await;
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &worker.id,
            vec![Part::text("Fresh task after stop")],
            Priority::Normal,
            None,
        )
        .await?;
    cancel_release.notify_one();
    h.wait_until_bots_idle().await;
    h.kernel.bots().flush_background().await;

    let saved = h
        .kernel
        .bots()
        .get(&worker.id)
        .await?
        .ok_or("missing worker record")?;
    assert_eq!(saved.status, BotStatus::Idle);
    assert_eq!(
        saved.status_note.as_deref(),
        Some("Completed fresh task after stop")
    );
    assert_eq!(saved.total_usage.calls, 2);
    let utility_calls = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "utility")
        .count();
    assert_eq!(
        utility_calls, 0,
        "aborted turns must truncate immediately without invoking utility_model"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_while_queued_on_semaphore_persists_envelope_and_stays_cancelled() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot.max_concurrent_bots = 1;
    let h = TestHarness::with_config(cfg);

    let b1_started = Arc::new(Notify::new());
    let b1_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&b1_started)),
            release: Arc::clone(&b1_release),
            turn: text_turn("bot-1 finished"),
        },
    );

    let _bot1 = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("occupier", "Holds sole semaphore permit")
                .with_parts(vec![Part::text("Occupy permit")]),
        )
        .await?;
    b1_started.notified().await;

    let bot2 = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("queued-bot", "Queued behind permit")
                .with_parts(vec![Part::text("Queued work to cancel")]),
        )
        .await?;
    assert!(h.kernel.bots().stop(&bot2.id).await?);

    b1_release.notify_one();
    h.wait_until_bots_idle().await;

    let saved2 = h
        .kernel
        .bots()
        .get(&bot2.id)
        .await?
        .ok_or("missing bot2 record")?;
    assert_eq!(saved2.status, BotStatus::Cancelled);
    assert_eq!(saved2.total_usage.calls, 0);
    assert!(saved2.anchor.is_some());

    let bot2_events = h
        .events
        .list_since(Timeline::Bot(bot2.id.as_str()), 0, 16)
        .await?;
    assert_eq!(bot2_events.len(), 1);
    assert!(matches!(
        &bot2_events[0].kind,
        EventKind::User { parts } if concat_parts_text(parts).contains("Queued work to cancel")
    ));
    Ok(())
}

fn script_multimodal_pdf_and_chart_flow(
    h: &TestHarness,
    pdf_id: &BlobId,
    chart_id: &BlobId,
) -> Arc<Notify> {
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp_mm",
            "spawn",
            json!({
                "name": "pdf-analyst",
                "role": "PDF & chart analyst",
                "text": "Summarize this PDF and render chart",
                "blobs": [pdf_id]
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("delegated")));

    let bot_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: None,
            release: Arc::clone(&bot_release),
            turn: call_turn(
                "tk_mm",
                "talk",
                json!({
                    "to": "foreground",
                    "text": "Chart attached for review",
                    "blobs": [chart_id]
                }),
            ),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("reported chart")));
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(proto::event::AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                proto::capability::CapabilityCall::new(
                    "bad_send",
                    "send",
                    json!({ "target": "cli:mm", "text": "   " }),
                ),
                proto::capability::CapabilityCall::new(
                    "missing_blob_send",
                    "send",
                    json!({ "target": "cli:mm", "blobs": ["blob_does_not_exist"] }),
                ),
                proto::capability::CapabilityCall::new(
                    "missing_blob_spawn",
                    "spawn",
                    json!({ "name": "ghost", "role": "Ghost", "blobs": ["blob_does_not_exist"] }),
                ),
                proto::capability::CapabilityCall::new(
                    "blank_spawn_tool",
                    "spawn",
                    json!({ "name": "blank-tool", "role": "Blank", "text": "   " }),
                ),
                proto::capability::CapabilityCall::new(
                    "blobs_only_send",
                    "send",
                    json!({ "target": "cli:mm", "blobs": [chart_id] }),
                ),
                proto::capability::CapabilityCall::new(
                    "empty_blobs_ok_send",
                    "send",
                    json!({ "target": "cli:mm", "text": "Summary ready", "blobs": [] }),
                ),
            ],
        }),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("reviewed chart")),
    );
    bot_release
}

fn has_user_blob_with_meta(
    items: &[EventKind],
    target: &BlobId,
    expected_mime: &str,
    expected_name: &str,
) -> bool {
    items.iter().any(|item| {
        matches!(
            item,
            EventKind::User { parts }
                if parts.iter().any(|p| matches!(
                    p,
                    Part::Blob { id, mime, name }
                        if id == target
                            && mime == expected_mime
                            && name.as_deref() == Some(expected_name)
                ))
        )
    })
}

fn assert_multimodal_tool_receipts(
    fg_items: &[EventKind],
    ch_events: &[proto::event::Event],
    chart_id: &BlobId,
) {
    for (cid, expected_prefix) in [
        ("bad_send", "[invalid_argument]"),
        ("missing_blob_send", "[blob_not_found]"),
        ("missing_blob_spawn", "[blob_not_found]"),
        ("blank_spawn_tool", "[invalid_argument]"),
    ] {
        assert!(
            fg_items.iter().any(|item| matches!(
                item,
                EventKind::CapabilityResult { call_id, parts, is_error: true }
                    if call_id == cid && concat_parts_text(parts).starts_with(expected_prefix)
            )),
            "expected error result '{expected_prefix}' for {cid}"
        );
    }
    for cid in ["blobs_only_send", "empty_blobs_ok_send"] {
        assert!(
            fg_items.iter().any(|item| matches!(
                item,
                EventKind::CapabilityResult { call_id, is_error: false, .. } if call_id == cid
            )),
            "expected successful result for {cid}"
        );
    }
    assert!(ch_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::Assistant(t)
            if t.parts.len() == 1
                && matches!(
                    &t.parts[0],
                    Part::Blob { id, mime, name }
                        if id == chart_id
                            && mime == "image/png"
                            && name.as_deref() == Some("chart.png")
                )
    )));
    assert!(ch_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::Assistant(t) if concat_parts_text(&t.parts) == "Summary ready"
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multimodal_talk_and_spawn_propagate_blobs_and_pin_on_foreground_report() -> TestResult {
    // Exercises inline direct-execution `send` blank-parts validation receipt inside a single turn.
    let mut cfg = TestHarness::default_config();
    cfg.ephemeral_blob_ttl = std::time::Duration::from_secs(60);
    cfg.foreground_concurrency.max_concurrent_trajectories = 1;
    let h = TestHarness::with_config(cfg);

    let pdf_id = h
        .blobs
        .put(BlobData::new(
            "application/pdf",
            Some("q4.pdf".to_owned()),
            b"%PDF-1.7 mock".as_slice(),
        ))
        .await?;
    let chart_id = h
        .blobs
        .put(BlobData::new(
            "image/png",
            Some("chart.png".to_owned()),
            b"\x89PNG mock".as_slice(),
        ))
        .await?;

    // Blank-only parts are rejected uniformly on `spawn`, `talk`, and `send`.
    let blank_spawn = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("blank", "Validator")
                .with_parts(vec![Part::text("   ")]),
        )
        .await
        .err()
        .ok_or("expected blank spawn parts rejection")?;
    assert_eq!(blank_spawn.code(), "invalid_argument");

    let (session, _rx) = h.connect_channel("cli:mm", "cli", "tok-mm")?;
    send_text_frame(&h, &session, "mm-1", "analyze q4.pdf").await?;
    let bot_release = script_multimodal_pdf_and_chart_flow(&h, &pdf_id, &chart_id);

    h.kernel.step().await?;
    let spawned_id = h.bots.list_roster(4).await?[0].id.clone();
    let blank_talk = h
        .kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &spawned_id,
            vec![Part::text("  ")],
            Priority::Normal,
            None,
        )
        .await
        .err()
        .ok_or("expected blank talk parts rejection")?;
    assert_eq!(blank_talk.code(), "invalid_argument");

    bot_release.notify_one();
    h.wait_until_bots_idle().await;
    h.kernel.step().await?;

    let reqs = h.oracle.recorded_requests();
    let bot_req = reqs
        .iter()
        .find(|r| r.model == "bot")
        .ok_or("missing bot req")?;
    assert!(has_user_blob_with_meta(
        &bot_req.items,
        &pdf_id,
        "application/pdf",
        "q4.pdf"
    ));
    let fg_turn2 = reqs
        .iter()
        .rev()
        .find(|r| r.model == "foreground")
        .ok_or("missing fg turn 2")?;
    assert!(has_user_blob_with_meta(
        &fg_turn2.items,
        &chart_id,
        "image/png",
        "chart.png"
    ));
    let ch_events = h
        .events
        .list_since(Timeline::Channel("cli:mm"), 0, 16)
        .await?;
    assert_multimodal_tool_receipts(&fg_turn2.items, &ch_events, &chart_id);

    // `chart_id` reported to `Timeline::Foreground` was automatically pinned and survives TTL sweep!
    h.clock.advance_ms(120_000);
    let _ = h.kernel.sweep_expired_blobs().await?;
    assert!(h.blobs.head(&chart_id).await.is_ok());
    Ok(())
}

struct FailFirstRunningUpdateBotStore {
    inner: Arc<crate::harness::TestBotStore>,
    fail_once: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl BotStore for FailFirstRunningUpdateBotStore {
    async fn create(&self, record: &BotRecord) -> kernel::Result<()> {
        self.inner.create(record).await
    }

    async fn get(&self, id: &BotId) -> kernel::Result<Option<BotRecord>> {
        self.inner.get(id).await
    }

    async fn update_status(
        &self,
        id: &BotId,
        status: BotStatus,
        status_note: Option<&str>,
        updated_at: i64,
    ) -> kernel::Result<()> {
        if status == BotStatus::Running
            && self
                .fail_once
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(KernelError::store(
                kernel::StoreErrorKind::Unavailable,
                "injected activation failure",
            ));
        }
        self.inner
            .update_status(id, status, status_note, updated_at)
            .await
    }

    async fn update_status_note(
        &self,
        id: &BotId,
        expected_status: BotStatus,
        expected_note: &str,
        new_note: &str,
    ) -> kernel::Result<bool> {
        self.inner
            .update_status_note(id, expected_status, expected_note, new_note)
            .await
    }

    async fn patch(
        &self,
        id: &BotId,
        patch: &kernel::store::BotPatch,
        updated_at: i64,
    ) -> kernel::Result<BotRecord> {
        self.inner.patch(id, patch, updated_at).await
    }

    async fn update_compaction(
        &self,
        id: &BotId,
        through_id: u64,
        summary: &str,
        updated_at: i64,
    ) -> kernel::Result<bool> {
        self.inner
            .update_compaction(id, through_id, summary, updated_at)
            .await
    }

    async fn update_anchor(
        &self,
        id: &BotId,
        anchor: &BotAnchor,
        updated_at: i64,
    ) -> kernel::Result<()> {
        self.inner.update_anchor(id, anchor, updated_at).await
    }

    async fn record_usage(&self, id: &BotId, usage: &Usage, updated_at: i64) -> kernel::Result<()> {
        self.inner.record_usage(id, usage, updated_at).await
    }

    async fn list_roster(&self, limit: usize) -> kernel::Result<Vec<kernel::store::BotSummary>> {
        self.inner.list_roster(limit).await
    }

    async fn query(&self, query: &BotQuery) -> kernel::Result<kernel::store::BotPage> {
        self.inner.query(query).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_pool_activation_failure_cleans_active_map_and_allows_retry() -> TestResult {
    use kernel::{Clock, Kernel, KernelDeps, ManualClock};

    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let blobs = Arc::new(crate::harness::TestBlobStore::new(
        Arc::clone(&clock) as Arc<dyn Clock>
    ));
    let events = Arc::new(crate::harness::TestEventStore::new(
        Arc::clone(&blobs),
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let inner_bots = Arc::new(crate::harness::TestBotStore::default());
    let bots = Arc::new(FailFirstRunningUpdateBotStore {
        inner: Arc::clone(&inner_bots),
        fail_once: std::sync::atomic::AtomicBool::new(true),
    });
    let oracle = Arc::new(crate::harness::ScriptedOracle::default());
    oracle.push_step(
        "bot",
        ScriptedStep::turn(text_turn("Recovered after retry")),
    );

    let kernel = Arc::new(Kernel::with_clock(
        TestHarness::default_config(),
        Arc::clone(&clock) as Arc<dyn Clock>,
        KernelDeps {
            events: events as Arc<dyn EventStore>,
            bots: bots as Arc<dyn BotStore>,
            state: Arc::new(crate::harness::TestStateStore::default()),
            blobs: blobs as Arc<dyn BlobStore>,
            secrets: None,
            oracle: Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
            telemetry: Arc::new(crate::harness::TestTelemetry::default()),
        },
    ));

    let bot = kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("flaky-act", "Tester"),
        )
        .await?;

    // First `talk` fails mid-activation on `bots.update_status(Running)`.
    // ActiveBotGuard MUST clean up `active` immediately (no zombie entry!).
    let err = kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("first attempt")],
            Priority::Normal,
            None,
        )
        .await
        .err()
        .ok_or("expected injected activation failure")?;
    assert_eq!(err.code(), "store_unavailable");
    assert_eq!(
        kernel.bots().active_count(),
        0,
        "failed activation must leave zero zombie entries in active map"
    );

    // Subsequent retry activates normally and completes!
    kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("retry attempt")],
            Priority::Normal,
            None,
        )
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while kernel.bots().active_count() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    let final_rec = kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing bot record")?;
    assert_eq!(final_rec.status, BotStatus::Idle);
    assert_eq!(
        final_rec.status_note.as_deref(),
        Some("Recovered after retry")
    );
    Ok(())
}

struct CountingBeforeInferHook {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    text: String,
}

#[async_trait::async_trait]
impl kernel::hook::Hook for CountingBeforeInferHook {
    async fn call(
        &self,
        _input: proto::hook::HookInput,
        _ctx: kernel::hook::HookContext,
    ) -> kernel::Result<proto::hook::HookOutput> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(proto::hook::HookOutput::BeforeInfer(
            proto::hook::BeforeInferOutput {
                inject_texts: vec![self.text.clone()],
            },
        ))
    }
}

struct CountingBeforeCapHook {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl kernel::hook::Hook for CountingBeforeCapHook {
    async fn call(
        &self,
        _input: proto::hook::HookInput,
        _ctx: kernel::hook::HookContext,
    ) -> kernel::Result<proto::hook::HookOutput> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(proto::hook::HookOutput::BeforeCapability(
            proto::hook::BeforeCapabilityVerdict::Allow,
        ))
    }
}

fn static_bot_cap(name: &str, output: &str) -> Arc<dyn kernel::capability::Capability> {
    Arc::new(StaticCapability {
        spec: CapabilitySpec {
            name: name.to_owned(),
            description: format!("test tool {name}"),
            params_schema: json!({ "type": "object" }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        },
        output: output.to_owned(),
    })
}

fn register_scoped_test_groups(h: &TestHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "repo_a".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Workspace repo A".to_owned()),
            instructions: Some("REPO_A_MANUAL".to_owned()),
            requires: Vec::new(),
        },
        vec![static_bot_cap("exec", "repo-a-ok")],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "cal".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Calendar tools".to_owned()),
            instructions: Some("CALENDAR_MANUAL".to_owned()),
            requires: Vec::new(),
        },
        vec![
            static_bot_cap("free_slots", "Thu 14:00"),
            static_bot_cap("create_event", "event-created"),
        ],
    )?;
    Ok(())
}

fn make_scoped_avatar_policy() -> Result<kernel::store::BotPolicy, proto::IdError> {
    use std::collections::BTreeMap;

    use kernel::store::BotPolicy;
    use proto::SourceId;
    use proto::policy::{
        BotPolicyLayer, CapabilitySelector, HookSelector, MOUNT_POLICY_LAYER, PolicyRule,
        SlotSelector,
    };

    let mut layers = BTreeMap::new();
    layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::allow_groups_with_kernel(["repo_a", "cal"])),
            before_infer_hooks: Some(PolicyRule::AllowOnly {
                allow: vec![
                    HookSelector::Hook {
                        owner: "memory".to_owned(),
                        hook_id: "rag_public".to_owned(),
                    },
                    HookSelector::Hook {
                        owner: "memory".to_owned(),
                        hook_id: "rag_work".to_owned(),
                    },
                ],
                deny: Vec::new(),
            }),
            static_slots: Some(PolicyRule::AllowOnly {
                allow: vec![
                    SlotSelector::Slot("public_bio".to_owned()),
                    SlotSelector::Source(SourceId::new("ext:memory")?),
                ],
                deny: Vec::new(),
            }),
            skills: None,
        },
    );
    layers.insert(
        "privacy".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![
                    CapabilitySelector::Group("repo_a".to_owned()),
                    CapabilitySelector::Tool("cal__create_event".to_owned()),
                    CapabilitySelector::Tool("query_bots".to_owned()),
                ],
            }),
            before_infer_hooks: Some(PolicyRule::All {
                deny: vec![HookSelector::Hook {
                    owner: "memory".to_owned(),
                    hook_id: "rag_work".to_owned(),
                }],
            }),
            static_slots: Some(PolicyRule::All {
                deny: vec![SlotSelector::Slot("ext:memory:secret".to_owned())],
            }),
            skills: None,
        },
    );
    Ok(BotPolicy {
        layers,
        in_roster: false,
    })
}

fn concat_infer_items_text(items: &[EventKind]) -> String {
    let mut out = String::new();
    for item in items {
        if let EventKind::User { parts } = item {
            out.push_str(&concat_parts_text(parts));
            out.push('\n');
        }
    }
    out
}

struct ScopedHookCounters {
    rag_public: Arc<std::sync::atomic::AtomicUsize>,
    rag_work: Arc<std::sync::atomic::AtomicUsize>,
    rag_private: Arc<std::sync::atomic::AtomicUsize>,
    diary_notes: Arc<std::sync::atomic::AtomicUsize>,
    before_cap: Arc<std::sync::atomic::AtomicUsize>,
}

fn register_scoped_test_hooks(
    h: &TestHarness,
) -> Result<ScopedHookCounters, Box<dyn std::error::Error>> {
    use std::sync::atomic::AtomicUsize;

    use kernel::hook::{HookMeta, HookPoint};

    let counters = ScopedHookCounters {
        rag_public: Arc::new(AtomicUsize::new(0)),
        rag_work: Arc::new(AtomicUsize::new(0)),
        rag_private: Arc::new(AtomicUsize::new(0)),
        diary_notes: Arc::new(AtomicUsize::new(0)),
        before_cap: Arc::new(AtomicUsize::new(0)),
    };
    for (owner, hook_id, counter, text) in [
        (
            "memory",
            "rag_public",
            &counters.rag_public,
            "PUBLIC_RAG_FACT",
        ),
        ("memory", "rag_work", &counters.rag_work, "WORK_RAG_DENIED"),
        (
            "memory",
            "rag_private",
            &counters.rag_private,
            "PRIVATE_RAG_SECRET",
        ),
        ("diary", "notes", &counters.diary_notes, "DIARY_SECRET"),
    ] {
        h.kernel.hooks().register(
            owner,
            HookMeta::new(hook_id, HookPoint::BeforeInfer),
            Arc::new(CountingBeforeInferHook {
                calls: Arc::clone(counter),
                text: text.to_owned(),
            }),
        )?;
    }
    h.kernel.hooks().register(
        "sec",
        HookMeta::new("audit_gate", HookPoint::BeforeCapability),
        Arc::new(CountingBeforeCapHook {
            calls: Arc::clone(&counters.before_cap),
        }),
    )?;
    Ok(counters)
}

async fn assert_scoped_bot_call_outcomes(h: &TestHarness, bot_id: &BotId) -> TestResult {
    let events = h
        .events
        .list_since(Timeline::Bot(bot_id.as_str()), 0, 20)
        .await?;
    let mut saw_ok = false;
    let mut saw_denied = false;
    for ev in &events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = &ev.kind
        {
            if call_id == "c_ok" {
                assert!(!is_error);
                assert!(concat_parts_text(parts).contains("Thu 14:00"));
                saw_ok = true;
            } else if call_id == "c_denied" {
                assert!(*is_error);
                assert!(concat_parts_text(parts).contains("not permitted by this bot's policy"));
                saw_denied = true;
            }
        }
    }
    assert!(saw_ok && saw_denied);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_policy_enforces_layered_and_capabilities_context_isolation_and_runtime_gate()
-> TestResult {
    use std::sync::atomic::Ordering;

    use kernel::runtime::StaticSlot;

    let mut cfg = TestHarness::default_config();
    cfg.static_slots = vec![
        StaticSlot::new("persona", "PRIVATE_STATIC_SLOT_SECRET"),
        StaticSlot::new("public_bio", "PUBLIC_BIO_VISIBLE"),
        StaticSlot::new("ext:memory:profile", "MEMORY_PROFILE_VISIBLE"),
        StaticSlot::new("ext:memory:secret", "MEMORY_SECRET_DENIED"),
    ];
    let h = TestHarness::with_config(cfg);
    register_scoped_test_groups(&h)?;
    let hooks = register_scoped_test_hooks(&h)?;

    // Bot calls both an allowed tool (`cal__free_slots`) and a hallucinated denied tool
    // (`cal__create_event`) in the same batch to verify runtime enforcement.
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(proto::event::AssistantTurn {
            parts: Vec::new(),
            calls: vec![
                proto::capability::CapabilityCall::new("c_ok", "cal__free_slots", json!({})),
                proto::capability::CapabilityCall::new("c_denied", "cal__create_event", json!({})),
            ],
            reasoning: Vec::new(),
        }),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Thu 14:00 is free.")));

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("peer-bob", "External avatar for Bob")
                .with_parts(vec![Part::text("When is Eric free?")])
                .with_policy(make_scoped_avatar_policy()?),
        )
        .await?;
    h.wait_until_bots_idle().await;

    // 1. Non-roster bot is excluded from Foreground's 64-slot roster.
    assert!(
        h.kernel
            .bots()
            .roster_snapshot()
            .iter()
            .all(|b| b.id != bot.id)
    );

    // 2. Inspect recorded Oracle request: intersected tools, intersected `StaticSlot`s,
    //    and strictly intersected `BeforeInfer` hook (`ext:memory/rag_public` ONLY).
    let reqs = h.oracle.recorded_requests();
    let bot_req = reqs
        .iter()
        .find(|r| r.capability_names.iter().any(|n| n == "cal__free_slots"))
        .ok_or("missing scoped bot inference request")?;
    assert_eq!(
        bot_req.capability_names,
        vec!["cal__free_slots", "read_blob", "read_skill", "talk"]
    );
    let sys_text = concat_parts_text(&bot_req.system);
    assert!(sys_text.contains("CALENDAR_MANUAL"));
    assert!(!sys_text.contains("REPO_A_MANUAL"));
    assert!(sys_text.contains("PUBLIC_BIO_VISIBLE"));
    assert!(sys_text.contains("MEMORY_PROFILE_VISIBLE"));
    assert!(!sys_text.contains("PRIVATE_STATIC_SLOT_SECRET"));
    assert!(!sys_text.contains("MEMORY_SECRET_DENIED"));

    let items_text = concat_infer_items_text(&bot_req.items);
    assert!(items_text.contains("PUBLIC_RAG_FACT"));
    assert!(!items_text.contains("WORK_RAG_DENIED"));
    assert!(!items_text.contains("PRIVATE_RAG_SECRET"));
    assert!(!items_text.contains("DIARY_SECRET"));
    assert!(hooks.rag_public.load(Ordering::Relaxed) >= 1);
    assert_eq!(hooks.rag_work.load(Ordering::Relaxed), 0);
    assert_eq!(hooks.rag_private.load(Ordering::Relaxed), 0);
    assert_eq!(hooks.diary_notes.load(Ordering::Relaxed), 0);

    // 3. Runtime gate allowed `cal__free_slots` (still invoking `BeforeCapability` unconditionally)
    //    and rejected `cal__create_event` with an error `CapabilityResult`.
    assert_eq!(hooks.before_cap.load(Ordering::Relaxed), 1);
    assert_scoped_bot_call_outcomes(&h, &bot.id).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_roster_bot_failure_suppresses_foreground_alert() -> TestResult {
    use kernel::store::BotPolicy;
    use proto::signal::{Signal, SignalFilter, SignalTopic};

    let h = TestHarness::new();
    let mut sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Bots]));

    h.oracle.push_step(
        "bot",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::Unavailable,
            "upstream 503",
        )),
    );

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("quiet-peer", "External peer session")
                .with_parts(vec![Part::text("ping")])
                .with_policy(BotPolicy {
                    in_roster: false,
                    ..BotPolicy::default()
                }),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let saved = h
        .kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing failed bot")?;
    assert_eq!(saved.status, BotStatus::Failed);

    // SignalBus still broadcasts BotStatus::Failed...
    let mut saw_failed_event = false;
    while let Some(kernel::signal::SignalRecv::Signal(ev)) = sub.try_recv() {
        if matches!(
            *ev,
            Signal::BotStatusChanged {
                ref bot_id,
                status: BotStatus::Failed,
                ..
            } if bot_id == &bot.id
        ) {
            saw_failed_event = true;
            break;
        }
    }
    assert!(saw_failed_event, "expected BotStatusChanged(Failed) event");

    // ...while Foreground's inbox stays completely uninterrupted.
    assert!(h.kernel.foreground_inbox().is_empty());
    let fg_events = h.events.list_since(Timeline::Foreground, 0, 10).await?;
    assert!(
        fg_events.is_empty(),
        "expected empty foreground timeline: {fg_events:?}"
    );
    Ok(())
}

async fn verify_patched_bot_next_run_and_fg_only_gate(
    h: &TestHarness,
    spawned_id: &BotId,
) -> TestResult {
    // Next Bot run sees updated instructions + `repo_a`/`cal` tools, still lacks `query_bots`,
    // and attempting to invoke Foreground-only `patch_bot` is strictly rejected.
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn(
            "bot_pb",
            "patch_bot",
            json!({ "bot_id": spawned_id.as_str(), "name": "hacked" }),
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("done")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            spawned_id,
            vec![Part::text("verify next run")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let bot_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .find(|r| r.capability_names.iter().any(|n| n == "repo_a__exec"))
        .ok_or("missing bot run request after patch")?;
    assert!(concat_parts_text(&bot_req.system).contains("Follow updated repo rules."));
    assert!(
        bot_req
            .capability_names
            .iter()
            .any(|n| n == "cal__free_slots")
    );
    assert!(!bot_req.capability_names.iter().any(|n| n == "query_bots"));
    assert!(!bot_req.capability_names.iter().any(|n| n == "patch_bot"));

    let bot_events = h
        .events
        .list_since(Timeline::Bot(spawned_id.as_str()), 0, 20)
        .await?;
    assert!(bot_events.iter().any(|ev| {
        matches!(
            &ev.kind,
            EventKind::CapabilityResult { call_id, is_error: true, parts }
                if call_id == "bot_pb"
                    && concat_parts_text(parts).contains("[unauthorized]")
                    && concat_parts_text(parts).contains("restricted to Foreground")
        )
    }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_spawn_groups_and_patch_bot_preserve_sibling_layers_and_reject_bot_caller()
-> TestResult {
    use std::collections::BTreeMap;

    use kernel::store::{BotPatch, BotPolicyPatch};
    use proto::policy::{BotPolicyLayer, CapabilitySelector, MOUNT_POLICY_LAYER, PolicyRule};

    let h = TestHarness::new();
    register_scoped_test_groups(&h)?;

    let (session, _rx) = h.connect_channel("cli:fg", "cli", "tok-fg")?;
    send_text_frame(&h, &session, "fg-1", "spawn repo_a coder").await?;

    // Turn 1: Foreground spawns a Bot mounted strictly to `repo_a` (plus automatic `kernel`).
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp_grp",
            "spawn",
            json!({
                "name": "repo-coder",
                "role": "Repo A specialist",
                "groups": ["repo_a"]
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("spawned")));
    h.kernel.step().await?;

    let spawned_id = h
        .kernel
        .bots()
        .roster_snapshot()
        .first()
        .ok_or("expected bot in roster")?
        .id
        .clone();

    // External privacy controller adds a sibling `"privacy"` layer denying `query_bots`.
    let mut priv_layers = BTreeMap::new();
    priv_layers.insert(
        "privacy".to_owned(),
        Some(BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![CapabilitySelector::Tool("query_bots".to_owned())],
            }),
            ..BotPolicyLayer::default()
        }),
    );
    h.kernel
        .bots()
        .patch(
            &BotSender::foreground(),
            &spawned_id,
            BotPatch {
                policy: Some(BotPolicyPatch {
                    layers: priv_layers,
                    in_roster: None,
                }),
                ..BotPatch::default()
            },
        )
        .await?;

    // Turn 2: Foreground invokes `patch_bot` to rename, update instructions, and clear `groups` (`null`).
    send_text_frame(&h, &session, "fg-2", "broaden coder").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "pb_1",
            "patch_bot",
            json!({
                "bot_id": spawned_id.as_str(),
                "name": "repo-coder-v2",
                "role": "Full-stack specialist",
                "instructions": "Follow updated repo rules.",
                "groups": null
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("patched")));
    h.kernel.step().await?;

    let after = h
        .kernel
        .bots()
        .get(&spawned_id)
        .await?
        .ok_or("missing patched bot")?;
    assert_eq!(after.name, "repo-coder-v2");
    assert_eq!(after.role, "Full-stack specialist");
    assert_eq!(
        after.instructions.as_deref(),
        Some("Follow updated repo rules.")
    );
    assert!(!after.policy.layers.contains_key(MOUNT_POLICY_LAYER));
    assert!(after.policy.layers.contains_key("privacy"));
    assert_eq!(h.kernel.bots().roster_snapshot()[0].name, "repo-coder-v2");

    verify_patched_bot_next_run_and_fg_only_gate(&h, &spawned_id).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn query_bots_builtin_filters_in_roster_cleanly() -> TestResult {
    use kernel::store::BotPolicy;

    let h = TestHarness::new();
    let roster_bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("visible-worker", "Roster bot"),
        )
        .await?;
    let hidden_bot =
        h.kernel
            .bots()
            .spawn(
                &BotSender::foreground(),
                proto::control::BotSpawnRequest::new("hidden-avatar", "Non-roster avatar")
                    .with_policy(BotPolicy {
                        in_roster: false,
                        ..BotPolicy::default()
                    }),
            )
            .await?;

    let (session, _rx) = h.connect_channel("cli:fg-q", "cli", "tok-fg-q")?;
    send_text_frame(&h, &session, "q-1", "find hidden bots").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "qb_hidden",
            "query_bots",
            json!({ "in_roster": false }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "qb_single",
            "query_bots",
            json!({ "bot_id": hidden_bot.id }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "send_ack",
            "send",
            json!({ "target": "cli:fg-q", "text": "done" }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("found")));
    h.kernel.step().await?;

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 20).await?;
    let cap_ok = |cid: &str| {
        fg_events.iter().find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == cid => Some(concat_parts_text(parts)),
            _ => None,
        })
    };
    let result_text = cap_ok("qb_hidden").ok_or("missing query_bots result")?;
    assert!(
        result_text.contains(hidden_bot.id.as_str())
            && result_text.contains("updated_at_utc")
            && !result_text.contains(roster_bot.id.as_str())
    );
    let single_text = cap_ok("qb_single").ok_or("missing single query_bots result")?;
    assert!(
        single_text.contains("\"mounted_groups\":\"all\"")
            && single_text.contains("\"updated_at_utc\":\"")
            && !single_text.contains("compacted_through_id")
            && !single_text.contains("total_usage")
    );
    let send_text = cap_ok("send_ack").ok_or("missing send result")?;
    assert!(
        send_text.contains("\"status\":\"sent\"") && send_text.contains("\"online_sessions\":")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_talk_idempotency_key_deduplicates_in_flight_and_committed_turns() -> TestResult {
    let h = TestHarness::new();
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("idem-worker", "Idempotency verification worker"),
        )
        .await?;
    let talk_keyed = |text: &str, key: Option<&str>| {
        let bots = Arc::clone(h.kernel.bots());
        let bot_id = bot.id.clone();
        let msg = text.to_owned();
        let idem = key.map(str::to_owned);
        async move {
            bots.talk(
                &BotSender::foreground(),
                &bot_id,
                vec![Part::text(msg)],
                Priority::Normal,
                idem,
            )
            .await
        }
    };

    // Hold the Bot mid-inference on a gated turn so the follow-up `run-key-1` stays queued in
    // the Bot's inbox (`pending_idempotency`), deterministically exercising in-flight dedup.
    let run1_started = Arc::new(Notify::new());
    let run1_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&run1_started)),
            release: Arc::clone(&run1_release),
            turn: text_turn("seed done"),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("run-1 done")));
    assert!(talk_keyed("seed", None).await?);
    run1_started.notified().await;

    let first = talk_keyed("trigger-1", Some("run-key-1")).await?;
    let dup_in_flight = talk_keyed("trigger-1", Some("run-key-1")).await?;
    assert!(first);
    assert!(!dup_in_flight);
    assert!(
        !h.events
            .contains_idempotency_key(Timeline::Bot(bot.id.as_str()), "run-key-1")
            .await?,
        "run-key-1 must still be in-flight in inbox (not yet committed) during in-flight dedup"
    );

    run1_release.notify_one();
    h.wait_until_bots_idle().await;
    assert_eq!(h.oracle.recorded_requests().len(), 2);

    // Post-commit retry against durable EventStore is also deduplicated without waking the Bot.
    let dup_committed = talk_keyed("trigger-1", Some("run-key-1")).await?;
    assert!(!dup_committed);
    assert_eq!(h.oracle.recorded_requests().len(), 2);

    // Distinct idempotency_key executes normally as Turn 2.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("run-2 done")));
    let second = talk_keyed("trigger-2", Some("run-key-2")).await?;
    assert!(second);
    h.wait_until_bots_idle().await;
    assert_eq!(h.oracle.recorded_requests().len(), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_static_slots_take_priority_over_extension_slots() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.max_static_slot_bytes = 128;
    let h = TestHarness::with_config(cfg);

    // P1-6: Extension slots (even lexicographically earlier `ext:aaa`) must never evict operator slots.
    h.kernel
        .gateway()
        .put_static_slot(proto::runtime::StaticSlot::new(
            "ext:aaa:spam",
            "x".repeat(96),
        ))
        .await?;
    h.kernel
        .gateway()
        .put_static_slot(proto::runtime::StaticSlot::new(
            "zeta_rules",
            "OPERATOR-PRIORITY-MARKER",
        ))
        .await?;

    let sender = BotSender::foreground();
    let bot = h
        .kernel
        .bots()
        .spawn(
            &sender,
            proto::control::BotSpawnRequest::new(
                "slot-priority-bot",
                "Checks operator slot priority",
            ),
        )
        .await?;
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("seen")));
    h.kernel
        .bots()
        .talk(
            &sender,
            &bot.id,
            vec![Part::text("check prompt")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;
    let recorded = h.oracle.recorded_requests();
    assert_eq!(recorded.len(), 1);
    let system_text = concat_parts_text(&recorded[0].system);
    assert!(
        system_text.contains("OPERATOR-PRIORITY-MARKER"),
        "operator slot must be rendered before ext:* slots under tight budget: {system_text}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_talk_concurrent_same_key_failure_does_not_return_false_dedup() -> TestResult {
    let h = TestHarness::new();
    let sender = BotSender::foreground();
    let closed_bot = h
        .kernel
        .bots()
        .spawn(
            &sender,
            proto::control::BotSpawnRequest::new("closed-idem", "Closed worker"),
        )
        .await?;
    // P0-3: Concurrent same-key callers against a closed Bot must both receive BotClosed errors
    // (never a false `Ok(false)` deduplicated success) and must not leak pending keys.
    h.kernel.bots().close(&closed_bot.id).await?;
    let (r1, r2) = tokio::join!(
        h.kernel.bots().talk(
            &sender,
            &closed_bot.id,
            vec![Part::text("late-1")],
            Priority::Normal,
            Some("closed-key".to_owned()),
        ),
        h.kernel.bots().talk(
            &sender,
            &closed_bot.id,
            vec![Part::text("late-2")],
            Priority::Normal,
            Some("closed-key".to_owned()),
        ),
    );
    assert!(matches!(r1, Err(KernelError::BotClosed(_))));
    assert!(matches!(r2, Err(KernelError::BotClosed(_))));

    // Concurrent same-key callers against a live idle Bot must execute exactly once.
    let live_bot = h
        .kernel
        .bots()
        .spawn(
            &sender,
            proto::control::BotSpawnRequest::new(
                "concurrent-idem",
                "Singleflight idempotency worker",
            ),
        )
        .await?;
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("single-run")));
    let (c1, c2) = tokio::join!(
        h.kernel.bots().talk(
            &sender,
            &live_bot.id,
            vec![Part::text("race-msg")],
            Priority::Normal,
            Some("race-key".to_owned()),
        ),
        h.kernel.bots().talk(
            &sender,
            &live_bot.id,
            vec![Part::text("race-msg")],
            Priority::Normal,
            Some("race-key".to_owned()),
        ),
    );
    let results = [c1?, c2?];
    assert_eq!(results.iter().filter(|&&created| created).count(), 1);
    assert_eq!(results.iter().filter(|&&created| !created).count(), 1);
    h.wait_until_bots_idle().await;
    assert_eq!(h.oracle.recorded_requests().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn patch_bot_and_stop_emit_compact_receipts_and_bot_receives_utc_runtime_snapshot()
-> TestResult {
    // Exercises inline direct-execution `patch_bot` / `stop` receipts and immediate next-step `query_bots`.
    let mut cfg = TestHarness::default_config();
    cfg.foreground_concurrency.max_concurrent_trajectories = 1;
    let h = TestHarness::with_config(cfg);
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("receipt-bot", "Checks receipts")
                .with_label("project", "alpha"),
        )
        .await?;

    let (session, _rx) = h.connect_channel("cli:rcpt", "cli", "tok-rcpt")?;
    send_text_frame(&h, &session, "rcpt-1", "patch and stop idle bot").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(proto::event::AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                proto::capability::CapabilityCall::new(
                    "pb_compact",
                    "patch_bot",
                    json!({
                        "bot_id": bot.id.as_str(),
                        "name": "receipt-bot-v2",
                        "model": "bot-smart",
                        "reasoning_effort": "high",
                        "labels": { "team": "core" },
                        "instructions": "Super verbose private prompt that should not echo back"
                    }),
                ),
                proto::capability::CapabilityCall::new(
                    "stop_idle",
                    "stop",
                    json!({ "bot_id": bot.id.as_str() }),
                ),
            ],
        }),
    );
    // Query strictly in the following step so `patch_bot` has already committed (parallel calls in
    // one `execute_batch` race with each other on multi-thread runtimes).
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "qb_compact",
            "query_bots",
            json!({ "labels": { "project": "alpha" } }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let fg_reqs = h.oracle.recorded_requests();
    let first_fg = fg_reqs.first().ok_or("missing first fg req")?;
    let fg_snapshot = first_fg
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::User { parts } => {
                let text = concat_parts_text(parts);
                text.contains("<runtime_snapshot>").then_some(text)
            }
            _ => None,
        })
        .ok_or("missing Foreground <runtime_snapshot>")?;
    assert!(
        fg_snapshot.contains("\"labels\":{\"project\":\"alpha\"}"),
        "Foreground <runtime_snapshot> must surface non-empty bot labels: {fg_snapshot}"
    );

    let fg_req = fg_reqs.last().ok_or("missing final fg req")?;
    let find_result = |cid: &str| {
        fg_req.items.iter().find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == cid => Some(concat_parts_text(parts)),
            _ => None,
        })
    };
    let pb_json: serde_json::Value =
        serde_json::from_str(&find_result("pb_compact").ok_or("missing pb")?)?;
    assert_eq!(pb_json["applies_on"], "next_run");
    assert_eq!(
        pb_json["updated_fields"],
        json!([
            "name",
            "instructions",
            "model",
            "reasoning_effort",
            "labels"
        ])
    );
    assert_eq!(pb_json["model"], "bot-smart");
    assert_eq!(pb_json["reasoning_effort"], "high");
    assert_eq!(
        pb_json["labels"],
        json!({ "project": "alpha", "team": "core" })
    );
    assert!(pb_json.get("instructions").is_none());
    assert!(pb_json.get("policy").is_none());

    let qb_json: serde_json::Value =
        serde_json::from_str(&find_result("qb_compact").ok_or("missing qb")?)?;
    assert_eq!(qb_json["items"][0]["model"], "bot-smart");
    assert_eq!(qb_json["items"][0]["reasoning_effort"], "high");
    assert_eq!(
        qb_json["items"][0]["labels"],
        json!({ "project": "alpha", "team": "core" })
    );

    let stop_json: serde_json::Value =
        serde_json::from_str(&find_result("stop_idle").ok_or("missing stop")?)?;
    assert_eq!(stop_json["stopped"], false);
    assert_eq!(stop_json["note"], "bot was already idle");

    // Wake Bot and confirm it receives a minimal UTC `<runtime_snapshot>` in Zone B3 (zero `now_ms`).
    h.oracle
        .push_step("bot-smart", ScriptedStep::turn(text_turn("awake")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("check clock")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let bot_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .find(|r| r.model == "bot-smart")
        .ok_or("missing bot req")?;
    let snapshot_text = bot_req
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::User { parts } => {
                let text = concat_parts_text(parts);
                text.contains("<runtime_snapshot>").then_some(text)
            }
            _ => None,
        })
        .ok_or("expected <runtime_snapshot> in Bot Zone B3")?;
    assert!(
        snapshot_text.contains("\"now_utc\":") && snapshot_text.contains("Z ("),
        "expected weekday-annotated now_utc in Bot runtime_snapshot: {snapshot_text}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_effort_validation_and_foreground_route_aliases_zone0b() -> TestResult {
    use kernel::oracle::{ModelSpec, ReasoningEffort};
    use proto::identity::FieldPatch;

    let h = TestHarness::new();
    h.oracle.set_model_override("missing-model", None);
    h.oracle.set_model_override(
        "plain-fast",
        Some(ModelSpec {
            id: "plain-fast".to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["text/*".to_owned()],
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
            supports_reasoning: Some(false),
        }),
    );

    // 1. Unknown model and non-Off effort on `supports_reasoning == Some(false)` fail fast
    // with model-facing diagnostics (never leaking internal `Oracle` naming).
    let bad_model = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("bad-m", "r").with_model("missing-model"),
        )
        .await
        .err()
        .ok_or("expected unknown model rejection")?;
    assert_eq!(bad_model.code(), "invalid_argument");
    assert!(
        !bad_model.to_string().contains("Oracle"),
        "unknown-model error must not leak internal Oracle name: {bad_model}"
    );

    let bad_effort = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("bad-e", "r")
                .with_model("plain-fast")
                .with_reasoning_effort(ReasoningEffort::High),
        )
        .await
        .err()
        .ok_or("expected non-reasoning effort rejection")?;
    assert_eq!(bad_effort.code(), "invalid_argument");

    // `Off` on `supports_reasoning == Some(false)` and `High` on `None` (passthrough) succeed.
    let ok_off = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("ok-off", "r")
                .with_model("plain-fast")
                .with_reasoning_effort(ReasoningEffort::Off),
        )
        .await?;
    assert_eq!(ok_off.model.as_deref(), Some("plain-fast"));
    assert_eq!(ok_off.reasoning_effort, Some(ReasoningEffort::Off));

    // `config.patch` sets `default_reasoning_effort` without leaking into `bot_reasoning_effort`.
    let patch_resp = h
        .kernel
        .gateway()
        .apply_runtime_config_patch(proto::runtime::RuntimeConfigPatch {
            default_reasoning_effort: FieldPatch::Set(ReasoningEffort::High),
            ..proto::runtime::RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(
        patch_resp.default_reasoning_effort,
        Some(ReasoningEffort::High)
    );
    assert_eq!(patch_resp.bot_reasoning_effort, None);

    // 2. Foreground Turn 1 with empty `route_aliases()` omits `# Available Bot Model Routes`.
    let (session, _rx) = h.connect_channel("cli:k3", "cli", "tok-k3")?;
    send_text_frame(&h, &session, "k3-1", "hi").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("hello")));
    h.kernel.step().await?;

    // Turn 2 with configured route aliases renders aliases with guidance, omits `(reasoning: unknown)`,
    // and unknown model errors list those configured routes for model self-correction.
    h.oracle.set_route_aliases(["smart", "plain-fast"]);
    let bad_with_routes = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("bad-m2", "r").with_model("missing-model"),
        )
        .await
        .err()
        .ok_or("expected unknown model rejection with routes hint")?;
    assert!(
        bad_with_routes
            .to_string()
            .contains("available routes: plain-fast, smart"),
        "expected available routes hint in error: {bad_with_routes}"
    );

    send_text_frame(&h, &session, "k3-2", "routes?").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("noted")));
    h.kernel.step().await?;

    let reqs = h.oracle.recorded_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::High));
    assert!(!concat_parts_text(&reqs[0].system).contains("# Available Bot Model Routes"));
    let sys2 = concat_parts_text(&reqs[1].system);
    assert!(sys2.contains("# Available Bot Model Routes"));
    let routes_section = sys2
        .split("# Available Bot Model Routes")
        .nth(1)
        .ok_or("missing Available Bot Model Routes section")?;
    assert!(routes_section.contains("`spawn`") && routes_section.contains("`patch_bot`"));
    assert!(sys2.contains("- plain-fast: test-vendor/plain-fast (reasoning: no)"));
    assert!(sys2.contains("- smart"));
    assert!(
        !sys2.contains("reasoning: unknown"),
        "unknown reasoning capability should be omitted cleanly: {sys2}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_bot_model_and_reasoning_effort_drive_inference_and_compaction() -> TestResult {
    use kernel::oracle::ReasoningEffort;
    use proto::identity::FieldPatch;

    let mut cfg = TestHarness::default_config();
    cfg.default_reasoning_effort = Some(ReasoningEffort::High);
    cfg.bot.compaction_watermark_pct = 50;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);
    h.kernel.capabilities().register_group(
        kernel::capability::CapabilityGroupMeta {
            name: "work".to_owned(),
            exposure: proto::AgentExposure::Bot,
            interface: None,
            claim: Some("Work".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: proto::capability::CapabilitySpec::new(
                "step",
                "Run one step",
                json!({"type": "object"}),
            ),
            output: "step ok".to_owned(),
        })],
    )?;

    // Bot spawned without overrides inherits global `bot` model and does NOT inherit Foreground's High effort.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("default bot ok")));
    let plain = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("plain-bot", "Default worker")
                .with_parts(vec![Part::text("check default")]),
        )
        .await?;
    h.wait_until_bots_idle().await;
    assert_eq!(h.oracle.recorded_requests()[0].model, "bot");
    assert_eq!(h.oracle.recorded_requests()[0].reasoning_effort, None);

    // Patch Bot to custom model `"bot-smart"` + `ReasoningEffort::Max`, then trigger step compaction:
    // inference uses `"bot-smart"` + `Some(Max)`, while compaction uses `"bot-smart"` + `None`!
    let patched = h
        .kernel
        .bots()
        .patch(
            &BotSender::foreground(),
            &plain.id,
            proto::store::BotPatch {
                model: FieldPatch::Set("bot-smart".to_owned()),
                reasoning_effort: FieldPatch::Set(ReasoningEffort::Max),
                ..proto::store::BotPatch::default()
            },
        )
        .await?;
    assert_eq!(patched.model.as_deref(), Some("bot-smart"));
    assert_eq!(patched.reasoning_effort, Some(ReasoningEffort::Max));

    h.oracle.push_step(
        "bot-smart",
        ScriptedStep::turn(call_turn("s1", "work__step", json!({}))),
    );
    h.oracle.push_step(
        "bot-smart",
        ScriptedStep::with_input_tokens(call_turn("s2", "work__step", json!({})), 600),
    );
    h.oracle.push_step(
        "generate:bot-smart",
        ScriptedStep::turn(text_turn("Compacted s1 cleanly.")),
    );
    h.oracle.push_step(
        "bot-smart",
        ScriptedStep::turn(text_turn("Smart run complete.")),
    );

    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &plain.id,
            vec![Part::text("run smart workflow")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let reqs = h.oracle.recorded_requests();
    let infer_smart: Vec<_> = reqs
        .iter()
        .filter(|r| r.model == "bot-smart" && !r.is_generate)
        .collect();
    let compact_smart: Vec<_> = reqs
        .iter()
        .filter(|r| r.model == "bot-smart" && r.is_generate)
        .collect();
    assert_eq!(infer_smart.len(), 3);
    assert!(
        infer_smart
            .iter()
            .all(|r| r.reasoning_effort == Some(ReasoningEffort::Max))
    );
    assert_eq!(compact_smart.len(), 1);
    assert_eq!(compact_smart[0].reasoning_effort, None);
    Ok(())
}

struct LabelsRecorderCapability {
    spec: proto::capability::CapabilitySpec,
    seen: Arc<std::sync::Mutex<Vec<BTreeMap<String, String>>>>,
}

#[async_trait::async_trait]
impl kernel::capability::Capability for LabelsRecorderCapability {
    fn spec(&self) -> &proto::capability::CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: proto::Value,
        ctx: kernel::capability::InvokeContext,
    ) -> kernel::Result<proto::CapabilityOutput> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((*ctx.bot_labels).clone());
        Ok(proto::CapabilityOutput::text("ok"))
    }
}

struct LabelsRecorderHook {
    point: proto::hook::HookPoint,
    seen: Arc<std::sync::Mutex<Vec<BTreeMap<String, String>>>>,
}

#[async_trait::async_trait]
impl kernel::hook::Hook for LabelsRecorderHook {
    async fn call(
        &self,
        _input: proto::hook::HookInput,
        ctx: kernel::hook::HookContext,
    ) -> kernel::Result<proto::hook::HookOutput> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((*ctx.bot_labels).clone());
        Ok(match self.point {
            proto::hook::HookPoint::BeforeInfer => {
                proto::hook::HookOutput::BeforeInfer(proto::hook::BeforeInferOutput::default())
            }
            proto::hook::HookPoint::BeforeCapability => proto::hook::HookOutput::BeforeCapability(
                proto::hook::BeforeCapabilityVerdict::Allow,
            ),
            proto::hook::HookPoint::AfterCapability => {
                proto::hook::HookOutput::AfterCapability(proto::hook::AfterCapabilityOutput::Keep)
            }
            proto::hook::HookPoint::BeforeInput => {
                proto::hook::HookOutput::BeforeInput(proto::hook::BeforeInputVerdict::Continue)
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_labels_write_guards_and_bot_updated_signal() -> TestResult {
    use proto::signal::{Signal, SignalFilter, SignalTopic};

    let h = TestHarness::new();
    let mut sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Bots]));

    let ext_ws = BotSender::Extension(proto::event::Source::new(
        SourceId::new("ext:workspace")?,
        "extension",
    ));
    let bot = h
        .kernel
        .bots()
        .spawn(
            &ext_ws,
            proto::control::BotSpawnRequest::new("ws-worker", "Workspace worker")
                .with_label("project", "helios")
                .with_label("ext:workspace:root", "/repo"),
        )
        .await?;
    assert_eq!(
        bot.labels.get("project").map(String::as_str),
        Some("helios")
    );
    let kernel::signal::SignalRecv::Signal(spawned_sig) = sub.recv().await else {
        return Err("missing BotUpdated on spawn".into());
    };
    assert!(matches!(
        spawned_sig.as_ref(),
        Signal::BotUpdated { bot } if bot.labels.get("project").map(String::as_str) == Some("helios")
    ));

    for forbidden in ["ext:memory:bank", "kernel:internal"] {
        let err = h
            .kernel
            .bots()
            .patch(
                &ext_ws,
                &bot.id,
                BotPatch {
                    labels: BTreeMap::from([(forbidden.to_owned(), Some("x".to_owned()))]),
                    ..BotPatch::default()
                },
            )
            .await
            .err()
            .ok_or_else(|| format!("expected unauthorized for '{forbidden}'"))?;
        assert_eq!(err.code(), "unauthorized");
    }

    let k_err = h
        .kernel
        .bots()
        .patch(
            &BotSender::foreground(),
            &bot.id,
            BotPatch {
                labels: BTreeMap::from([("kernel:sys".to_owned(), Some("1".to_owned()))]),
                ..BotPatch::default()
            },
        )
        .await
        .err()
        .ok_or("expected kernel:* rejection for Foreground")?;
    assert_eq!(k_err.code(), "unauthorized");

    let updated = h
        .kernel
        .bots()
        .patch(
            &BotSender::foreground(),
            &bot.id,
            BotPatch {
                labels: BTreeMap::from([(
                    "ext:workspace:root".to_owned(),
                    Some("/repo2".to_owned()),
                )]),
                ..BotPatch::default()
            },
        )
        .await?;
    assert_eq!(
        updated.labels.get("ext:workspace:root").map(String::as_str),
        Some("/repo2")
    );
    let kernel::signal::SignalRecv::Signal(patched_sig) = sub.recv().await else {
        return Err("missing BotUpdated on patch".into());
    };
    assert!(matches!(
        patched_sig.as_ref(),
        Signal::BotUpdated { bot } if bot.labels.get("ext:workspace:root").map(String::as_str) == Some("/repo2")
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_labels_propagate_to_capability_and_hooks_without_zone_b0_pollution() -> TestResult {
    use proto::hook::{HookMeta, HookPoint};

    let h = TestHarness::new();
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("ctx-worker", "Context worker")
                .with_label("project", "helios")
                .with_label("ext:workspace:root", "/repo2"),
        )
        .await?;

    let cap_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let before_infer_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let before_cap_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let after_cap_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    h.kernel.capabilities().register_group(
        kernel::capability::CapabilityGroupMeta {
            name: "probe".to_owned(),
            exposure: proto::AgentExposure::Bot,
            interface: None,
            claim: Some("Probe".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(LabelsRecorderCapability {
            spec: proto::capability::CapabilitySpec {
                name: "check".to_owned(),
                description: "Check labels".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: proto::capability::InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            seen: Arc::clone(&cap_seen),
        })],
    )?;
    for (id, point, seen) in [
        ("bi", HookPoint::BeforeInfer, Arc::clone(&before_infer_seen)),
        (
            "bc",
            HookPoint::BeforeCapability,
            Arc::clone(&before_cap_seen),
        ),
        (
            "ac",
            HookPoint::AfterCapability,
            Arc::clone(&after_cap_seen),
        ),
    ] {
        h.kernel.hooks().register(
            "test:labels",
            HookMeta::new(id, point),
            Arc::new(LabelsRecorderHook { point, seen }),
        )?;
    }

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("p1", "probe__check", json!({}))),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("checked")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("verify labels")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let want = BTreeMap::from([
        ("ext:workspace:root".to_owned(), "/repo2".to_owned()),
        ("project".to_owned(), "helios".to_owned()),
    ]);
    for (label, bucket) in [
        ("capability", &cap_seen),
        ("before_infer", &before_infer_seen),
        ("before_capability", &before_cap_seen),
        ("after_capability", &after_cap_seen),
    ] {
        let recorded = bucket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(recorded, vec![want.clone()], "{label} missed bot_labels");
    }
    let bot_sys = concat_parts_text(&h.oracle.recorded_requests()[0].system);
    assert!(
        !bot_sys.contains("ext:workspace:root") && !bot_sys.contains("/repo2"),
        "Zone B0 must not serialize raw Bot.labels into system prompt"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn patch_bot_incremental_wakeup_validation_roster_visibility_and_opaque_cursor() -> TestResult
{
    let h = TestHarness::new();
    for (group, exposure, tool) in [
        ("ext_embodied_body", AgentExposure::Bot, "observe"),
        ("ext_todo_todo", AgentExposure::Bot, "set"),
        ("ext_memory_mem", AgentExposure::Both, "recall"),
        ("ext_scheduler_jobs", AgentExposure::Foreground, "list"),
    ] {
        h.kernel.capabilities().register_group(
            CapabilityGroupMeta {
                name: group.to_owned(),
                exposure,
                interface: None,
                claim: Some(format!("Group {group}")),
                instructions: None,
                requires: Vec::new(),
            },
            vec![Arc::new(StaticCapability {
                spec: CapabilitySpec {
                    name: tool.to_owned(),
                    description: "probe".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
                output: "ok".to_owned(),
            })],
        )?;
    }

    let (session, _rx) = h.connect_channel("cli:orch", "cli", "tok-orch")?;

    // Turn 1: test fail-closed unknown group + Foreground-only group + valid spawns for pagination.
    send_text_frame(&h, &session, "o1", "setup bots").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "sp_bad_group",
                    "spawn",
                    json!({
                        "name": "bad",
                        "role": "Bad",
                        "groups": ["todo"]
                    }),
                ),
                CapabilityCall::new(
                    "sp_fg_only",
                    "spawn",
                    json!({
                        "name": "fgonly",
                        "role": "Bad",
                        "groups": ["ext_scheduler_jobs"]
                    }),
                ),
                CapabilityCall::new(
                    "sp_emily",
                    "spawn",
                    json!({
                        "name": "emily",
                        "role": "Minecraft companion",
                        "instructions": "Be friendly in game.",
                        "groups": ["ext_embodied_body"]
                    }),
                ),
                CapabilityCall::new(
                    "sp_helper",
                    "spawn",
                    json!({
                        "name": "helper",
                        "role": "Second bot for cursor pagination"
                    }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("created")));
    h.kernel.step().await?;

    let roster = h.kernel.bots().roster_snapshot();
    assert_eq!(roster.len(), 2);
    let emily_id = roster
        .iter()
        .find(|b| b.name == "emily")
        .ok_or("missing emily")?
        .id
        .clone();

    // Turn 2: Foreground sees `mounted_groups` in `<runtime_snapshot>`, tests validation guards
    // (roster name hint, message-only patch_bot, mutually exclusive groups+add_groups, kernel removal,
    // unknown add_groups must NOT wake Bot), then incrementally patches + atomically wakes `emily`.
    send_text_frame(&h, &session, "o2", "upgrade emily").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "pb_name_hint",
                    "patch_bot",
                    json!({ "bot_id": "emily", "add_groups": ["ext_todo_todo"] }),
                ),
                CapabilityCall::new(
                    "pb_msg_only",
                    "patch_bot",
                    json!({ "bot_id": emily_id.as_str(), "text": "only text" }),
                ),
                CapabilityCall::new(
                    "pb_mutex",
                    "patch_bot",
                    json!({
                        "bot_id": emily_id.as_str(),
                        "groups": ["ext_todo_todo"],
                        "add_groups": ["ext_memory_mem"]
                    }),
                ),
                CapabilityCall::new(
                    "pb_rm_kernel",
                    "patch_bot",
                    json!({ "bot_id": emily_id.as_str(), "remove_groups": ["kernel"] }),
                ),
                CapabilityCall::new(
                    "pb_bad_wake",
                    "patch_bot",
                    json!({
                        "bot_id": emily_id.as_str(),
                        "add_groups": ["nonexistent_group"],
                        "text": "should NOT be delivered"
                    }),
                ),
            ],
        }),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "pb_upgrade",
            "patch_bot",
            json!({
                "bot_id": emily_id.as_str(),
                "add_groups": ["ext_todo_todo", "ext_memory_mem"],
                "append_instructions": "Use todo for multi-step builds.",
                "text": "You now have todo and memory; start building."
            }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "qb_detail",
                    "query_bots",
                    json!({ "bot_id": emily_id.as_str() }),
                ),
                CapabilityCall::new("qb_page1", "query_bots", json!({ "limit": 1 })),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("upgraded")));
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("building with todo")));
    h.kernel.step().await?;
    h.wait_until_bots_idle().await;

    let fg_reqs = h.oracle.recorded_requests();
    // Verify Turn 2 Foreground `<runtime_snapshot>` surfaced `mounted_groups` and `patch_bot` protocol rule.
    let turn2_fg = fg_reqs
        .iter()
        .find(|r| {
            r.model == "foreground"
                && r.items.iter().any(|it| match it {
                    EventKind::User { parts } => concat_parts_text(parts).contains("upgrade emily"),
                    _ => false,
                })
        })
        .ok_or("missing turn 2 fg req")?;
    let fg_sys = concat_parts_text(&turn2_fg.system);
    assert!(
        fg_sys.contains("`patch_bot`"),
        "Foreground protocol must advertise patch_bot: {fg_sys}"
    );
    let snapshot = turn2_fg
        .items
        .iter()
        .find_map(|it| match it {
            EventKind::User { parts } => {
                let t = concat_parts_text(parts);
                t.contains("<runtime_snapshot>").then_some(t)
            }
            _ => None,
        })
        .ok_or("missing runtime_snapshot")?;
    assert!(
        snapshot.contains("\"mounted_groups\":[\"ext_embodied_body\"]"),
        "Foreground <runtime_snapshot> must surface mounted_groups: {snapshot}"
    );

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 80).await?;
    let cap_res = |cid: &str| {
        fg_events.iter().find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == cid => Some((*is_error, concat_parts_text(parts))),
            _ => None,
        })
    };

    let (e_bad, t_bad) = cap_res("sp_bad_group").ok_or("missing sp_bad_group")?;
    assert!(e_bad && t_bad.contains("[unknown_group]") && t_bad.contains("'ext_todo_todo'"));
    let (e_fgo, t_fgo) = cap_res("sp_fg_only").ok_or("missing sp_fg_only")?;
    assert!(e_fgo && t_fgo.contains("Foreground-only"));
    let (e_hint, t_hint) = cap_res("pb_name_hint").ok_or("missing pb_name_hint")?;
    assert!(e_hint && t_hint.contains(emily_id.as_str()));
    let (err_msg_only, text_msg_only) = cap_res("pb_msg_only").ok_or("missing pb_msg_only")?;
    assert!(err_msg_only && text_msg_only.contains("use 'talk'"));
    let (err_mutex, _) = cap_res("pb_mutex").ok_or("missing pb_mutex")?;
    assert!(err_mutex);
    let (err_rm_kernel, text_rm_kernel) = cap_res("pb_rm_kernel").ok_or("missing pb_rm_kernel")?;
    assert!(err_rm_kernel && text_rm_kernel.contains("kernel"));
    let (err_bad_wake, text_bad_wake) = cap_res("pb_bad_wake").ok_or("missing pb_bad_wake")?;
    assert!(err_bad_wake && text_bad_wake.contains("[unknown_group]"));

    let (e_up, t_up) = cap_res("pb_upgrade").ok_or("missing pb_upgrade")?;
    assert!(!e_up, "expected pb_upgrade success, got: {t_up}");
    let up_json: serde_json::Value = serde_json::from_str(&t_up)?;
    assert_eq!(
        up_json["mounted_groups"],
        json!(["ext_embodied_body", "ext_todo_todo", "ext_memory_mem"])
    );
    assert_eq!(up_json["applies_on"], "this_run");
    assert_eq!(up_json["message_delivered"], true);

    let (e_det, t_det) = cap_res("qb_detail").ok_or("missing qb_detail")?;
    assert!(!e_det);
    let det_json: serde_json::Value = serde_json::from_str(&t_det)?;
    assert_eq!(
        det_json["instructions"],
        "Be friendly in game.\n\nUse todo for multi-step builds."
    );
    assert_eq!(
        det_json["mounted_groups"],
        json!(["ext_embodied_body", "ext_todo_todo", "ext_memory_mem"])
    );

    let (e_p1, t_p1) = cap_res("qb_page1").ok_or("missing qb_page1")?;
    assert!(!e_p1);
    let p1_json: serde_json::Value = serde_json::from_str(&t_p1)?;
    assert!(p1_json["items"][0].get("mounted_groups").is_some());
    let next_cursor = p1_json["next_cursor"]
        .as_str()
        .ok_or("expected opaque string next_cursor")?
        .to_owned();
    assert!(!next_cursor.contains('{'));

    // Verify Bot woke strictly once (NOT on failed pb_bad_wake) with all 3 capability groups mounted!
    let bot_reqs: Vec<_> = fg_reqs.iter().filter(|r| r.model == "bot").collect();
    assert_eq!(bot_reqs.len(), 1);
    assert!(
        bot_reqs[0]
            .capability_names
            .iter()
            .any(|n| n == "ext_todo_todo__set")
    );
    assert!(
        bot_reqs[0]
            .capability_names
            .iter()
            .any(|n| n == "ext_memory_mem__recall")
    );
    assert!(
        bot_reqs[0]
            .capability_names
            .iter()
            .any(|n| n == "ext_embodied_body__observe")
    );

    // Turn 3: paginate with opaque cursor token + verify malformed cursor fails cleanly.
    send_text_frame(&h, &session, "o3", "page 2").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "qb_page2",
                    "query_bots",
                    json!({ "cursor": next_cursor, "limit": 5 }),
                ),
                CapabilityCall::new(
                    "qb_bad_tok",
                    "query_bots",
                    json!({ "cursor": "not-valid-base64!!!" }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("paged")));
    h.kernel.step().await?;

    let fg_events_after = h.events.list_since(Timeline::Foreground, 0, 120).await?;
    let cap_res_after = |cid: &str| {
        fg_events_after.iter().find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == cid => Some((*is_error, concat_parts_text(parts))),
            _ => None,
        })
    };
    let (e_p2, t_p2) = cap_res_after("qb_page2").ok_or("missing qb_page2")?;
    assert!(!e_p2, "opaque cursor pagination failed: {t_p2}");
    let p2_json: serde_json::Value = serde_json::from_str(&t_p2)?;
    assert_eq!(p2_json["items"].as_array().map(Vec::len), Some(1));
    assert!(p2_json.get("next_cursor").is_none());
    let (err_bad_cursor, text_bad_cursor) =
        cap_res_after("qb_bad_tok").ok_or("missing qb_bad_tok")?;
    assert!(err_bad_cursor && text_bad_cursor.contains("malformed pagination token"));
    Ok(())
}
