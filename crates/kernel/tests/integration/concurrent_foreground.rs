// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for Layer 4 [`TrajectoryCoordinator`] and multi-turn `Gateway`:
//! parallel independent commits, mid-flight append-only coalescing with byte-identical KV prefix
//! preservation, multi-conflict cancel-and-merge, Tier-1 rebase + `r_max` lease escalation,
//! Early Semantic Barrier (`Immediate`) FIFO flush ordering, partial external flush leased
//! recovery without replay, targeted cancellation, and concurrency-cap priority admission.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityGroupMeta, CapabilityOutput, InvokeContext};
use kernel::gateway::{DataSession, TokenPolicy};
use kernel::oracle::{
    Context, FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle,
};
use kernel::store::{BlobStore, BotStore, EventStore, StateStore, Timeline};
use kernel::telemetry::{Telemetry, Usage};
use kernel::{CancelToken, Clock, Kernel, KernelConfig, KernelDeps, ManualClock};
use proto::SourceId;
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityEffect, CapabilitySpec, InterruptPolicy,
};
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source, StreamFrame};
use proto::wire::{ControlRequest, DataClientFrame, DataServerFrame};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use crate::TestResult;
use crate::harness::{
    TestBlobStore, TestBotStore, TestEventStore, TestStateStore, TestTelemetry, call_turn,
    concat_parts_text, drain_channel, text_turn,
};

type InferFut = Pin<Box<dyn Future<Output = kernel::Result<InferOutcome>> + Send>>;
type InferHandler = Arc<dyn Fn(String, bool, Context, CancelToken) -> InferFut + Send + Sync>;

struct CallbackOracle {
    handler: InferHandler,
}

impl CallbackOracle {
    fn new<F, Fut>(f: F) -> Self
    where
        F: Fn(String, bool, Context, CancelToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = kernel::Result<InferOutcome>> + Send + 'static,
    {
        Self {
            handler: Arc::new(move |model, is_gen, ctx, cancel| {
                Box::pin(f(model, is_gen, ctx, cancel))
            }),
        }
    }
}

#[async_trait]
impl Oracle for CallbackOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec {
            id: name.to_owned(),
            vendor: "test".to_owned(),
            supported_mimes: vec!["text/*".to_owned()],
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
            supports_reasoning: None,
        })
    }

    fn models(&self) -> Vec<ModelSpec> {
        ["foreground", "arbiter"]
            .into_iter()
            .filter_map(|m| self.model(m))
            .collect()
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let is_generate = req.capabilities.is_empty();
        let outcome = (self.handler)(
            req.model.to_owned(),
            is_generate,
            req.context.clone(),
            cancel.clone(),
        )
        .await?;
        for part in &outcome.turn.parts {
            if let Part::Text { text } = part {
                on_delta(InferDelta::Text(text));
            }
        }
        Ok(outcome)
    }
}

fn sample_usage(model: &str, input_tokens: u64, output_tokens: u64) -> Usage {
    Usage {
        model: model.to_owned(),
        vendor: "test".to_owned(),
        input_tokens,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens,
        reasoning_tokens: 0,
        cost_usd: None,
        ttft_ms: Some(2),
        latency_ms: 8,
    }
}

fn outcome_ok(model: &str, turn: AssistantTurn) -> InferOutcome {
    let finish_reason = if turn.calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    InferOutcome {
        turn,
        usage: sample_usage(model, 80, 20),
        finish_reason,
    }
}

fn outcome_text(model: &str, text: &str) -> InferOutcome {
    outcome_ok(model, text_turn(text))
}

fn arbiter_commute(model: &str) -> InferOutcome {
    outcome_text(
        model,
        r#"{"conflict_probability": 0.01, "revoked_call_ids": [], "reason": "independent"}"#,
    )
}

struct ConcurrentHarness {
    kernel: Arc<Kernel>,
    events: Arc<TestEventStore>,
    state: Arc<TestStateStore>,
}

impl ConcurrentHarness {
    fn new(mut config: KernelConfig, oracle: Arc<dyn Oracle>) -> Self {
        "foreground".clone_into(&mut config.default_model);
        config.arbiter_model = Some("arbiter".to_owned());
        config.metrics_sample_interval = Duration::ZERO;
        config.blob_sweep_interval = Duration::ZERO;
        config.auth_maintenance_interval = Duration::ZERO;

        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
        let events = Arc::new(TestEventStore::new(
            Arc::clone(&blobs),
            Arc::clone(&clock) as Arc<dyn Clock>,
        ));
        let bots = Arc::new(TestBotStore::default());
        let state = Arc::new(TestStateStore::default());
        let telemetry = Arc::new(TestTelemetry::default());
        let kernel = Arc::new(Kernel::with_clock(
            config,
            Arc::clone(&clock) as Arc<dyn Clock>,
            KernelDeps {
                events: Arc::clone(&events) as Arc<dyn EventStore>,
                bots: Arc::clone(&bots) as Arc<dyn BotStore>,
                state: Arc::clone(&state) as Arc<dyn StateStore>,
                blobs: Arc::clone(&blobs) as Arc<dyn BlobStore>,
                secrets: None,
                oracle,
                telemetry: Arc::clone(&telemetry) as Arc<dyn Telemetry>,
            },
        ));
        Self {
            kernel,
            events,
            state,
        }
    }

    fn connect(
        &self,
        sid: &str,
        token: &str,
    ) -> Result<(DataSession, mpsc::Receiver<DataServerFrame>), Box<dyn std::error::Error>> {
        let source_id = SourceId::new(sid)?;
        self.kernel
            .gateway()
            .set_memory_token(token, TokenPolicy::full(source_id.clone()))?;
        let (session, rx) = self
            .kernel
            .gateway()
            .connect_data(token, Source::new(source_id, "cli"))?;
        Ok((session, rx))
    }

    async fn send(
        &self,
        session: &DataSession,
        idem: &str,
        text: &str,
        priority: Priority,
    ) -> kernel::Result<()> {
        self.kernel
            .gateway()
            .handle_data_frame(
                session,
                DataClientFrame::Send {
                    idempotency_key: idem.to_owned(),
                    parts: vec![Part::text(text)],
                    priority,
                    reply_to: None,
                    meta: proto::Map::new(),
                },
            )
            .await
    }

    async fn wait_for_version(&self, target: u64) -> TestResult {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.events.foreground_head().await?.version < target {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for foreground version >= {target}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    async fn wait_for_inbox_empty_and_settle(&self) -> TestResult {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !self.kernel.foreground_inbox().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        Ok(())
    }
}

async fn wait_for_count(counter: &AtomicUsize, notify: &Notify, target: usize) -> TestResult {
    tokio::time::timeout(Duration::from_secs(2), async {
        while counter.load(Ordering::Acquire) < target {
            notify.notified().await;
        }
    })
    .await?;
    Ok(())
}

async fn wait_for_capability_call(
    rx: &mut mpsc::Receiver<DataServerFrame>,
    target_call_id: &str,
    frames: &mut Vec<DataServerFrame>,
) -> TestResult {
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            let matched = matches!(
                &frame,
                DataServerFrame::Stream {
                    frame: StreamFrame::CapabilityCall { call_id, .. },
                    ..
                } if call_id == target_call_id
            );
            frames.push(frame);
            if matched {
                return Ok::<(), Box<dyn std::error::Error>>(());
            }
        }
        Err("channel closed before CapabilityCall".into())
    })
    .await?
}

fn latest_user_contains(ctx: &Context, needle: &str) -> bool {
    ctx.items
        .iter()
        .rev()
        .find_map(|item| match item {
            EventKind::User { parts } => {
                let text = concat_parts_text(parts);
                (!text.contains("<runtime_snapshot>") && !text.contains("<revocation_note>"))
                    .then_some(text)
            }
            _ => None,
        })
        .is_some_and(|text| text.contains(needle))
}

fn context_contains(ctx: &Context, needle: &str) -> bool {
    ctx.items.iter().any(|item| match item {
        EventKind::Assistant(turn) => concat_parts_text(&turn.parts).contains(needle),
        EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => {
            concat_parts_text(parts).contains(needle)
        }
    })
}

fn join_user_items(ctx: &Context) -> String {
    ctx.items
        .iter()
        .filter_map(|item| match item {
            EventKind::User { parts } => Some(concat_parts_text(parts)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_tool_result(ctx: &Context, call_id: &str) -> bool {
    ctx.items.iter().any(|item| {
        matches!(
            item,
            EventKind::CapabilityResult { call_id: cid, .. } if cid == call_id
        )
    })
}

struct CountingCapability {
    spec: CapabilitySpec,
    calls: Arc<AtomicUsize>,
    log: Option<Arc<Mutex<Vec<String>>>>,
    tag: String,
    fail_with: Option<(&'static str, &'static str)>,
}

#[async_trait]
impl Capability for CountingCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        if let Some(log) = &self.log {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(self.tag.clone());
        }
        if let Some((code, msg)) = self.fail_with {
            Ok(CapabilityOutput::error_text(code, msg))
        } else {
            Ok(CapabilityOutput::text(format!("ok:{}", self.tag)))
        }
    }
}

fn make_spec(name: &str, effect: CapabilityEffect) -> CapabilitySpec {
    CapabilitySpec {
        name: name.to_owned(),
        description: format!("test tool {name}"),
        params_schema: json!({
            "type": "object",
            "properties": { "target": { "type": "string" } }
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect,
        surface: proto::InvocationSurface::Direct,
    }
}

fn register_mail_group(h: &ConcurrentHarness, mail_calls: &Arc<AtomicUsize>) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "mail".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(CountingCapability {
            spec: make_spec(
                "send",
                CapabilityEffect::deferrable(vec![], vec!["mail:{target}".to_owned()]),
            ),
            calls: Arc::clone(mail_calls),
            log: None,
            tag: "mail_send".to_owned(),
            fail_with: None,
        })],
    )?;
    Ok(())
}

fn register_doc_group(h: &ConcurrentHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "doc".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(CountingCapability {
                spec: make_spec(
                    "read",
                    CapabilityEffect::read_only(vec!["doc:{target}".to_owned()]),
                ),
                calls: Arc::new(AtomicUsize::new(0)),
                log: None,
                tag: "doc_read".to_owned(),
                fail_with: None,
            }),
            Arc::new(CountingCapability {
                spec: make_spec(
                    "write",
                    CapabilityEffect::deferrable(vec![], vec!["doc:{target}".to_owned()]),
                ),
                calls: Arc::new(AtomicUsize::new(0)),
                log: None,
                tag: "doc_write".to_owned(),
                fail_with: None,
            }),
        ],
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_independent_trajectories_commit_out_of_order_and_flush_staged_once() -> TestResult
{
    let t1_staged = Arc::new(Notify::new());
    let t1_release = Arc::new(Notify::new());
    let mail_calls = Arc::new(AtomicUsize::new(0));

    let t1_staged_c = Arc::clone(&t1_staged);
    let t1_release_c = Arc::clone(&t1_release);
    let oracle = Arc::new(CallbackOracle::new(move |model, is_gen, ctx, _cancel| {
        let t1_staged = Arc::clone(&t1_staged_c);
        let t1_release = Arc::clone(&t1_release_c);
        async move {
            if is_gen {
                return Ok(arbiter_commute(&model));
            }
            if latest_user_contains(&ctx, "flight query") {
                return Ok(outcome_text(&model, "Flight departs at 18:30."));
            }
            if !has_tool_result(&ctx, "c_mail") {
                return Ok(outcome_ok(
                    &model,
                    call_turn("c_mail", "mail__send", json!({"target": "boss"})),
                ));
            }
            t1_staged.notify_one();
            t1_release.notified().await;
            Ok(outcome_text(&model, "Email queued and sent to boss."))
        }
    }));

    let h = ConcurrentHarness::new(KernelConfig::default(), oracle);
    register_mail_group(&h, &mail_calls)?;
    let (session, mut rx) = h.connect("cli:user", "tok-u")?;
    let runner = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { runner.run().await });

    h.send(
        &session,
        "m1",
        "draft and send weekly email",
        Priority::High,
    )
    .await?;
    t1_staged.notified().await;
    assert_eq!(mail_calls.load(Ordering::Acquire), 0);

    // Independent T2 commits v=1 before T1 finishes while T1's Deferrable action stays staged.
    h.send(&session, "m2", "flight query please", Priority::High)
        .await?;
    h.wait_for_version(1).await?;
    assert_eq!(mail_calls.load(Ordering::Acquire), 0);

    // Release T1 -> validates Commute, flushes mail__send ONCE, commits v=2.
    t1_release.notify_one();
    h.wait_for_version(2).await?;
    h.kernel.shutdown();
    run_task.await??;

    assert_eq!(mail_calls.load(Ordering::Acquire), 1);
    let commits = h.events.list_foreground_commits_since(0).await?;
    assert_eq!(commits.len(), 2);
    assert!(commits[0].footprint.summary.contains("Flight departs"));
    assert_eq!(commits[1].footprint.writes, vec!["kernel:mail:boss"]);
    assert!(
        commits[1]
            .footprint
            .summary
            .contains("actions: mail__send(")
    );

    let frames = drain_channel(&mut rx);
    let bound_count = frames
        .iter()
        .filter(|f| {
            matches!(
                f,
                DataServerFrame::Stream {
                    frame: StreamFrame::TrajectoryBound { .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(bound_count, 2);
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
            frame: StreamFrame::CapabilityResult { call_id, staged: true, .. },
            ..
        } if call_id == "c_mail"
    )));
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
            frame: StreamFrame::CapabilityResult { call_id, staged: false, is_error: false, .. },
            ..
        } if call_id == "c_mail"
    )));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn single_conflict_mid_flight_coalescing_revokes_staged_action_and_preserves_kv_prefix()
-> TestResult {
    let step2_entered = Arc::new(Notify::new());
    let recorded_contexts: Arc<Mutex<Vec<Vec<EventKind>>>> = Arc::new(Mutex::new(Vec::new()));
    let mail_calls = Arc::new(AtomicUsize::new(0));

    let step2_c = Arc::clone(&step2_entered);
    let recorded_c = Arc::clone(&recorded_contexts);
    let oracle = Arc::new(CallbackOracle::new(move |model, is_gen, ctx, cancel| {
        let step2_entered = Arc::clone(&step2_c);
        let recorded = Arc::clone(&recorded_c);
        async move {
            if is_gen {
                return Ok(outcome_text(
                    &model,
                    r#"{"conflict_probability": 0.96, "revoked_call_ids": ["c_mail"], "reason": "user cancelled email send"}"#,
                ));
            }
            recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(ctx.items.clone());

            if !has_tool_result(&ctx, "c_mail") {
                return Ok(outcome_ok(
                    &model,
                    call_turn("c_mail", "mail__send", json!({"target": "boss"})),
                ));
            }
            if !latest_user_contains(&ctx, "save as draft instead") {
                step2_entered.notify_one();
                cancel.cancelled().await;
                return Ok(InferOutcome {
                    turn: AssistantTurn {
                        parts: vec![Part::text("Sending now")],
                        reasoning: Vec::new(),
                        calls: Vec::new(),
                    },
                    usage: sample_usage(&model, 80, 8),
                    finish_reason: FinishReason::Cancelled,
                });
            }
            Ok(outcome_text(
                &model,
                "Cancelled email send and saved draft.",
            ))
        }
    }));

    let h = ConcurrentHarness::new(KernelConfig::default(), oracle);
    register_mail_group(&h, &mail_calls)?;
    let (session, _rx) = h.connect("cli:user", "tok-u")?;
    let step_kernel = Arc::clone(&h.kernel);
    h.send(
        &session,
        "m1",
        "send quarterly email to boss",
        Priority::High,
    )
    .await?;
    let step_task = tokio::spawn(async move { step_kernel.step().await });

    step2_entered.notified().await;
    h.send(
        &session,
        "m2",
        "wait do not send, save as draft instead",
        Priority::High,
    )
    .await?;

    let final_event = step_task.await??.ok_or("expected committed turn")?;
    assert!(!final_event.interrupted);
    assert_eq!(mail_calls.load(Ordering::Acquire), 0);

    let reqs = recorded_contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(reqs.len(), 3);
    assert_eq!(&reqs[2][..reqs[1].len()], reqs[1].as_slice());
    assert!(reqs[2][reqs[1].len()..].iter().any(|item| matches!(
        item,
        EventKind::User { parts } if concat_parts_text(parts).contains("<revocation_note>")
    )));

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    assert!(!fg_events.iter().any(|ev| match &ev.kind {
        EventKind::User { parts } => concat_parts_text(parts).contains("<revocation_note>"),
        _ => false,
    }));
    assert!(fg_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, parts, is_error: true }
            if call_id == "c_mail" && concat_parts_text(parts).contains("[cancelled before commit]")
    )));
    let commits = h.events.list_foreground_commits_since(0).await?;
    assert_eq!(commits.len(), 1);
    assert!(commits[0].footprint.writes.is_empty());
    Ok(())
}

fn non_snapshot_user_texts(ctx: &Context) -> Vec<String> {
    ctx.items
        .iter()
        .filter_map(|item| match item {
            EventKind::User { parts } => {
                let text = concat_parts_text(parts);
                (!text.contains("<runtime_snapshot>")).then_some(text)
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_conflict_cancel_and_merge_transfers_pending_channels_in_arrival_order() -> TestResult
{
    let u1_running = Arc::new(Notify::new());
    let u2_running = Arc::new(Notify::new());
    let merged_user_texts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let u1_c = Arc::clone(&u1_running);
    let u2_c = Arc::clone(&u2_running);
    let merged_c = Arc::clone(&merged_user_texts);
    let oracle = Arc::new(CallbackOracle::new(move |model, is_gen, ctx, cancel| {
        let u1_running = Arc::clone(&u1_c);
        let u2_running = Arc::clone(&u2_c);
        let merged_texts = Arc::clone(&merged_c);
        async move {
            if is_gen {
                let prob = if join_user_items(&ctx).contains("switch to Kyoto") {
                    0.95
                } else {
                    0.05
                };
                return Ok(outcome_text(
                    &model,
                    &format!(
                        r#"{{"conflict_probability": {prob}, "revoked_call_ids": [], "reason": "test"}}"#
                    ),
                ));
            }
            if latest_user_contains(&ctx, "switch to Kyoto") {
                *merged_texts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    non_snapshot_user_texts(&ctx);
                return Ok(outcome_text(
                    &model,
                    "Rebooked both flight and hotel to Kyoto.",
                ));
            }
            if latest_user_contains(&ctx, "book Tokyo flight") {
                u1_running.notify_one();
                cancel.cancelled().await;
                return Err(kernel::KernelError::Cancelled);
            }
            if latest_user_contains(&ctx, "book Tokyo hotel") {
                u2_running.notify_one();
                cancel.cancelled().await;
                return Err(kernel::KernelError::Cancelled);
            }
            Ok(outcome_text(&model, "unexpected"))
        }
    }));

    let h = ConcurrentHarness::new(KernelConfig::default(), oracle);
    let (session, mut rx) = h.connect("cli:travel", "tok-t")?;
    let step_kernel = Arc::clone(&h.kernel);
    h.send(&session, "t1", "book Tokyo flight", Priority::High)
        .await?;
    let step_task = tokio::spawn(async move { step_kernel.step().await });

    u1_running.notified().await;
    h.send(&session, "t2", "book Tokyo hotel", Priority::High)
        .await?;
    u2_running.notified().await;
    h.send(
        &session,
        "t3",
        "cancel Tokyo, switch to Kyoto for both",
        Priority::High,
    )
    .await?;

    let done = step_task.await??.ok_or("expected merged commit")?;
    assert!(!done.interrupted);
    let merged = merged_user_texts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(merged.len(), 3);
    assert!(merged[0].contains("book Tokyo flight"));
    assert!(merged[1].contains("book Tokyo hotel"));
    assert!(merged[2].contains("switch to Kyoto"));
    assert_eq!(h.events.foreground_head().await?.version, 1);
    assert!(
        h.state
            .scan("kernel:channel:pending:", 32)
            .await?
            .is_empty()
    );

    let coalesced_targets: Vec<u64> = drain_channel(&mut rx)
        .into_iter()
        .filter_map(|f| match f {
            DataServerFrame::Stream {
                frame: StreamFrame::TrajectoryCoalesced { into_turn_id },
                ..
            } => Some(into_turn_id),
            _ => None,
        })
        .collect();
    assert_eq!(coalesced_targets.len(), 2);
    assert_eq!(coalesced_targets[0], coalesced_targets[1]);
    Ok(())
}

struct RebaseTestGates {
    attempts: AtomicUsize,
    paused: [Notify; 3],
    release: [Notify; 3],
    bystander_started: AtomicUsize,
    tier2_val_calls: AtomicUsize,
}

impl RebaseTestGates {
    fn new() -> Self {
        Self {
            attempts: AtomicUsize::new(0),
            paused: [Notify::new(), Notify::new(), Notify::new()],
            release: [Notify::new(), Notify::new(), Notify::new()],
            bystander_started: AtomicUsize::new(0),
            tier2_val_calls: AtomicUsize::new(0),
        }
    }
}

fn build_rebase_oracle(gates: Arc<RebaseTestGates>) -> Arc<dyn Oracle> {
    Arc::new(CallbackOracle::new(move |model, is_gen, ctx, _cancel| {
        let g = Arc::clone(&gates);
        async move {
            if is_gen {
                if join_user_items(&ctx).contains("recently_completed_updates") {
                    g.tier2_val_calls.fetch_add(1, Ordering::AcqRel);
                }
                return Ok(arbiter_commute(&model));
            }
            if latest_user_contains(&ctx, "writer-1") {
                if !has_tool_result(&ctx, "w1") {
                    return Ok(outcome_ok(
                        &model,
                        call_turn("w1", "doc__write", json!({"target": "spec"})),
                    ));
                }
                return Ok(outcome_text(&model, "writer-1 committed"));
            }
            if latest_user_contains(&ctx, "writer-2") {
                if !has_tool_result(&ctx, "w2") {
                    return Ok(outcome_ok(
                        &model,
                        call_turn("w2", "doc__write", json!({"target": "spec"})),
                    ));
                }
                return Ok(outcome_text(&model, "writer-2 committed"));
            }
            if latest_user_contains(&ctx, "bystander-4") {
                g.bystander_started.fetch_add(1, Ordering::AcqRel);
                return Ok(outcome_text(&model, "bystander-4 ran after lease released"));
            }
            if !has_tool_result(&ctx, "r1") {
                return Ok(outcome_ok(
                    &model,
                    call_turn("r1", "doc__read", json!({"target": "spec"})),
                ));
            }
            let idx = g.attempts.fetch_add(1, Ordering::AcqRel).min(2);
            g.paused[idx].notify_one();
            g.release[idx].notified().await;
            let label = if idx == 2 {
                "reader attempt 3 leased"
            } else {
                "reader speculative attempt"
            };
            Ok(outcome_text(&model, label))
        }
    }))
}

#[tokio::test]
async fn validation_conflict_rebases_and_escalates_to_exclusive_lease_at_max_retries() -> TestResult
{
    let gates = Arc::new(RebaseTestGates::new());
    let mut cfg = KernelConfig::default();
    cfg.foreground_concurrency.max_rebase_retries = 2;
    let h = ConcurrentHarness::new(cfg, build_rebase_oracle(Arc::clone(&gates)));
    register_doc_group(&h)?;

    let (session, mut rx) = h.connect("cli:doc", "tok-d")?;
    let runner = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { runner.run().await });

    // Attempt 1 collides with writer-1 (v=1) -> rebase retry 1.
    h.send(&session, "r", "reader task", Priority::High).await?;
    gates.paused[0].notified().await;
    h.send(&session, "w1", "writer-1", Priority::High).await?;
    h.wait_for_version(1).await?;
    gates.release[0].notify_one();

    // Retry 1 collides with writer-2 (v=2) -> escalates to exclusive lease L at retry 2.
    gates.paused[1].notified().await;
    h.send(&session, "w2", "writer-2", Priority::High).await?;
    h.wait_for_version(2).await?;
    gates.release[1].notify_one();

    // Retry 2 holds lease L -> bystander-4 MUST wait until T1 commits v=3.
    gates.paused[2].notified().await;
    h.send(&session, "b4", "bystander-4", Priority::High)
        .await?;
    h.wait_for_inbox_empty_and_settle().await?;
    assert_eq!(gates.bystander_started.load(Ordering::Acquire), 0);
    gates.release[2].notify_one();

    h.wait_for_version(4).await?;
    h.kernel.shutdown();
    run_task.await??;

    assert_eq!(gates.tier2_val_calls.load(Ordering::Acquire), 0);
    let commits = h.events.list_foreground_commits_since(0).await?;
    assert_eq!(commits.len(), 4);
    assert!(
        commits[2]
            .footprint
            .summary
            .contains("reader attempt 3 leased")
    );
    assert!(commits[3].footprint.summary.contains("bystander-4 ran"));

    let rebased_frames: Vec<(u64, u32)> = drain_channel(&mut rx)
        .into_iter()
        .filter_map(|f| match f {
            DataServerFrame::Stream {
                frame:
                    StreamFrame::TrajectoryRebased {
                        base_version,
                        retry,
                    },
                ..
            } => Some((base_version, retry)),
            _ => None,
        })
        .collect();
    assert_eq!(rebased_frames, vec![(1, 1), (2, 2)]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn early_semantic_barrier_acquires_lease_flushes_staged_fifo_before_immediate() -> TestResult
{
    let exec_log = Arc::new(Mutex::new(Vec::new()));
    let exec_log_check = Arc::clone(&exec_log);

    let oracle = Arc::new(CallbackOracle::new(move |model, _is_gen, ctx, _cancel| {
        let log = Arc::clone(&exec_log_check);
        async move {
            if !has_tool_result(&ctx, "s1") {
                return Ok(outcome_ok(
                    &model,
                    call_turn("s1", "ops__step1", json!({"target": "a"})),
                ));
            }
            if !has_tool_result(&ctx, "s2") {
                assert!(
                    log.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_empty(),
                    "step1 must remain buffered until Early Semantic Barrier"
                );
                return Ok(outcome_ok(
                    &model,
                    call_turn("s2", "ops__step2", json!({"target": "b"})),
                ));
            }
            Ok(outcome_text(&model, "both steps completed in order"))
        }
    }));

    let h = ConcurrentHarness::new(KernelConfig::default(), oracle);
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ops".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(CountingCapability {
                spec: make_spec(
                    "step1",
                    CapabilityEffect::deferrable(vec![], vec!["ops:{target}".to_owned()]),
                ),
                calls: Arc::new(AtomicUsize::new(0)),
                log: Some(Arc::clone(&exec_log)),
                tag: "step1".to_owned(),
                fail_with: None,
            }),
            Arc::new(CountingCapability {
                spec: make_spec(
                    "step2",
                    CapabilityEffect::immediate(vec![], vec!["ops:{target}".to_owned()]),
                ),
                calls: Arc::new(AtomicUsize::new(0)),
                log: Some(Arc::clone(&exec_log)),
                tag: "step2".to_owned(),
                fail_with: None,
            }),
        ],
    )?;

    let (session, _rx) = h.connect("cli:ops", "tok-o")?;
    h.send(&session, "o1", "run staged then immediate", Priority::High)
        .await?;
    h.kernel.step().await?;

    let order = exec_log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(order, vec!["step1".to_owned(), "step2".to_owned()]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_external_flush_failure_runs_leased_recovery_without_replaying_succeeded_action()
-> TestResult {
    let ok_calls = Arc::new(AtomicUsize::new(0));
    let fail_calls = Arc::new(AtomicUsize::new(0));
    let seen_report = Arc::new(Mutex::new(None::<String>));
    let seen_report_c = Arc::clone(&seen_report);

    let oracle = Arc::new(CallbackOracle::new(move |model, _is_gen, ctx, _cancel| {
        let seen_report = Arc::clone(&seen_report_c);
        async move {
            if context_contains(&ctx, "<action_flush_report>") {
                let report = ctx.items.iter().find_map(|i| match i {
                    EventKind::User { parts } => {
                        let text = concat_parts_text(parts);
                        text.contains("<action_flush_report>").then_some(text)
                    }
                    _ => None,
                });
                *seen_report
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = report;
                return Ok(outcome_text(
                    &model,
                    "Action 1 already succeeded; action 2 failed with gateway down.",
                ));
            }
            if !has_tool_result(&ctx, "act_ok") {
                return Ok(outcome_ok(
                    &model,
                    AssistantTurn {
                        parts: Vec::new(),
                        reasoning: Vec::new(),
                        calls: vec![
                            CapabilityCall::new("act_ok", "extops__ok", json!({"target": "a"})),
                            CapabilityCall::new("act_fail", "extops__fail", json!({"target": "b"})),
                        ],
                    },
                ));
            }
            Ok(outcome_text(&model, "Both actions queued."))
        }
    }));

    let h = ConcurrentHarness::new(KernelConfig::default(), oracle);
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "extops".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(CountingCapability {
                spec: make_spec(
                    "ok",
                    CapabilityEffect::deferrable(vec![], vec!["res:{target}".to_owned()]),
                ),
                calls: Arc::clone(&ok_calls),
                log: None,
                tag: "ok".to_owned(),
                fail_with: None,
            }),
            Arc::new(CountingCapability {
                spec: make_spec(
                    "fail",
                    CapabilityEffect::deferrable(vec![], vec!["res:{target}".to_owned()]),
                ),
                calls: Arc::clone(&fail_calls),
                log: None,
                tag: "fail".to_owned(),
                fail_with: Some(("upstream_timeout", "gateway down")),
            }),
        ],
    )?;

    let (session, _rx) = h.connect("cli:rec", "tok-r")?;
    h.send(&session, "rec-1", "do two external actions", Priority::High)
        .await?;
    h.kernel.step().await?;

    assert_eq!(ok_calls.load(Ordering::Acquire), 1);
    assert_eq!(fail_calls.load(Ordering::Acquire), 1);

    let report = seen_report
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or("missing <action_flush_report>")?;
    assert!(report.contains("extops__ok (call_id=act_ok): SUCCEEDED"));
    assert!(report.contains("extops__fail (call_id=act_fail): FAILED"));
    assert!(!report.contains("StagedActionBuffer") && !report.contains("LeaseGuard"));

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    assert!(fg_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, is_error: false, .. } if call_id == "act_ok"
    )));
    assert!(fg_events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "act_fail"
    )));
    Ok(())
}

struct CancelTestGates {
    alpha_started: Notify,
    primary_beta_started: Notify,
    primary_beta_release: Notify,
    sibling_beta_started: Notify,
    sibling_beta_release: Notify,
}

impl CancelTestGates {
    fn new() -> Self {
        Self {
            alpha_started: Notify::new(),
            primary_beta_started: Notify::new(),
            primary_beta_release: Notify::new(),
            sibling_beta_started: Notify::new(),
            sibling_beta_release: Notify::new(),
        }
    }
}

fn build_cancel_oracle(gates: Arc<CancelTestGates>) -> Arc<dyn Oracle> {
    Arc::new(CallbackOracle::new(move |model, is_gen, ctx, cancel| {
        let g = Arc::clone(&gates);
        async move {
            if is_gen {
                return Ok(arbiter_commute(&model));
            }
            if latest_user_contains(&ctx, "alpha-job") {
                g.alpha_started.notify_one();
                cancel.cancelled().await;
                return Ok(InferOutcome {
                    turn: AssistantTurn {
                        parts: vec![Part::text("alpha partial")],
                        reasoning: Vec::new(),
                        calls: Vec::new(),
                    },
                    usage: sample_usage(&model, 50, 5),
                    finish_reason: FinishReason::Cancelled,
                });
            }
            if latest_user_contains(&ctx, "beta-job-1") {
                g.primary_beta_started.notify_one();
                if cancel
                    .run_until_cancelled(g.primary_beta_release.notified())
                    .await
                    .is_none()
                {
                    return Err(kernel::KernelError::Cancelled);
                }
                return Ok(outcome_text(&model, "beta-1 survived"));
            }
            if latest_user_contains(&ctx, "beta-job-2") {
                g.sibling_beta_started.notify_one();
                if cancel
                    .run_until_cancelled(g.sibling_beta_release.notified())
                    .await
                    .is_none()
                {
                    return Err(kernel::KernelError::Cancelled);
                }
                return Ok(outcome_text(&model, "beta-2 survived"));
            }
            Ok(outcome_text(&model, "done"))
        }
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn targeted_cancel_isolates_source_and_turn_id() -> TestResult {
    let gates = Arc::new(CancelTestGates::new());
    let h = ConcurrentHarness::new(
        KernelConfig::default(),
        build_cancel_oracle(Arc::clone(&gates)),
    );
    let (alpha_session, _alpha_rx) = h.connect("cli:alpha", "tok-alpha")?;
    let (beta_session, mut beta_rx) = h.connect("cli:beta", "tok-beta")?;

    let runner = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { runner.run().await });

    h.send(&alpha_session, "a1", "alpha-job", Priority::High)
        .await?;
    gates.alpha_started.notified().await;
    h.send(&beta_session, "b1", "beta-job-1", Priority::High)
        .await?;
    gates.primary_beta_started.notified().await;

    // Source-targeted `DataClientFrame::Cancel` aborts ONLY `cli:alpha`.
    h.kernel
        .gateway()
        .handle_data_frame(&alpha_session, DataClientFrame::Cancel)
        .await?;
    gates.primary_beta_release.notify_one();
    h.wait_for_version(2).await?;

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    assert!(fg_events.iter().any(|e| {
        !e.interrupted
            && matches!(&e.kind, EventKind::Assistant(t) if concat_parts_text(&t.parts).contains("beta-1 survived"))
    }));

    // Targeted `timeline.cancel { turn_id }` aborts one exact turn while sibling survives.
    let _ = drain_channel(&mut beta_rx);
    h.send(&beta_session, "b2a", "beta-job-1", Priority::High)
        .await?;
    gates.primary_beta_started.notified().await;
    h.send(&beta_session, "b2b", "beta-job-2", Priority::High)
        .await?;
    gates.sibling_beta_started.notified().await;

    let bound_turns: Vec<u64> = drain_channel(&mut beta_rx)
        .into_iter()
        .filter_map(|f| match f {
            DataServerFrame::Stream {
                turn_id,
                frame: StreamFrame::TrajectoryBound { .. },
            } => Some(turn_id),
            _ => None,
        })
        .collect();
    assert_eq!(bound_turns.len(), 2);
    let resp = h
        .kernel
        .gateway()
        .handle_control(
            "tok-beta",
            ControlRequest {
                op: "timeline.cancel".to_owned(),
                payload: json!({ "turn_id": bound_turns[0] }),
                parent_call_id: None,
                parent_signal_id: None,
            },
            &CancelToken::new(),
        )
        .await;
    assert!(
        resp.ok,
        "targeted timeline.cancel failed: {:?}",
        resp.payload
    );
    gates.sibling_beta_release.notify_one();
    h.wait_for_version(4).await?;

    let final_events = h.events.list_since(Timeline::Foreground, 0, 32).await?;
    assert!(final_events.iter().any(|e| {
        !e.interrupted
            && matches!(&e.kind, EventKind::Assistant(t) if concat_parts_text(&t.parts).contains("beta-2 survived"))
    }));

    h.kernel.shutdown();
    run_task.await??;
    Ok(())
}

struct CapPriorityGates {
    slot_started: [Notify; 2],
    slot_release: [Notify; 2],
    low_checks: AtomicUsize,
    low_seen: Notify,
    high_checks: AtomicUsize,
    high_seen: Notify,
    admitted_order: Mutex<Vec<String>>,
}

impl CapPriorityGates {
    fn new() -> Self {
        Self {
            slot_started: [Notify::new(), Notify::new()],
            slot_release: [Notify::new(), Notify::new()],
            low_checks: AtomicUsize::new(0),
            low_seen: Notify::new(),
            high_checks: AtomicUsize::new(0),
            high_seen: Notify::new(),
            admitted_order: Mutex::new(Vec::new()),
        }
    }
}

#[tokio::test]
async fn concurrency_cap_admits_high_priority_ahead_of_low() -> TestResult {
    let gates = Arc::new(CapPriorityGates::new());
    let g_oracle = Arc::clone(&gates);

    let oracle = Arc::new(CallbackOracle::new(move |model, is_gen, ctx, _cancel| {
        let g = Arc::clone(&g_oracle);
        async move {
            if is_gen {
                let prompt = join_user_items(&ctx);
                if prompt.contains("low-cron") {
                    g.low_checks.fetch_add(1, Ordering::AcqRel);
                    g.low_seen.notify_one();
                } else if prompt.contains("high-human") {
                    g.high_checks.fetch_add(1, Ordering::AcqRel);
                    g.high_seen.notify_one();
                }
                return Ok(arbiter_commute(&model));
            }
            if latest_user_contains(&ctx, "slot-1") {
                g.slot_started[0].notify_one();
                g.slot_release[0].notified().await;
                return Ok(outcome_text(&model, "slot-1 done"));
            }
            if latest_user_contains(&ctx, "slot-2") {
                g.slot_started[1].notify_one();
                g.slot_release[1].notified().await;
                return Ok(outcome_text(&model, "slot-2 done"));
            }
            if latest_user_contains(&ctx, "high-human") {
                g.admitted_order
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push("high".to_owned());
                return Ok(outcome_text(&model, "high-human done"));
            }
            if latest_user_contains(&ctx, "low-cron") {
                g.admitted_order
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push("low".to_owned());
                return Ok(outcome_text(&model, "low-cron done"));
            }
            Ok(outcome_text(&model, "other"))
        }
    }));

    let mut cfg = KernelConfig::default();
    cfg.foreground_concurrency.max_concurrent_trajectories = 2;
    let h = ConcurrentHarness::new(cfg, oracle);
    let (session, _rx) = h.connect("cli:prio", "tok-p")?;
    let runner = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { runner.run().await });

    h.send(&session, "p1", "slot-1", Priority::Normal).await?;
    gates.slot_started[0].notified().await;
    h.send(&session, "p2", "slot-2", Priority::Normal).await?;
    gates.slot_started[1].notified().await;

    h.send(&session, "p3", "low-cron", Priority::Low).await?;
    wait_for_count(&gates.low_checks, &gates.low_seen, 2).await?;
    h.send(&session, "p4", "high-human", Priority::High).await?;
    wait_for_count(&gates.high_checks, &gates.high_seen, 2).await?;
    h.wait_for_inbox_empty_and_settle().await?;
    assert!(
        gates
            .admitted_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );

    gates.slot_release[0].notify_one();
    h.wait_for_version(2).await?;
    gates.slot_release[1].notify_one();
    h.wait_for_version(4).await?;

    h.kernel.shutdown();
    run_task.await??;

    let order = gates
        .admitted_order
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(order, vec!["high".to_owned(), "low".to_owned()]);
    Ok(())
}

struct HoldCapability {
    spec: CapabilitySpec,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl HoldCapability {
    fn new(entered: Arc<Notify>, release: Arc<Notify>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: "hold".to_owned(),
                description: "Hold exclusive lease until released".to_owned(),
                params_schema: json!({ "type": "object", "additionalProperties": false }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::immediate(Vec::new(), vec!["hold:lock".to_owned()]),
                surface: proto::InvocationSurface::Direct,
            },
            entered,
            release,
        }
    }
}

#[async_trait]
impl Capability for HoldCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(CapabilityOutput::text("held"))
    }
}

struct RebaseCoalesceGates {
    reader_paused: Notify,
    reader_release: Notify,
    holder_infer_paused: Notify,
    holder_infer_release: Notify,
    val_paused: Notify,
    val_release: Notify,
    coalesced_checked: Notify,
    reader_attempt: AtomicUsize,
}

impl RebaseCoalesceGates {
    fn new() -> Self {
        Self {
            reader_paused: Notify::new(),
            reader_release: Notify::new(),
            holder_infer_paused: Notify::new(),
            holder_infer_release: Notify::new(),
            val_paused: Notify::new(),
            val_release: Notify::new(),
            coalesced_checked: Notify::new(),
            reader_attempt: AtomicUsize::new(0),
        }
    }
}

fn build_rebase_coalesce_oracle(gates: Arc<RebaseCoalesceGates>) -> Arc<dyn Oracle> {
    Arc::new(CallbackOracle::new(move |model, _is_gen, ctx, _cancel| {
        let g = Arc::clone(&gates);
        async move {
            if model == "arbiter" {
                let prompt = join_user_items(&ctx);
                if prompt.contains("recently_completed_updates") {
                    if prompt.contains("reader first draft") {
                        g.val_paused.notify_one();
                        g.val_release.notified().await;
                        return Ok(outcome_text(
                            &model,
                            r#"{"conflict_probability": 0.95, "reason": "stale vs writer-first"}"#,
                        ));
                    }
                    return Ok(arbiter_commute(&model));
                }
                if prompt.contains("rebase-followup") {
                    g.coalesced_checked.notify_one();
                    return Ok(outcome_text(
                        &model,
                        r#"{"conflict_probability": 0.95, "revoked_call_ids": [], "reason": "followup"}"#,
                    ));
                }
                return Ok(arbiter_commute(&model));
            }
            if latest_user_contains(&ctx, "writer-first") {
                return Ok(outcome_text(&model, "writer-first done"));
            }
            if latest_user_contains(&ctx, "lease-holder") {
                if !has_tool_result(&ctx, "h1") {
                    g.holder_infer_paused.notify_one();
                    g.holder_infer_release.notified().await;
                    return Ok(outcome_ok(&model, call_turn("h1", "gate__hold", json!({}))));
                }
                return Ok(outcome_text(&model, "holder committed"));
            }
            if g.reader_attempt.fetch_add(1, Ordering::AcqRel) == 0 {
                g.reader_paused.notify_one();
                g.reader_release.notified().await;
                return Ok(outcome_text(&model, "reader first draft"));
            }
            Ok(outcome_text(&model, "reader rebased with followup"))
        }
    }))
}

#[tokio::test]
async fn rebase_window_coalesced_arrival_emits_trajectory_bound_alongside_rebased() -> TestResult {
    let gates = Arc::new(RebaseCoalesceGates::new());
    let hold_entered = Arc::new(Notify::new());
    let hold_release = Arc::new(Notify::new());

    let h = ConcurrentHarness::new(
        KernelConfig::default(),
        build_rebase_coalesce_oracle(Arc::clone(&gates)),
    );
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "gate".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(HoldCapability::new(
            Arc::clone(&hold_entered),
            Arc::clone(&hold_release),
        ))],
    )?;

    let (session, mut rx) = h.connect("cli:rebase", "tok-r")?;
    let runner = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { runner.run().await });

    // Start `reader` and `lease-holder` concurrently at v=0 before any lease is held.
    h.send(&session, "r1", "reader-orig", Priority::High)
        .await?;
    gates.reader_paused.notified().await;
    h.send(&session, "h1", "lease-holder", Priority::High)
        .await?;
    gates.holder_infer_paused.notified().await;

    // Commit `writer-first` to advance history to v=1 so `reader` hits Tier-2 validation.
    h.send(&session, "w1", "writer-first", Priority::High)
        .await?;
    h.wait_for_version(1).await?;

    // Let `reader` enter Tier-2 validation holding lease `L`, then queue `holder` onto `L`.
    gates.reader_release.notify_one();
    gates.val_paused.notified().await;
    gates.holder_infer_release.notify_one();
    let mut frames = Vec::new();
    wait_for_capability_call(&mut rx, "h1", &mut frames).await?;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    // Fail `reader` validation -> `reader` drops lease `L` and blocks for retry 1 while `holder` takes `L`.
    gates.val_release.notify_one();
    hold_entered.notified().await;

    // Coalesce `rebase-followup` into unleased `reader` while it waits before `prepare_attempt(retry=1)`.
    h.send(&session, "f2", "rebase-followup", Priority::High)
        .await?;
    gates.coalesced_checked.notified().await;
    h.wait_for_inbox_empty_and_settle().await?;

    // Release `holder` -> commits v=2 -> `reader` rebases onto v=2 and commits v=3 with `followup`.
    hold_release.notify_one();
    h.wait_for_version(3).await?;

    h.kernel.shutdown();
    run_task.await??;

    frames.extend(drain_channel(&mut rx));
    assert_rebased_with_bound_followup(frames)
}

fn assert_rebased_with_bound_followup(frames: Vec<DataServerFrame>) -> TestResult {
    let ack_for = |key: &str| {
        frames.iter().find_map(|f| match f {
            DataServerFrame::Ack {
                idempotency_key,
                event_id,
            } if idempotency_key == key => Some(*event_id),
            _ => None,
        })
    };
    let reader_ack = ack_for("r1").ok_or("missing Ack for r1")?;
    let followup_ack = ack_for("f2").ok_or("missing Ack for f2")?;

    let mut reader_turn_id: Option<u64> = None;
    let mut saw_rebased = false;
    let mut followup_bound_turn: Option<u64> = None;
    for frame in frames {
        if let DataServerFrame::Stream { turn_id, frame } = frame {
            match frame {
                StreamFrame::TrajectoryBound { triggers, .. } => {
                    if triggers
                        .iter()
                        .any(|t| t.channel_event_id == Some(reader_ack))
                    {
                        reader_turn_id = Some(turn_id);
                    }
                    if triggers
                        .iter()
                        .any(|t| t.channel_event_id == Some(followup_ack))
                    {
                        followup_bound_turn = Some(turn_id);
                    }
                }
                StreamFrame::TrajectoryRebased { retry, .. } if Some(turn_id) == reader_turn_id => {
                    assert_eq!(retry, 1);
                    saw_rebased = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_rebased, "reader must emit TrajectoryRebased on retry 1");
    assert_eq!(
        followup_bound_turn, reader_turn_id,
        "coalesced arrival absorbed during rebase window must emit TrajectoryBound on the rebased turn"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_channel_independent_sends_commute_via_tier2_without_rebase() -> TestResult {
    let slow_started = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let tier2_val_calls = Arc::new(AtomicUsize::new(0));

    let ss = Arc::clone(&slow_started);
    let sr = Arc::clone(&slow_release);
    let tv = Arc::clone(&tier2_val_calls);

    let oracle = Arc::new(CallbackOracle::new(move |model, _is_gen, ctx, _cancel| {
        let ss = Arc::clone(&ss);
        let sr = Arc::clone(&sr);
        let tv = Arc::clone(&tv);
        async move {
            if model == "arbiter" {
                if join_user_items(&ctx).contains("recently_completed_updates") {
                    tv.fetch_add(1, Ordering::AcqRel);
                }
                return Ok(arbiter_commute(&model));
            }
            if latest_user_contains(&ctx, "fast-bots") {
                if !has_tool_result(&ctx, "c_fast") {
                    return Ok(outcome_ok(
                        &model,
                        call_turn(
                            "c_fast",
                            "send",
                            json!({
                                "target": "cli:same",
                                "text": "no running bots",
                            }),
                        ),
                    ));
                }
                return Ok(outcome_text(&model, "replied fast-bots"));
            }
            if !has_tool_result(&ctx, "c_slow") {
                ss.notify_one();
                sr.notified().await;
                return Ok(outcome_ok(
                    &model,
                    call_turn(
                        "c_slow",
                        "send",
                        json!({
                            "target": "cli:same",
                            "text": "quicksort explanation",
                        }),
                    ),
                ));
            }
            Ok(outcome_text(&model, "replied slow-quicksort"))
        }
    }));

    let h = ConcurrentHarness::new(KernelConfig::default(), oracle);
    let (session, mut rx) = h.connect("cli:same", "tok-same")?;
    let runner = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { runner.run().await });

    h.send(&session, "s1", "slow-quicksort", Priority::High)
        .await?;
    slow_started.notified().await;

    // Fast independent request on the EXACT SAME channel commits v=1 first.
    h.send(&session, "f1", "fast-bots", Priority::High).await?;
    h.wait_for_version(1).await?;

    // Release slow request -> must pass Tier-2 `D_val` and commit v=2 with ZERO rebases!
    slow_release.notify_one();
    h.wait_for_version(2).await?;

    h.kernel.shutdown();
    run_task.await??;

    assert_eq!(
        tier2_val_calls.load(Ordering::Acquire),
        1,
        "same-channel concurrent send must route through Tier-2 validation rather than Tier-1 false conflict"
    );

    let frames = drain_channel(&mut rx);
    let mut rebased_count = 0usize;
    let mut assistant_replies = Vec::new();
    for frame in frames {
        match frame {
            DataServerFrame::Stream {
                frame: StreamFrame::TrajectoryRebased { .. },
                ..
            } => rebased_count += 1,
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = event.kind {
                    assistant_replies.push(concat_parts_text(&turn.parts));
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        rebased_count, 0,
        "unrelated same-channel send must not rebase"
    );
    assert_eq!(
        assistant_replies,
        vec![
            "no running bots".to_owned(),
            "quicksort explanation".to_owned(),
        ]
    );
    Ok(())
}
