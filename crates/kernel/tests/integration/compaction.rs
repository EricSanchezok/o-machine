// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compaction & KV-cache alignment integration tests:
//! 1. Foreground post-turn single-flight async compaction (`StateStore[FOREGROUND_COMPACTION_KEY]`).
//! 2. Bot mid-turn step-synchronous and turn-end single-flight async single-summary compaction +
//!    deterministic `BotRecord.anchor` re-insertion and expired ephemeral `Blob` placeholder fallback.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityGroupMeta, CapabilityOutput, InvokeContext};
use kernel::foreground::{FOREGROUND_COMPACTION_KEY, ForegroundCompaction};
use kernel::hook::{BeforeInferOutput, Hook, HookContext, HookMeta, HookPoint};
use kernel::oracle::Context;
use kernel::runtime::trim_context_for_overflow;
use kernel::store::{BlobStore, EventStore, NewEvent, StateStore};
use kernel::telemetry::Telemetry;
use kernel::{KernelError, OracleErrorKind};
use proto::Bytes;
use proto::Value;
use proto::capability::{AgentExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority};
use proto::hook::{HookInput, HookOutput};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_text_frame,
    text_turn,
};

struct EphemeralBlobCapability {
    spec: CapabilitySpec,
}

#[async_trait]
impl Capability for EphemeralBlobCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        let id = ctx
            .blobs
            .put(BlobData {
                mime: "image/png".to_owned(),
                bytes: Bytes::from_static(b"\x89PNG_SCREENSHOT"),
                name: Some("screen.png".to_owned()),
            })
            .await?;
        Ok(CapabilityOutput::ok(vec![Part::Blob {
            id,
            mime: "image/png".to_owned(),
            name: Some("screen.png".to_owned()),
        }]))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_post_turn_compaction_persists_cursor_and_keeps_zone_0_static() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_compaction_watermark_pct = 75;
    cfg.foreground_min_recent_groups = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);

    let (session, _rx) = h.connect_channel("cli:fg", "cli", "tok-fg")?;

    // Turn 1: below watermark (`120 + 24 < 750`).
    send_text_frame(&h, &session, "t1", "my favorite editor is Zed").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("noted zed")));
    h.kernel.step().await?;

    // Turn 2: crosses 75% watermark (`800 + 24 >= 750`), spawning background single-flight compactor!
    send_text_frame(&h, &session, "t2", "now plan sprint").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::with_input_tokens(text_turn("sprint planned"), 800),
    );
    h.oracle.push_step(
        "generate:foreground",
        ScriptedStep::turn(text_turn("User prefers Zed editor.")),
    );
    h.kernel.step().await?;
    h.kernel.flush_compactor().await;

    let state_ref: &dyn StateStore = h.state.as_ref();
    let saved: ForegroundCompaction = state_ref
        .get_typed(FOREGROUND_COMPACTION_KEY)
        .await?
        .ok_or("expected ForegroundCompaction in StateStore")?;
    assert!(saved.compacted_through_id > 0);
    assert_eq!(saved.summary, "User prefers Zed editor.");

    let comp_usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("kernel:foreground_compactor"), 16)
        .await?;
    assert_eq!(comp_usage.len(), 1);
    assert_eq!(comp_usage[0].usage.model, "foreground");

    // Turn 3: `Zone 0` (`ctx.system`) stays byte-identical while `Zone 1` (`ctx.items[0]`) carries summary!
    send_text_frame(&h, &session, "t3", "what next?").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ready")));
    h.kernel.step().await?;

    let fg_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "foreground" && !r.is_generate)
        .collect();
    assert_eq!(fg_reqs[0].system, fg_reqs[2].system);
    let turn3_head = match &fg_reqs[2].items[0] {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    };
    assert!(turn3_head.contains(
        "<archived_history_summary>\nUser prefers Zed editor.\n</archived_history_summary>"
    ));
    assert!(!fg_reqs[2].items.iter().any(|i| match i {
        EventKind::User { parts } => concat_parts_text(parts).contains("favorite editor is Zed"),
        _ => false,
    }));
    Ok(())
}

fn register_bot_compaction_tools(h: &TestHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "work".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Indexing & UI snapshots".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(StaticCapability {
                spec: CapabilitySpec {
                    name: "step".to_owned(),
                    description: "step".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
                output: "step-ok".to_owned(),
            }),
            Arc::new(EphemeralBlobCapability {
                spec: CapabilitySpec {
                    name: "snap".to_owned(),
                    description: "snap".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                },
            }),
        ],
    )?;
    Ok(())
}

fn assert_post_compaction_anchor_preserved(h: &TestHarness) {
    let bot_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "bot" && !r.is_generate)
        .collect();
    assert_eq!(bot_reqs[0].system, bot_reqs[2].system);
    let item0 = match &bot_reqs[2].items[0] {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    };
    let item1 = match &bot_reqs[2].items[1] {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    };
    assert!(item0.contains("Captured initial UI snapshot s1."));
    assert!(item1.contains("<task_anchor>"));
    assert!(item1.contains("Execute migration v2 end-to-end"));
    assert!(item1.contains("</task_anchor>"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_step_compaction_reinserts_latest_user_anchor_and_handles_expired_blobs() -> TestResult
{
    let mut cfg = TestHarness::default_config();
    cfg.ephemeral_blob_ttl = Duration::from_secs(60);
    cfg.bot.compaction_watermark_pct = 75;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);
    register_bot_compaction_tools(&h)?;

    // Single-task Bot run: Step 1 produces ephemeral blob, Step 2 crosses 75% watermark -> compacts!
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("s1", "work__snap", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(call_turn("s2", "work__step", json!({})), 820),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::turn(text_turn("Captured initial UI snapshot s1.")),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(text_turn("Migration v2 complete.")),
    );

    let spawned = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("migrator", "Schema migrator")
                .with_parts(vec![Part::text("Execute migration v2 end-to-end")]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let rec = h
        .kernel
        .bots()
        .get(&spawned.id)
        .await?
        .ok_or("missing bot record")?;
    assert!(rec.compacted_through_id > 0);
    assert_eq!(
        rec.compacted_summary.as_deref(),
        Some("Captured initial UI snapshot s1.")
    );
    assert!(rec.anchor.is_some());

    let bot_comp_usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("kernel:bot_compactor:"), 16)
        .await?;
    assert_eq!(bot_comp_usage.len(), 1);
    assert_eq!(bot_comp_usage[0].usage.model, "bot");
    assert_post_compaction_anchor_preserved(&h);

    // Advance clock past ephemeral TTL, sweep unpinned Bot blob, and wake Bot with a new `talk`:
    // new `talk` becomes the sole anchor (`anchor.event_id > compacted_through_id`, zero duplication).
    h.clock.advance_ms(120_000);
    assert_eq!(h.kernel.sweep_expired_blobs().await?, 1);

    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Vacuumed.")));
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::foreground(),
            &spawned.id,
            vec![Part::text("Now vacuum database")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let resume_reqs = h.oracle.recorded_requests();
    let resumed = resume_reqs
        .iter()
        .rev()
        .find(|r| r.model == "bot" && !r.is_generate)
        .ok_or("missing resumed bot req")?;
    let old_anchor_count = resumed
        .items
        .iter()
        .filter(|i| match i {
            EventKind::User { parts } => {
                concat_parts_text(parts).contains("Execute migration v2 end-to-end")
            }
            _ => false,
        })
        .count();
    assert_eq!(old_anchor_count, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_turn_end_compaction_runs_asynchronously_without_blocking_idle_or_stream_end()
-> TestResult {
    use proto::event::StreamFrame;
    use proto::signal::{Signal, SignalFilter, SignalTopic};
    use proto::store::BotStatus;
    use tokio::sync::Notify;

    let mut cfg = TestHarness::default_config();
    cfg.bot.compaction_watermark_pct = 75;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);
    register_bot_compaction_tools(&h)?;

    let mut sub = h.kernel.signals().subscribe(SignalFilter::topics([
        SignalTopic::Bots,
        SignalTopic::Stream,
    ]));

    // Step 1 (below watermark) runs a tool step; Step 2 (final no-call reply) crosses 75% watermark.
    // Compaction at turn end must NOT block `BotStatus::Idle` or `StreamFrame::End`!
    let comp_started = Arc::new(Notify::new());
    let comp_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(call_turn("s1", "work__step", json!({})), 300),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(text_turn("Final answer delivered."), 820),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&comp_started)),
            release: Arc::clone(&comp_release),
            turn: text_turn("Async turn-end summary of s1."),
        },
    );

    let bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("async-comp-bot", "Turn-end compactor")
                .with_parts(vec![Part::text("Run step then reply")]),
        )
        .await?;

    // Even while `generate:bot` compaction is blocked on the gate, the Bot must already be Idle
    // and have emitted both `BotStatusChanged(Idle)` and `StreamFrame::End`.
    h.wait_until_bots_idle().await;
    let idle_rec = h
        .kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing async-comp-bot")?;
    assert_eq!(idle_rec.status, BotStatus::Idle);
    assert_eq!(
        idle_rec.status_note.as_deref(),
        Some("Final answer delivered.")
    );
    assert_eq!(
        idle_rec.compacted_through_id, 0,
        "compaction is still blocked on gate while Bot is already Idle"
    );

    let mut saw_idle = false;
    let mut saw_stream_end = false;
    while let Ok(kernel::signal::SignalRecv::Signal(sig)) =
        tokio::time::timeout(Duration::from_millis(20), sub.recv()).await
    {
        match sig.as_ref() {
            Signal::BotStatusChanged {
                bot_id,
                status: BotStatus::Idle,
                ..
            } if *bot_id == bot.id => saw_idle = true,
            Signal::Stream {
                actor: proto::Actor::Bot { id, .. },
                frame: StreamFrame::End { .. },
                ..
            } if *id == bot.id => saw_stream_end = true,
            _ => {}
        }
    }
    assert!(saw_idle, "expected immediate BotStatusChanged(Idle)");
    assert!(saw_stream_end, "expected immediate StreamFrame::End");

    // Release the gated background compaction and verify persistence.
    comp_started.notified().await;
    comp_release.notify_one();
    h.kernel.bots().flush_background().await;

    let compacted = h
        .kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing compacted async-comp-bot")?;
    assert!(compacted.compacted_through_id > 0);
    assert_eq!(
        compacted.compacted_summary.as_deref(),
        Some("Async turn-end summary of s1.")
    );
    Ok(())
}

#[tokio::test]
async fn cursor_complete_pagination_loads_beyond_256_events_without_silent_amnesia() -> TestResult {
    let h = TestHarness::new();
    for i in 1..=270_u32 {
        h.events
            .append(NewEvent::foreground(
                None,
                EventKind::User {
                    parts: vec![Part::text(format!("short_msg_{i:03}"))],
                },
                false,
            ))
            .await?;
    }

    let (session, _rx) = h.connect_channel("cli:pg", "cli", "tok-pg")?;
    send_text_frame(&h, &session, "pg-1", "latest turn").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("seen all 270")));
    h.kernel.step().await?;

    let reqs = h.oracle.recorded_requests();
    let texts: Vec<String> = reqs[0]
        .items
        .iter()
        .filter_map(|item| match item {
            EventKind::User { parts } => Some(concat_parts_text(parts)),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t == "short_msg_001"));
    assert!(texts.iter().any(|t| t == "short_msg_270"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_overflow_heals_via_same_model_emergency_compact_then_falls_back_to_step_trim()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot.compaction_watermark_pct = 0; // Disable proactive watermark to force sudden ContextOverflow.
    let h = TestHarness::with_config(cfg);
    register_bot_compaction_tools(&h)?;

    // 1. Stage-1: Bot hits ContextOverflow mid-task -> runs same-model emergency compaction!
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("e1", "work__step", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("e2", "work__step", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "sudden spike > 100%",
        )),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::turn(text_turn("Emergency summary of e1.")),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("healed via compact")));

    let bot1 = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("emerg-compact", "Recovery worker")
                .with_parts(vec![Part::text("Run emergency compact task")]),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let rec1 = h.kernel.bots().get(&bot1.id).await?.ok_or("missing bot1")?;
    assert_eq!(rec1.status_note.as_deref(), Some("healed via compact"));
    assert_eq!(
        rec1.compacted_summary.as_deref(),
        Some("Emergency summary of e1.")
    );

    // 2. Stage-2: When emergency compaction also fails, falls back cleanly to single-group atomic step trim!
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("t1", "work__step", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("t2", "work__step", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt overflow",
        )),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::Unavailable,
            "compactor temporarily down",
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("healed via trim")));

    let bot2 = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("emerg-trim", "Fallback trim worker")
                .with_parts(vec![Part::text("Run single-group trim task")]),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let rec2 = h.kernel.bots().get(&bot2.id).await?.ok_or("missing bot2")?;
    assert_eq!(rec2.status_note.as_deref(), Some("healed via trim"));
    let traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("runtime.recovery"), 16)
        .await?;
    assert!(traces.iter().any(|t| {
        t.kind == "runtime.recovery"
            && t.payload["class"] == "context_healing"
            && t.payload["stage"] == "emergency_compact"
    }));
    assert!(traces.iter().any(|t| {
        t.kind == "runtime.recovery"
            && t.payload["class"] == "context_healing"
            && t.payload["stage"] == "deterministic_trim"
    }));
    Ok(())
}

async fn seed_foreground_send_turn(h: &TestHarness) -> TestResult {
    let blob_id = h
        .blobs
        .put(BlobData::new(
            "application/pdf",
            Some("architecture.pdf".to_owned()),
            Bytes::from_static(b"%PDF-1.4"),
        ))
        .await?;
    h.blobs
        .pin("kernel:events", std::slice::from_ref(&blob_id))
        .await?;
    let events = [
        (
            EventKind::User {
                parts: vec![
                    // >2 KiB leading text must not truncate away trailing Blob/Data descriptors.
                    Part::text(format!(
                        "Please summarize attached doc {}",
                        "x".repeat(3_000)
                    )),
                    Part::blob(
                        blob_id,
                        "application/pdf",
                        Some("architecture.pdf".to_owned()),
                    ),
                    Part::Data {
                        kind: "ticket".to_owned(),
                        payload: json!({ "ticket_id": "OPS-409", "priority": "p1" }),
                    },
                ],
            },
            false,
        ),
        (
            EventKind::Assistant(proto::event::AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![proto::capability::CapabilityCall::new(
                    "call_send_1",
                    "send",
                    json!({
                        "target": "cli:args",
                        "text": "Confirmed deployment window 03:00 UTC"
                    }),
                )],
            }),
            false,
        ),
        (
            EventKind::CapabilityResult {
                call_id: "call_send_1".to_owned(),
                parts: vec![Part::text("delivered")],
                is_error: false,
            },
            false,
        ),
        (EventKind::Assistant(text_turn("partial voice reply")), true),
    ];
    for (kind, interrupted) in events {
        h.events
            .append(NewEvent::foreground(None, kind, interrupted))
            .await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_transcript_preserves_call_args_blob_names_and_data_previews() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_compaction_watermark_pct = 75;
    cfg.foreground_min_recent_groups = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);

    let (session, _rx) = h.connect_channel("cli:args", "cli", "tok-args")?;
    seed_foreground_send_turn(&h).await?;

    // Turn 2: Crosses compaction watermark, feeding Turn 1 into `generate:foreground`.
    send_text_frame(&h, &session, "t2", "proceed").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::with_input_tokens(text_turn("ok"), 850),
    );
    h.oracle.push_step(
        "generate:foreground",
        ScriptedStep::turn(text_turn(
            "## Active Threads & Channels\n- cli:args confirmed 03:00 UTC",
        )),
    );
    h.kernel.step().await?;
    h.kernel.flush_compactor().await;

    let comp_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .find(|r| r.is_generate && r.model == "foreground")
        .ok_or("expected foreground compactor generate request")?;
    let comp_prompt = comp_req
        .items
        .iter()
        .map(|i| match i {
            EventKind::User { parts } => concat_parts_text(parts),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        comp_prompt.contains("-> call(call_send_1) send(")
            && comp_prompt.contains("Confirmed deployment window 03:00 UTC"),
        "compactor transcript must preserve call.args payloads: {comp_prompt}"
    );
    assert!(
        comp_prompt.contains("name=architecture.pdf"),
        "compactor transcript must preserve Blob filenames: {comp_prompt}"
    );
    assert!(
        comp_prompt.contains("[data ticket:") && comp_prompt.contains("OPS-409"),
        "compactor transcript must preserve Part::Data JSON previews: {comp_prompt}"
    );
    assert!(
        comp_prompt.contains("interrupted] partial voice reply"),
        "compactor transcript must preserve interrupted markers: {comp_prompt}"
    );
    Ok(())
}

struct DynamicBeforeInferHook {
    label: &'static str,
    phase: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    seen_triggers: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl Hook for DynamicBeforeInferHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        let HookInput::BeforeInfer(payload) = input else {
            return Err(KernelError::InvalidArgument("expected BeforeInfer".into()));
        };
        let n = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
        let phase = self.phase.load(Ordering::Acquire);
        let trigger = concat_parts_text(&payload.trigger_parts);
        self.seen_triggers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(trigger);
        Ok(HookOutput::BeforeInfer(BeforeInferOutput {
            inject_texts: vec![format!("[{}=v{phase} call={n}]", self.label)],
        }))
    }
}

struct MutatePhaseCapability {
    spec: CapabilitySpec,
    phase: Arc<AtomicUsize>,
    clock_advance_ms: i64,
    clock: Arc<kernel::ManualClock>,
}

#[async_trait]
impl Capability for MutatePhaseCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        self.phase.fetch_add(1, Ordering::AcqRel);
        if self.clock_advance_ms > 0 {
            self.clock.advance_ms(self.clock_advance_ms);
        }
        Ok(CapabilityOutput::text("mutated"))
    }
}

struct PhaseHookFixture {
    hook_calls: Arc<AtomicUsize>,
    seen_triggers: Arc<std::sync::Mutex<Vec<String>>>,
}

fn register_phase_hook_and_tool(
    h: &TestHarness,
    hook_label: &'static str,
    initial_phase: usize,
    exposure: AgentExposure,
    group_name: &str,
    tool_name: &str,
    clock_advance_ms: i64,
) -> kernel::Result<PhaseHookFixture> {
    let phase = Arc::new(AtomicUsize::new(initial_phase));
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let seen_triggers = Arc::new(std::sync::Mutex::new(Vec::new()));
    h.kernel.hooks().register(
        "test-phase-ext",
        HookMeta::new("live_state", HookPoint::BeforeInfer),
        Arc::new(DynamicBeforeInferHook {
            label: hook_label,
            phase: Arc::clone(&phase),
            calls: Arc::clone(&hook_calls),
            seen_triggers: Arc::clone(&seen_triggers),
        }),
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: group_name.to_owned(),
            exposure,
            interface: None,
            claim: Some("Stateful phase tool".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(MutatePhaseCapability {
            spec: CapabilitySpec {
                name: tool_name.to_owned(),
                description: "mutate hook phase".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            phase,
            clock_advance_ms,
            clock: Arc::clone(&h.clock),
        })],
    )?;
    Ok(PhaseHookFixture {
        hook_calls,
        seen_triggers,
    })
}

fn user_item_text(item: &EventKind) -> String {
    match item {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_mid_turn_compaction_reruns_before_infer_and_skips_wasted_exit_call() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot.compaction_watermark_pct = 75;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);
    let fixture =
        register_phase_hook_and_tool(&h, "live-tabs", 0, AgentExposure::Bot, "work", "step", 0)?;

    // Step 1 sees live-tabs=v0 (hook #1) and mutates phase -> 1.
    // Step 2 crosses watermark (820/1000) and mutates phase -> 2 -> compacts mid-turn & reruns hook #2!
    // Step 3 (final no-call turn) also crosses watermark -> compacts on exit with ctx=None (NO hook #3!).
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("s1", "work__step", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(call_turn("s2", "work__step", json!({})), 820),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::turn(text_turn("Archived step s1.")),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(text_turn("All steps complete."), 820),
    );
    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::turn(text_turn("Archived steps s1 and s2.")),
    );

    let _bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("researcher", "Long-running researcher")
                .with_parts(vec![Part::text("Research competitors end-to-end")]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    assert_eq!(
        fixture.hook_calls.load(Ordering::Acquire),
        2,
        "BeforeInfer must fire at Turn start and after mid-turn compaction, never on dead Turn exit"
    );
    let triggers = fixture
        .seen_triggers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(triggers.len(), 2);
    assert!(triggers[1].contains("Research competitors end-to-end"));

    let bot_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "bot" && !r.is_generate)
        .collect();
    assert_eq!(bot_reqs.len(), 3);
    assert_eq!(bot_reqs[0].system, bot_reqs[2].system);
    assert!(user_item_text(&bot_reqs[2].items[0]).contains("Archived step s1."));
    assert!(
        user_item_text(&bot_reqs[2].items[1]).contains("<task_anchor>")
            && user_item_text(&bot_reqs[2].items[1]).contains("Research competitors end-to-end")
    );
    assert!(
        user_item_text(&bot_reqs[2].items[2]).contains("[live-tabs=v2 call=2]"),
        "post-compaction Step 3 must receive refreshed Zone 3A after summary+anchor, got: {:?}",
        bot_reqs[2].items
    );
    assert!(
        user_item_text(&bot_reqs[2].items[3]).contains("<runtime_snapshot>")
            && user_item_text(&bot_reqs[2].items[3]).contains("\"now_utc\":"),
        "post-compaction Step 3 must retain UTC <runtime_snapshot> in Zone B3, got: {:?}",
        bot_reqs[2].items
    );

    // Stage-2 deterministic overflow trim must preserve the contiguous leading User prefix
    // [summary, anchor, Zone 3A, runtime_snapshot] intact while shedding older trailing tool steps.
    let mut trim_ctx = Context {
        system: bot_reqs[2].system.clone(),
        items: bot_reqs[2].items.clone(),
    };
    trim_ctx.items.push(EventKind::Assistant(call_turn(
        "s3",
        "work__step",
        json!({}),
    )));
    trim_ctx.items.push(EventKind::CapabilityResult {
        call_id: "s3".to_owned(),
        parts: vec![Part::text("mutated")],
        is_error: false,
    });
    assert!(trim_context_for_overflow(&mut trim_ctx));
    assert!(user_item_text(&trim_ctx.items[0]).contains("Archived step s1."));
    assert!(user_item_text(&trim_ctx.items[1]).contains("Research competitors end-to-end"));
    assert!(user_item_text(&trim_ctx.items[2]).contains("[live-tabs=v2 call=2]"));
    assert!(user_item_text(&trim_ctx.items[3]).contains("<runtime_snapshot>"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_emergency_compaction_reruns_before_infer_and_refreshes_runtime_snapshot()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_compaction_watermark_pct = 0; // Disable post-turn async compaction.
    let h = TestHarness::with_config(cfg);
    let _fixture = register_phase_hook_and_tool(
        &h,
        "fg-phase",
        1,
        AgentExposure::Foreground,
        "fgtools",
        "bump",
        5_000,
    )?;

    let (session, _rx) = h.connect_channel("cli:fg", "cli", "tok-fg")?;

    // Turn 1: establishes an older User group eligible for emergency archiving.
    send_text_frame(&h, &session, "fg-1", "remember alpha").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("noted alpha")));
    h.kernel.step().await?;

    // Turn 2: Step 1 bumps phase 1 -> 2 & advances clock +5000ms; Step 2 hits ContextOverflow ->
    // Stage-1 emergency_compact archives Turn 1 and re-projects Zone 3A + fresh <runtime_snapshot>.
    let before_bump_ms = h.clock.now_ms();
    send_text_frame(&h, &session, "fg-2", "finish beta").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("b1", "fgtools__bump", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "sudden foreground overflow",
        )),
    );
    h.oracle.push_step(
        "generate:foreground",
        ScriptedStep::turn(text_turn("Turn 1 summary: alpha noted.")),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("beta done")));
    h.kernel.step().await?;

    let fg_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "foreground" && !r.is_generate)
        .collect();
    let healed = fg_reqs.last().ok_or("missing healed foreground request")?;
    let user_texts: Vec<String> = healed
        .items
        .iter()
        .filter(|item| matches!(item, EventKind::User { .. }))
        .map(user_item_text)
        .collect();

    assert!(
        user_texts
            .first()
            .is_some_and(|t| t.contains("Turn 1 summary: alpha noted.")),
        "expected archived Zone 1 summary first, got: {user_texts:?}"
    );
    assert!(
        user_texts
            .iter()
            .any(|t| t.contains("[fg-phase=v2 call=3]")),
        "expected refreshed Zone 3A BeforeInfer output after emergency compaction, got: {user_texts:?}"
    );
    let expected_now_utc = proto::time::format_utc_rfc3339_with_weekday(before_bump_ms + 5_000);
    let expected_now = format!("\"now_utc\":\"{expected_now_utc}\"");
    assert!(
        user_texts.iter().any(|t| t.contains("<runtime_snapshot>")
            && t.contains(&expected_now)
            && !t.contains("now_ms")),
        "expected refreshed <runtime_snapshot> with advanced now_utc ({expected_now}) and no now_ms, got: {user_texts:?}"
    );
    assert!(
        user_texts.iter().any(|t| t.contains("finish beta")),
        "expected current turn user message retained, got: {user_texts:?}"
    );
    Ok(())
}
