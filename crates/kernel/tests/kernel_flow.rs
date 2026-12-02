// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end concurrency, preemption, lease safety, offloading, and recovery tests for `kernel`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::engine::{DataSession, InterruptKind, Priority, TokenPolicy};
use kernel::oracle::{
    Context, GenerateRequest, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle,
};
use kernel::store::{AppendOutcome, BlobStore, EventStore, NewEvent, StateStore, Timeline};
use kernel::telemetry::{MetricsPoint, Telemetry, TelemetryEntry, Usage, UsageSummary};
use kernel::worker::{
    Capability, InvokeContext, Job, JobKind, JobOutcome, WorkerConfig, WorkerPool,
};
use kernel::{CancelToken, Kernel, KernelConfig, KernelError};
use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, Event, EventKind, Part, ReasoningBlock, Source};
use proto::wire::{
    CapabilityInbound, CapabilityOutbound, ClientFrame, ControlRequest, ServerFrame, StreamFrame,
};
use proto::{BlobId, Bytes, JobId, SourceId, Value};
use serde_json::json;
use tokio::sync::{Notify, mpsc};

type TestResult = Result<(), Box<dyn Error>>;

// ---------------------------------------------------------------------------
// Deterministic In-Memory Reference Stores (with strict Pin-Before-Append Audit)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BlobState {
    blobs: HashMap<String, BlobData>,
    pinned: HashSet<String>,
}

#[derive(Default)]
struct TestBlobStore {
    state: Mutex<BlobState>,
}

impl TestBlobStore {
    fn is_pinned(&self, id: &BlobId) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pinned
            .contains(id.as_str())
    }

    fn all_ids(&self) -> Vec<BlobId> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ids: Vec<BlobId> = state
            .blobs
            .keys()
            .filter_map(|k| BlobId::new(k.clone()).ok())
            .collect();
        ids.sort();
        ids
    }
}

#[async_trait]
impl BlobStore for TestBlobStore {
    async fn put(&self, data: BlobData) -> kernel::Result<BlobId> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in &data.bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let id_str = format!("fnv64:{hash:016x}:{}", data.bytes.len());
        let id = BlobId::new(id_str.clone())?;
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .blobs
            .insert(id_str, data);
        Ok(id)
    }

    async fn get(&self, id: &str) -> kernel::Result<BlobData> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .blobs
            .get(id)
            .cloned()
            .ok_or_else(|| match BlobId::new(id) {
                Ok(bid) => KernelError::BlobNotFound(bid),
                Err(err) => KernelError::InvalidId(err),
            })
    }

    async fn pin(&self, ids: &[BlobId]) -> kernel::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for id in ids {
            if !state.blobs.contains_key(id.as_str()) {
                return Err(KernelError::BlobNotFound(id.clone()));
            }
        }
        for id in ids {
            state.pinned.insert(id.as_str().to_owned());
        }
        Ok(())
    }
}

fn referenced_blob_ids(kind: &EventKind) -> BTreeSet<BlobId> {
    let parts = match kind {
        EventKind::User { parts } | EventKind::CapabilityResult { parts, .. } => parts.as_slice(),
        EventKind::Assistant(turn) => turn.parts.as_slice(),
    };
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Blob { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

#[derive(Default)]
struct EventTapeState {
    events: Vec<Event>,
    idempotency: HashMap<(String, String), Event>,
}

struct TestEventStore {
    blobs: Arc<TestBlobStore>,
    state: Mutex<EventTapeState>,
    next_id: AtomicU64,
}

impl TestEventStore {
    fn new(blobs: Arc<TestBlobStore>) -> Self {
        Self {
            blobs,
            state: Mutex::new(EventTapeState::default()),
            next_id: AtomicU64::new(1),
        }
    }

    fn matches_timeline(ev: &Event, timeline: Timeline<'_>) -> bool {
        match timeline {
            Timeline::Main { source_id: None } => ev.job_id.is_none(),
            Timeline::Main {
                source_id: Some(sid),
            } => ev.job_id.is_none() && ev.source.as_ref().map(|s| s.id.as_str()) == Some(sid),
            Timeline::Job(jid) => ev.job_id.as_ref().map(JobId::as_str) == Some(jid),
        }
    }
}

#[async_trait]
impl EventStore for TestEventStore {
    async fn append(&self, draft: NewEvent) -> kernel::Result<AppendOutcome> {
        if draft.job_id.is_none() {
            for blob_id in referenced_blob_ids(&draft.kind) {
                if !self.blobs.is_pinned(&blob_id) {
                    return Err(KernelError::Store(format!(
                        "pin-before-append violated for '{blob_id}'"
                    )));
                }
            }
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let (Some(src), Some(idem_key)) = (&draft.source, &draft.idempotency_key) {
            let dedup_key = (src.id.as_str().to_owned(), idem_key.clone());
            if let Some(existing) = state.idempotency.get(&dedup_key) {
                return Ok(AppendOutcome::Duplicate(existing.clone()));
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let created = Event {
                id,
                job_id: draft.job_id,
                source: draft.source,
                kind: draft.kind,
                interrupted: draft.interrupted,
                created_at: i64::try_from(id).unwrap_or(0) * 1000,
            };
            state.idempotency.insert(dedup_key, created.clone());
            state.events.push(created.clone());
            return Ok(AppendOutcome::Created(created));
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let created = Event {
            id,
            job_id: draft.job_id,
            source: draft.source,
            kind: draft.kind,
            interrupted: draft.interrupted,
            created_at: i64::try_from(id).unwrap_or(0) * 1000,
        };
        state.events.push(created.clone());
        Ok(AppendOutcome::Created(created))
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(state
            .events
            .iter()
            .filter(|ev| ev.id > since_id && Self::matches_timeline(ev, timeline))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn tail(&self, timeline: Timeline<'_>, limit: usize) -> kernel::Result<Vec<Event>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matched: Vec<Event> = state
            .events
            .iter()
            .filter(|ev| Self::matches_timeline(ev, timeline))
            .cloned()
            .collect();
        let start = matched.len().saturating_sub(limit);
        Ok(matched[start..].to_vec())
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(state
            .events
            .iter()
            .filter(|ev| {
                ev.id >= start_id && ev.id <= end_id && Self::matches_timeline(ev, timeline)
            })
            .take(limit)
            .cloned()
            .collect())
    }
}

#[derive(Default)]
struct TestStateStore {
    kv: Mutex<BTreeMap<String, Value>>,
}

#[async_trait]
impl StateStore for TestStateStore {
    async fn get(&self, key: &str) -> kernel::Result<Option<Value>> {
        Ok(self
            .kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    async fn set(&self, key: &str, value: Value) -> kernel::Result<()> {
        self.kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), value);
        Ok(())
    }

    async fn delete(&self, key: &str) -> kernel::Result<()> {
        self.kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        Ok(())
    }

    async fn scan(&self, prefix: &str, limit: usize) -> kernel::Result<Vec<(String, Value)>> {
        let map = self
            .kv
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(map
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }
}

#[derive(Default)]
struct TestTelemetry {
    entries: Mutex<Vec<TelemetryEntry>>,
}

impl TestTelemetry {
    fn snapshot(&self) -> Vec<TelemetryEntry> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Telemetry for TestTelemetry {
    fn record(&self, entry: TelemetryEntry) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(entry);
    }

    async fn query_metrics(
        &self,
        start_ms: i64,
        end_ms: i64,
        limit: usize,
    ) -> kernel::Result<Vec<MetricsPoint>> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(entries
            .iter()
            .filter_map(|e| match e {
                TelemetryEntry::Metrics {
                    snapshot,
                    created_at,
                } if *created_at >= start_ms && *created_at <= end_ms => Some(MetricsPoint {
                    created_at: *created_at,
                    snapshot: snapshot.clone(),
                }),
                _ => None,
            })
            .take(limit)
            .collect())
    }

    async fn summarize_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
    ) -> kernel::Result<UsageSummary> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut summary = UsageSummary::default();
        for entry in entries.iter() {
            if let TelemetryEntry::Usage {
                caller,
                usage,
                created_at,
            } = entry
                && *created_at >= start_ms
                && *created_at <= end_ms
                && caller_prefix.is_none_or(|pfx| caller.starts_with(pfx))
            {
                summary.calls += 1;
                summary.input_tokens += usage.input_tokens;
                summary.cached_read_tokens += usage.cached_read_tokens;
                summary.cached_write_tokens += usage.cached_write_tokens;
                summary.output_tokens += usage.output_tokens;
                summary.reasoning_tokens += usage.reasoning_tokens;
                summary.cost_usd += usage.cost_usd.unwrap_or(0.0);
            }
        }
        Ok(summary)
    }
}

// ---------------------------------------------------------------------------
// Programmable Scripted & Streaming Oracle
// ---------------------------------------------------------------------------

enum ScriptedStep {
    Immediate {
        text_chunks: Vec<String>,
        turn: AssistantTurn,
        output_tokens: u64,
    },
    Dynamic(Box<dyn Fn(&Context) -> AssistantTurn + Send + Sync>),
    WaitUntilPreempted {
        started: Arc<Notify>,
        reasoning_prefix: Option<String>,
        text_prefix: Option<String>,
        uncommitted_calls: Vec<CapabilityCall>,
        output_tokens: u64,
    },
    Gated {
        release: Arc<Notify>,
        turn: AssistantTurn,
    },
}

impl ScriptedStep {
    async fn execute(
        self,
        model: &str,
        context: &Context,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        match self {
            Self::Immediate {
                text_chunks,
                turn,
                output_tokens,
            } => {
                for chunk in &text_chunks {
                    on_delta(InferDelta::Text(chunk));
                }
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, output_tokens),
                    interrupted: false,
                })
            }
            Self::Dynamic(builder) => {
                let turn = builder(context);
                for part in &turn.parts {
                    if let Part::Text { text } = part {
                        on_delta(InferDelta::Text(text));
                    }
                }
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, 32),
                    interrupted: false,
                })
            }
            Self::WaitUntilPreempted {
                started,
                reasoning_prefix,
                text_prefix,
                uncommitted_calls,
                output_tokens,
            } => {
                let mut parts = Vec::new();
                let mut reasoning = Vec::new();
                if let Some(r) = reasoning_prefix {
                    on_delta(InferDelta::Reasoning(&r));
                    reasoning.push(ReasoningBlock {
                        text: Some(r),
                        signature: None,
                    });
                }
                if let Some(t) = text_prefix {
                    on_delta(InferDelta::Text(&t));
                    parts.push(Part::text(t));
                }
                started.notify_waiters();
                cancel.cancelled().await;
                Ok(InferOutcome {
                    turn: AssistantTurn {
                        parts,
                        reasoning,
                        calls: uncommitted_calls,
                    },
                    usage: sample_usage(model, output_tokens),
                    interrupted: true,
                })
            }
            Self::Gated { release, turn } => {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(KernelError::Cancelled),
                    () = release.notified() => {}
                }
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(model, 24),
                    interrupted: false,
                })
            }
        }
    }
}

fn sample_usage(model: &str, output_tokens: u64) -> Usage {
    Usage {
        model: model.to_owned(),
        vendor: "test-vendor".to_owned(),
        input_tokens: 120,
        cached_read_tokens: 60,
        cached_write_tokens: 0,
        output_tokens,
        reasoning_tokens: 10,
        cost_usd: Some(0.002),
        latency_ms: 12,
    }
}

#[derive(Default)]
struct ScriptedOracle {
    queues: Mutex<HashMap<String, VecDeque<ScriptedStep>>>,
}

impl ScriptedOracle {
    fn push_step(&self, model: &str, step: ScriptedStep) {
        self.queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(model.to_owned())
            .or_default()
            .push_back(step);
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec {
            id: name.to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["image/*".to_owned(), "text/*".to_owned()],
            max_context_tokens: 200_000,
        })
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec {
            id: "foreground".to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["image/*".to_owned()],
            max_context_tokens: 200_000,
        }]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let next = self
            .queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(req.model)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| {
                KernelError::Oracle(format!("no scripted step left for '{}'", req.model))
            })?;
        next.execute(req.model, req.context, cancel, on_delta).await
    }
}

struct TestHarness {
    kernel: Arc<Kernel>,
    blobs: Arc<TestBlobStore>,
    events: Arc<TestEventStore>,
    state: Arc<TestStateStore>,
    telemetry: Arc<TestTelemetry>,
    oracle: Arc<ScriptedOracle>,
}

impl TestHarness {
    fn with_config(config: KernelConfig) -> Self {
        let blobs = Arc::new(TestBlobStore::default());
        let events = Arc::new(TestEventStore::new(Arc::clone(&blobs)));
        let state = Arc::new(TestStateStore::default());
        let telemetry = Arc::new(TestTelemetry::default());
        let oracle = Arc::new(ScriptedOracle::default());

        let kernel = Arc::new(Kernel::new(
            config,
            Arc::clone(&events) as Arc<dyn EventStore>,
            Arc::clone(&state) as Arc<dyn StateStore>,
            Arc::clone(&blobs) as Arc<dyn BlobStore>,
            Arc::clone(&oracle) as Arc<dyn Oracle>,
            Arc::clone(&telemetry) as Arc<dyn Telemetry>,
            Vec::new(),
        ));

        Self {
            kernel,
            blobs,
            events,
            state,
            telemetry,
            oracle,
        }
    }
}

struct StaticCapability {
    spec: CapabilitySpec,
    output: String,
}

#[async_trait]
impl Capability for StaticCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        Ok(vec![Part::text(self.output.clone())])
    }
}

fn drain_channel(rx: &mut mpsc::Receiver<ServerFrame>) -> Vec<ServerFrame> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        out.push(frame);
    }
    out
}

fn text_turn(text: &str) -> AssistantTurn {
    AssistantTurn {
        parts: vec![Part::text(text)],
        reasoning: Vec::new(),
        calls: Vec::new(),
    }
}

fn call_turn(call_id: &str, name: &str, args: Value) -> AssistantTurn {
    AssistantTurn {
        parts: Vec::new(),
        reasoning: Vec::new(),
        calls: vec![CapabilityCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            target: None,
            args,
        }],
    }
}

async fn send_text_frame(
    h: &TestHarness,
    session: &DataSession,
    idem: &str,
    text: &str,
) -> kernel::Result<()> {
    h.kernel
        .gateway
        .handle_client_frame(
            session,
            ClientFrame::Send {
                idempotency_key: idem.to_owned(),
                parts: vec![Part::text(text)],
                source: session.source().clone(),
            },
        )
        .await
}

fn seed_utf8_subtask_oracle(h: &TestHarness, subtask_release: &Arc<Notify>) {
    h.oracle.push_step(
        "worker",
        ScriptedStep::Gated {
            release: Arc::clone(subtask_release),
            turn: call_turn("sub_c1", "huge_utf8_dump", json!({ "service": "gw" })),
        },
    );
    let blobs_ref = Arc::clone(&h.blobs);
    h.oracle.push_step(
        "worker",
        ScriptedStep::Dynamic(Box::new(move |ctx| {
            let steered = ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("focus_marker"))))
            });
            let bid = blobs_ref
                .all_ids()
                .first()
                .map_or_else(String::new, |b| b.as_str().to_owned());
            call_turn(
                "sub_c2",
                "read_blob",
                json!({ "id": bid, "offset": 5, "limit": 64, "steered": steered }),
            )
        })),
    );
    h.oracle.push_step(
        "worker",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let slice_ok = ctx.items.iter().any(|item| {
                matches!(item, EventKind::CapabilityResult { call_id, is_error: false, parts }
                    if call_id == "sub_c2" && parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("微内核"))))
            });
            text_turn(&format!("subtask_done slice_ok={slice_ok}"))
        })),
    );
}

// ---------------------------------------------------------------------------
// 1. Fast Inline Dispatch Completes Within Window Without Duplicate Wakeup
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dispatch_fast_capability_returns_inline_without_background_wakeup() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    h.kernel
        .capabilities
        .register_local(Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "fast_ping".to_owned(),
                description: "Fast synchronous check".to_owned(),
                params_schema: json!({"type": "object"}),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            output: "pong_inline_ok".to_owned(),
        }));

    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: Vec::new(),
            turn: call_turn(
                "c_fast",
                "dispatch",
                json!({ "kind": { "type": "capability", "name": "fast_ping", "args": {} } }),
            ),
            output_tokens: 15,
        },
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let saw_inline = ctx.items.iter().any(|item| {
                matches!(item, EventKind::CapabilityResult { parts, is_error: false, .. }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text == "pong_inline_ok")))
            });
            text_turn(&format!("inline_verified={saw_inline}"))
        })),
    );

    send_text_frame(&h, &cli_session, "idem-fast", "run fast check").await?;

    let committed = h.kernel.step().await?;
    assert!(matches!(
        committed,
        Some(ref ev) if !ev.interrupted && ev.kind == EventKind::Assistant(text_turn("inline_verified=true"))
    ));
    assert_eq!(h.kernel.inbox.len(), 0);
    assert_eq!(
        h.events
            .range(Timeline::Main { source_id: None }, 1, 10, 10)
            .await?
            .len(),
        4
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Background SubTask Promotion + Steer + Multibyte UTF-8 Offload + read_blob
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_subtask_absorbs_steer_and_offloads_multibyte_utf8() -> TestResult {
    let mut cfg = KernelConfig {
        inline_dispatch_wait: Duration::from_millis(35),
        ..KernelConfig::default()
    };
    cfg.worker.max_inline_result_bytes = 512;
    let h = TestHarness::with_config(cfg);

    h.kernel
        .capabilities
        .register_local(Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "huge_utf8_dump".to_owned(),
                description: "Emits oversized multibyte UTF-8 text".to_owned(),
                params_schema: json!({"type": "object"}),
                scope: None,
                locks: vec!["log:{service}".to_owned()],
                interrupt_policy: InterruptPolicy::Cancel,
            },
            output: "🚀微内核高并发边界测试🎯".repeat(80),
        }));

    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    let subtask_release = Arc::new(Notify::new());
    seed_utf8_subtask_oracle(&h, &subtask_release);

    for turn in [
        call_turn(
            "c_bg",
            "dispatch",
            json!({ "kind": { "type": "sub_task", "goal": "analyze huge utf8 logs" } }),
        ),
        call_turn(
            "c_steer",
            "steer",
            json!({ "job_id": "job_000001", "instruction": "check focus_marker" }),
        ),
        text_turn("Running in background."),
    ] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn,
                output_tokens: 12,
            },
        );
    }

    send_text_frame(&h, &cli_session, "idem-bg", "analyze logs").await?;
    h.kernel.step().await?;
    assert_eq!(h.kernel.workers.active_jobs().len(), 1);
    subtask_release.notify_waiters();

    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let ok = ctx.items.iter().any(|item| {
                matches!(item, EventKind::User { parts }
                    if parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("subtask_done slice_ok=true"))))
            });
            text_turn(&format!("final_report={ok}"))
        })),
    );

    let followup = h.kernel.step().await?;
    assert!(matches!(
        followup,
        Some(ref ev) if ev.kind == EventKind::Assistant(text_turn("final_report=true"))
    ));

    let stored_blobs = h.blobs.all_ids();
    assert_eq!(stored_blobs.len(), 1);
    assert!(!h.blobs.is_pinned(&stored_blobs[0]));

    let job_events_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-cli",
            ControlRequest {
                op: "job.events".to_owned(),
                payload: json!({ "job_id": "job_000001" }),
            },
        )
        .await?;
    assert_eq!(
        job_events_resp.payload["events"]
            .as_array()
            .map_or(0, Vec::len),
        7
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Urgent Preemption Preserves Partial Usage, Strips Calls & Isolates Channels
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_preemption_records_partial_usage_and_isolates_cross_source_streams() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let feishu_id = SourceId::new("feishu:work")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    let feishu_src = Source::new(feishu_id.clone(), "im");

    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::data_only(cli_id));
    h.kernel
        .gateway
        .set_token("tok-feishu", TokenPolicy::data_only(feishu_id.clone()));

    let (cli_session, _cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;
    let (feishu_session, mut feishu_rx) =
        h.kernel.gateway.connect_data("tok-feishu", feishu_src)?;

    let stream_started = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&stream_started),
            reasoning_prefix: Some("thinking...".to_owned()),
            text_prefix: Some("partial draft".to_owned()),
            uncommitted_calls: vec![CapabilityCall {
                call_id: "uncommitted_1".to_owned(),
                name: "dispatch".to_owned(),
                target: None,
                args: json!({}),
            }],
            output_tokens: 47,
        },
    );

    send_text_frame(&h, &cli_session, "m1", "write essay").await?;

    let kernel_bg = Arc::clone(&h.kernel);
    let step_task = tokio::spawn(async move { kernel_bg.step().await });
    stream_started.notified().await;

    for (idem, msg) in [("m2", "wait!"), ("m3", "1-line summary")] {
        send_text_frame(&h, &cli_session, idem, msg).await?;
    }
    send_text_frame(&h, &feishu_session, "f1", "hello from feishu").await?;

    let Some(partial_ev) = step_task.await?? else {
        return Err("expected partial_event".into());
    };
    assert!(partial_ev.interrupted);
    if let EventKind::Assistant(ref turn) = partial_ev.kind {
        assert_eq!(turn.calls, Vec::<CapabilityCall>::new());
    }

    assert!(matches!(
        h.telemetry.snapshot().as_slice(),
        [TelemetryEntry::Usage { caller, usage, .. }]
            if caller == "foreground" && usage.output_tokens == 47
    ));
    assert_eq!(h.kernel.metrics.snapshot().preempted_turns_total, 1);

    // Coalesced CLI batch runs in Turn 2; Feishu runs in Turn 3.
    for text in ["CLI summary.", "Feishu reply."] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: vec![text.to_owned()],
                turn: text_turn(text),
                output_tokens: 8,
            },
        );
    }
    h.kernel.step().await?;
    h.kernel.step().await?;
    assert_eq!(h.kernel.inbox.len(), 0);

    let leaked = drain_channel(&mut feishu_rx).iter().any(|f| match f {
        ServerFrame::Event { event } => event.source.as_ref().map(|s| &s.id) != Some(&feishu_id),
        ServerFrame::Stream {
            frame: StreamFrame::Text { text },
            ..
        } => text.contains("CLI") || text.contains("partial"),
        _ => false,
    });
    assert!(!leaked);
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. Empty-Prefix Cancel Closes Stream Cleanly & Scoped Sync Paginates Correctly
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_prefix_cancel_skips_noise_event_and_sync_paginates_by_source() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::data_only(cli_id.clone()));
    let (cli_session, mut cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;

    let started = Arc::new(Notify::new());
    h.oracle.push_step(
        "foreground",
        ScriptedStep::WaitUntilPreempted {
            started: Arc::clone(&started),
            reasoning_prefix: None,
            text_prefix: None,
            uncommitted_calls: Vec::new(),
            output_tokens: 3,
        },
    );
    send_text_frame(&h, &cli_session, "m_cancel", "abort before first token").await?;

    let kernel_bg = Arc::clone(&h.kernel);
    let cancel_step = tokio::spawn(async move { kernel_bg.step().await });
    started.notified().await;
    h.kernel
        .gateway
        .handle_client_frame(&cli_session, ClientFrame::Cancel)
        .await?;

    assert_eq!(cancel_step.await??, None);
    let frames = drain_channel(&mut cli_rx);
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::End { event_id: None },
            ..
        }
    )));

    // Only the 1 User event was persisted on `Timeline::Main` (zero empty Assistant noise!).
    h.kernel
        .gateway
        .handle_client_frame(
            &cli_session,
            ClientFrame::Sync {
                since_id: 0,
                limit: 10,
            },
        )
        .await?;
    let sync_frames = drain_channel(&mut cli_rx);
    assert!(matches!(
        sync_frames.as_slice(),
        [ServerFrame::Sync { events, has_more: false }]
            if events.len() == 1 && events[0].source.as_ref().map(|s| &s.id) == Some(&cli_id)
    ));
    Ok(())
}

// ---------------------------------------------------------------------------
// 5. Remote Capability Policies (`Detach` & `Atomic`) and Idempotent Results
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_capability_detach_and_atomic_policies_behave_deterministically() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let node_id = SourceId::new("node:macbook")?;
    let spoof_id = SourceId::new("node:spoofed")?;
    let node_src = Source::new(node_id.clone(), "node");
    h.kernel
        .gateway
        .set_token("tok-node", TokenPolicy::capability_only(node_id.clone()));

    let specs = vec![
        CapabilitySpec {
            name: "launch_app".to_owned(),
            description: "Fire and forget".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: Some(spoof_id),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Detach,
        },
        CapabilitySpec {
            name: "commit_tx".to_owned(),
            description: "Atomic commit".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["tx:{id}".to_owned()],
            interrupt_policy: InterruptPolicy::Atomic,
        },
    ];
    let (session, mut rx) = h
        .kernel
        .gateway
        .connect_capability("tok-node", &node_src, specs)?;
    assert!(
        h.kernel
            .capabilities
            .snapshot()
            .iter()
            .all(|s| s.scope.as_ref() == Some(&node_id))
    );

    let launch_cap = h
        .kernel
        .capabilities
        .resolve("launch_app", Some(&node_id), None)?;
    let ctx = InvokeContext {
        job_id: None,
        source: None,
        blobs: Arc::clone(&h.blobs) as Arc<dyn BlobStore>,
        cancel: CancelToken::new(),
    };
    let detach_out = h
        .kernel
        .capabilities
        .invoke_with_leases(launch_cap.as_ref(), json!({}), ctx)
        .await?;
    assert!(matches!(detach_out.as_slice(), [Part::Text { text }] if text.contains("detached")));
    let _ = rx.recv().await;

    let atomic_cap = h
        .kernel
        .capabilities
        .resolve("commit_tx", Some(&node_id), None)?;
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();
    let reg = Arc::clone(&h.kernel.capabilities);
    let blobs = Arc::clone(&h.blobs) as Arc<dyn BlobStore>;
    let atomic_task = tokio::spawn(async move {
        reg.invoke_with_leases(
            atomic_cap.as_ref(),
            json!({"id": "42"}),
            InvokeContext {
                job_id: None,
                source: None,
                blobs,
                cancel,
            },
        )
        .await
    });

    let Some(CapabilityInbound::Invoke { call_id, .. }) = rx.recv().await else {
        return Err("expected Invoke".into());
    };
    cancel_trigger.cancel();
    tokio::task::yield_now().await;
    assert!(!atomic_task.is_finished());

    let first = h.kernel.gateway.handle_capability_outbound(
        &session,
        CapabilityOutbound::InvokeResult {
            call_id: call_id.clone(),
            parts: vec![Part::text("committed_42")],
            is_error: false,
        },
    )?;
    let dup = h.kernel.gateway.handle_capability_outbound(
        &session,
        CapabilityOutbound::InvokeResult {
            call_id,
            parts: vec![Part::text("dup")],
            is_error: false,
        },
    )?;
    assert!(first);
    assert!(!dup);
    assert_eq!(atomic_task.await??, vec![Part::text("committed_42")]);
    Ok(())
}

// ---------------------------------------------------------------------------
// 6. Remote Node Rapid Reconnect Epoch Safety & Scoped Lease Release
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_node_epoch_reconnect_releases_leases_without_stale_teardown_race() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let node_id = SourceId::new("node:macbook")?;
    let node_src = Source::new(node_id.clone(), "node");
    h.kernel
        .gateway
        .set_token("tok-node", TokenPolicy::capability_only(node_id.clone()));

    let (session_v1, mut rx_v1) = h.kernel.gateway.connect_capability(
        "tok-node",
        &node_src,
        vec![CapabilitySpec {
            name: "screen_capture".to_owned(),
            description: "v1".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["display".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    )?;

    let cap_v1 = h
        .kernel
        .capabilities
        .resolve("screen_capture", Some(&node_id), None)?;
    let reg = Arc::clone(&h.kernel.capabilities);
    let blobs = Arc::clone(&h.blobs) as Arc<dyn BlobStore>;
    let inflight = tokio::spawn(async move {
        reg.invoke_with_leases(
            cap_v1.as_ref(),
            json!({}),
            InvokeContext {
                job_id: None,
                source: None,
                blobs,
                cancel: CancelToken::new(),
            },
        )
        .await
    });

    let _ = rx_v1.recv().await;
    assert_eq!(h.kernel.capabilities.active_lease_count(), 1);

    let (_session_v2, _rx_v2) = h.kernel.gateway.connect_capability(
        "tok-node",
        &node_src,
        vec![CapabilitySpec {
            name: "screen_capture_v2".to_owned(),
            description: "v2".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["display".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    )?;

    assert!(matches!(
        inflight.await?,
        Err(KernelError::CapabilityDisconnected { .. })
    ));
    assert_eq!(h.kernel.capabilities.active_lease_count(), 0);

    // Dropping stale `session_v1` AFTER `session_v2` registered must NOT clobber `session_v2`.
    drop(session_v1);
    let snap = h.kernel.capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].name, "screen_capture_v2");
    Ok(())
}

// ---------------------------------------------------------------------------
// 7. Gateway Token Security, Idempotency, Pin-Before-Append & Proactive `send`
// ---------------------------------------------------------------------------

async fn assert_gateway_auth_guards(
    h: &TestHarness,
    cli_session: &DataSession,
    cli_src: &Source,
    feishu_src: &Source,
) {
    assert!(matches!(
        h.kernel
            .gateway
            .connect_data("tok-feishu-data", cli_src.clone()),
        Err(KernelError::Unauthorized(_))
    ));
    assert!(matches!(
        h.kernel
            .gateway
            .handle_control(
                "tok-feishu-data",
                ControlRequest {
                    op: "status".to_owned(),
                    payload: json!({})
                }
            )
            .await,
        Err(KernelError::Unauthorized(_))
    ));
    let spoof = h
        .kernel
        .gateway
        .handle_client_frame(
            cli_session,
            ClientFrame::Send {
                idempotency_key: "spoof".to_owned(),
                parts: vec![Part::text("x")],
                source: feishu_src.clone(),
            },
        )
        .await;
    assert!(matches!(spoof, Err(KernelError::Unauthorized(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_auth_idempotency_pin_before_append_and_proactive_send() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let feishu_id = SourceId::new("feishu:work")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    let feishu_src = Source::new(feishu_id.clone(), "im");

    h.kernel
        .gateway
        .set_token("tok-cli-full", TokenPolicy::full(cli_id));
    h.kernel
        .gateway
        .set_token("tok-feishu-data", TokenPolicy::data_only(feishu_id.clone()));

    let (cli_session, mut cli_rx) = h
        .kernel
        .gateway
        .connect_data("tok-cli-full", cli_src.clone())?;
    let (_feishu_session, mut feishu_rx) = h
        .kernel
        .gateway
        .connect_data("tok-feishu-data", feishu_src.clone())?;

    assert_gateway_auth_guards(&h, &cli_session, &cli_src, &feishu_src).await;

    let user_img = h
        .kernel
        .gateway
        .upload_blob(
            "tok-cli-full",
            BlobData::new("image/png", None, Bytes::from_static(b"img-bytes")),
        )
        .await?;
    let report_pdf = h
        .kernel
        .gateway
        .upload_blob(
            "tok-cli-full",
            BlobData::new("application/pdf", None, Bytes::from_static(b"pdf-bytes")),
        )
        .await?;

    for _ in 0..2 {
        h.kernel
            .gateway
            .handle_client_frame(
                &cli_session,
                ClientFrame::Send {
                    idempotency_key: "idem-attach-1".to_owned(),
                    parts: vec![Part::blob(user_img.clone(), "image/png", None)],
                    source: cli_src.clone(),
                },
            )
            .await?;
    }
    assert!(h.blobs.is_pinned(&user_img));
    assert_eq!(h.kernel.inbox.len(), 1);
    let acks: Vec<u64> = drain_channel(&mut cli_rx)
        .into_iter()
        .filter_map(|f| match f {
            ServerFrame::Ack { event_id, .. } => Some(event_id),
            _ => None,
        })
        .collect();
    assert_eq!(acks.len(), 2);
    assert_eq!(acks[0], acks[1]);

    for turn in [
        call_turn(
            "c_send",
            "send",
            json!({
                "target": feishu_src,
                "parts": [{ "type": "blob", "id": report_pdf, "mime": "application/pdf" }]
            }),
        ),
        text_turn("Delivered."),
    ] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn,
                output_tokens: 8,
            },
        );
    }

    h.kernel.step().await?;
    assert!(h.blobs.is_pinned(&report_pdf));
    assert!(drain_channel(&mut feishu_rx).iter().any(|f| matches!(
        f,
        ServerFrame::Event { event } if event.source.as_ref().map(|s| &s.id) == Some(&feishu_id)
    )));
    Ok(())
}

// ---------------------------------------------------------------------------
// 8. Startup Crash Recovery & Runaway SubTask Step-Budget Guardrail
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_recovery_converges_stale_jobs_and_budget_guardrails_trip() -> TestResult {
    let cfg = KernelConfig {
        worker: WorkerConfig {
            subtask_max_steps: 2,
            ..WorkerConfig::default()
        },
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);

    let stale_job = Job {
        id: JobId::new("job_crashed_99")?,
        kind: JobKind::SubTask {
            goal: "nightly backup".to_owned(),
            model: None,
        },
        source: Some(Source::new(SourceId::new("cli:mac")?, "cli")),
        target: None,
        summary: "nightly backup".to_owned(),
    };
    h.state
        .set(
            &format!("{}job_crashed_99", WorkerPool::RUNNING_JOB_PREFIX),
            serde_json::to_value(&stale_job)?,
        )
        .await?;

    let recovered = h.kernel.recover().await?;
    assert_eq!(recovered, vec![stale_job]);
    assert_eq!(
        h.state.scan(WorkerPool::RUNNING_JOB_PREFIX, 10).await?,
        Vec::<(String, Value)>::new()
    );

    let shutdown = CancelToken::new();
    let recovery_batch = h.kernel.inbox.pop_batch(&shutdown).await?;
    assert_eq!(recovery_batch[0].priority, Priority::High);
    assert!(matches!(
        &recovery_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Failed { error }
        } if job.id.as_str() == "job_crashed_99" && error.contains("restart")
    ));

    h.kernel
        .capabilities
        .register_local(Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "noop_tool".to_owned(),
                description: "No-op".to_owned(),
                params_schema: json!({"type": "object"}),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            output: "tick".to_owned(),
        }));
    for idx in 0..3 {
        h.oracle.push_step(
            "worker",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn: call_turn(&format!("loop_{idx}"), "noop_tool", json!({})),
                output_tokens: 10,
            },
        );
    }

    let dispatched = h
        .kernel
        .workers
        .dispatch(
            JobKind::SubTask {
                goal: "infinite loop".to_owned(),
                model: None,
            },
            None,
            None,
        )
        .await?;

    let guardrail_batch = h.kernel.inbox.pop_batch(&shutdown).await?;
    assert_eq!(guardrail_batch[0].priority, Priority::High);
    assert!(matches!(
        &guardrail_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Failed { error }
        } if job.id == dispatched.id && error.contains("exceeded max_steps (2)")
    ));

    let kernel_run = Arc::clone(&h.kernel);
    let run_handle = tokio::spawn(async move { kernel_run.run().await });
    tokio::task::yield_now().await;
    h.kernel.shutdown();
    assert_eq!(run_handle.await?, Ok(()));
    Ok(())
}

// ---------------------------------------------------------------------------
// 9. Single-Shot `Kernel::generate` Metering & Typed `StateStore` Round-Trip
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_shot_generate_and_typed_state_store_meter_and_round_trip() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());

    let policy = TokenPolicy::full(SourceId::new("admin:console")?);
    h.kernel
        .state
        .set_typed("kernel:auth:admin", &policy)
        .await?;
    let loaded: Option<TokenPolicy> = h.kernel.state.get_typed("kernel:auth:admin").await?;
    assert_eq!(loaded, Some(policy));
    assert_eq!(
        h.kernel
            .state
            .get_typed::<TokenPolicy>("kernel:missing")
            .await?,
        None
    );

    h.oracle.push_step(
        "fast",
        ScriptedStep::Immediate {
            text_chunks: vec!["dense ".to_owned(), "summary".to_owned()],
            turn: AssistantTurn {
                parts: vec![Part::text("dense "), Part::text("summary")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            output_tokens: 19,
        },
    );

    let cancel = CancelToken::new();
    let text = h
        .kernel
        .generate_text(
            GenerateRequest::prompt("kernel:compactor", "fast", "Summarize.", "raw events"),
            &cancel,
        )
        .await?;
    assert_eq!(text, "dense summary");

    let snap = h.kernel.metrics.snapshot();
    assert_eq!(snap.infer_calls_total, 1);
    assert_eq!(snap.output_tokens_total, 19);

    // Calling again without a scripted step triggers provider error and increments `infer_errors_total`.
    let err_res = h
        .kernel
        .generate(
            GenerateRequest::prompt("kernel:compactor", "fast", "", "again"),
            &cancel,
        )
        .await;
    assert!(matches!(err_res, Err(KernelError::Oracle(_))));
    assert_eq!(h.kernel.metrics.snapshot().infer_errors_total, 1);

    let usage_sum = h
        .kernel
        .telemetry
        .summarize_usage(0, i64::MAX, Some("kernel:compactor"))
        .await?;
    assert_eq!(usage_sum.calls, 1);
    assert_eq!(usage_sum.output_tokens, 19);
    Ok(())
}

// ---------------------------------------------------------------------------
// 10. RuntimeMetrics Sampler, Stream Backpressure & Control Series Queries
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_metrics_sampler_backpressure_and_control_series_queries() -> TestResult {
    let cfg = KernelConfig {
        session_buffer_capacity: 2,
        metrics_sample_interval: Duration::from_millis(15),
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);

    let cli_id = SourceId::new("cli:slow")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, _stalled_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src)?;
    assert_eq!(h.kernel.metrics.snapshot().active_data_sessions, 1);

    // Emit 6 stream chunks into a buffer of capacity 2 without reading -> backpressure drops recorded!
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: vec![
                "c1".to_owned(),
                "c2".to_owned(),
                "c3".to_owned(),
                "c4".to_owned(),
                "c5".to_owned(),
                "c6".to_owned(),
            ],
            turn: text_turn("done"),
            output_tokens: 25,
        },
    );

    let kernel_bg = Arc::clone(&h.kernel);
    let run_task = tokio::spawn(async move { kernel_bg.run().await });

    send_text_frame(&h, &cli_session, "m_slow", "stream fast").await?;
    tokio::time::sleep(Duration::from_millis(55)).await;
    h.kernel.shutdown();
    assert_eq!(run_task.await?, Ok(()));

    let live = h.kernel.metrics.snapshot();
    assert!(live.dropped_stream_frames_total >= 4);
    assert_eq!(live.foreground_context_tokens, 205);
    assert_eq!(live.foreground_context_limit, 200_000);
    assert!(!live.foreground_busy);

    let series_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-cli",
            ControlRequest {
                op: "metrics.series".to_owned(),
                payload: json!({ "limit": 50 }),
            },
        )
        .await?;
    assert!(series_resp.ok);
    let sampled_count = series_resp.payload["points"].as_array().map_or(0, Vec::len);
    assert!(sampled_count >= 2);

    let usage_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-cli",
            ControlRequest {
                op: "usage.summary".to_owned(),
                payload: json!({ "caller_prefix": "foreground" }),
            },
        )
        .await?;
    assert_eq!(usage_resp.payload["summary"]["calls"], json!(1));
    assert_eq!(usage_resp.payload["summary"]["output_tokens"], json!(25));

    drop(cli_session);
    assert_eq!(h.kernel.metrics.snapshot().active_data_sessions, 0);
    Ok(())
}
