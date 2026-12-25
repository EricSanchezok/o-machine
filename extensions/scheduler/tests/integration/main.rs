// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests over loopback `GatewayServer`, `WS /v1/extension`
//! (`TokenPolicy::extension(manifest.to_permissions())`), and WAL `SqliteSchedulerStore`,
//! covering all acceptance scenarios in Spec 0021 (`docs/specs/0021-scheduler-extension.md`)
//! plus ADR 0019 semantic capability error & nested JSON Schema enforcement.

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::bot::BotSender;
use kernel::capability::{Caller, Capability, CapabilityGroupMeta, InvokeContext};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_scheduler::{
    CalendarRequest, ExportFormat, FiredReason, HEARTBEAT_JOB_KEY, HEARTBEAT_MANAGED_BY,
    JobCancelBatchRequest, JobCancelRequest, JobCreateRequest, JobGetRequest, JobListRequest,
    JobPreviewRequest, JobRecord, JobStatus, JobStatusFilter, JobTriggerRequest, JobUpdateRequest,
    MisfirePolicy, OWNER_SCOPE_USER, OnBotClose, OverlapPolicy, QuietPolicy, RunGetRequest,
    RunListRequest, RunOutcome, SCHEDULER_JOBS_GROUP, SCHEDULER_WAKE_GROUP,
    SchedulerControlClient as _, SchedulerExportRequest, SchedulerManager, SchedulerRuntimeConfig,
    SchedulerStatsRequest, SchedulerStore as _, SqliteSchedulerStore, TOOL_JOBS_CANCEL,
    TOOL_JOBS_CREATE, TOOL_JOBS_LIST, TOOL_JOBS_UPDATE, TOOL_WAKE_LIST, TOOL_WAKE_SET, TargetSpec,
    TriggerInput, TriggerSpec, now_ms,
};
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityEffect, CapabilitySpec, InterruptPolicy,
    encode_remote_capability_name,
};
use proto::control::{BotSpawnRequest, TimelineSubmitRequest};
use proto::event::{AssistantTurn, Event, EventKind, Part, Priority, Source};
use proto::hook::{HookInput, HookOutput};
use proto::permissions::ExtensionPermissions;
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalTopic};
use proto::{
    BotId, CapabilityOutput, ExtensionConfigSnapshot, ExtensionId, ExtensionManifest, Map, SourceId,
};
use sdk::{
    CancelToken, ClientConfig, ExtensionCallContext, ExtensionClient, ExtensionHandler,
    ExtensionHandlerError, ExtensionSignalContext, OMachineClient,
};
use serde_json::{Value, json};
use storage::StorageBundle;
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::Notify;

type TestResult = Result<(), Box<dyn Error>>;

async fn wait_until<T, F, Fut>(
    timeout: Duration,
    label: &str,
    mut check: F,
) -> Result<T, Box<dyn Error>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<T>, Box<dyn Error>>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(value) = check().await? {
            return Ok(value);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(format!("timed out after {timeout:?} waiting for {label}").into());
        }
        tokio::time::sleep(Duration::from_millis(15).min(deadline - now)).await;
    }
}

fn always_quiet_window_around(now: i64) -> Result<(String, String), Box<dyn Error>> {
    let cur_min_of_day = u16::try_from((now / 60_000).rem_euclid(1_440))?;
    // 23h59m quiet window centered on `now` (the lone non-quiet minute is ~12h away),
    // so wall-clock minute rollovers cannot cross a quiet boundary mid-test.
    let start_min = (cur_min_of_day + 720) % 1_440;
    let end_min = (cur_min_of_day + 719) % 1_440;
    Ok((
        format!("{:02}:{:02}", start_min / 60, start_min % 60),
        format!("{:02}:{:02}", end_min / 60, end_min % 60),
    ))
}

struct ReconcileTrackingHandler {
    inner: Arc<SchedulerManager>,
    reconciled: Arc<AtomicBool>,
    fg_turn_finished_count: Arc<AtomicUsize>,
    handled_custom_signals: Arc<tokio::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl ExtensionHandler for ReconcileTrackingHandler {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.inner.on_registered(epoch, reconnected).await;
        self.reconciled.store(true, Ordering::Release);
    }

    async fn on_disconnected(&self, will_retry: bool) {
        self.reconciled.store(false, Ordering::Release);
        self.inner.on_disconnected(will_retry).await;
    }

    async fn on_config_changed(&self, config: Arc<ExtensionConfigSnapshot>) {
        self.inner.on_config_changed(config).await;
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> Result<CapabilityOutput, ExtensionHandlerError> {
        self.inner.invoke_capability(group, name, args, ctx).await
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        ctx: ExtensionCallContext,
    ) -> Result<HookOutput, ExtensionHandlerError> {
        self.inner.invoke_hook(hook_id, input, ctx).await
    }

    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        let is_fg_turn_finished = matches!(
            signal,
            Signal::TurnFinished {
                actor: proto::Actor::Foreground,
                ..
            }
        );
        let custom_name = match &signal {
            Signal::Custom(custom) => Some(custom.name.clone()),
            _ => None,
        };
        self.inner.on_signal(signal, ctx).await;
        if is_fg_turn_finished {
            self.fg_turn_finished_count.fetch_add(1, Ordering::Release);
        }
        if let Some(name) = custom_name {
            self.handled_custom_signals.lock().await.push(name);
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        self.inner.on_signal_lagged(channel, skipped).await;
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> Result<Value, ExtensionHandlerError> {
        self.inner
            .invoke_control(namespace, action, payload, ctx)
            .await
    }
}

struct RecordingOracle {
    turns: RwLock<VecDeque<Vec<CapabilityCall>>>,
    seen_contexts: RwLock<Vec<(String, String, Vec<String>)>>,
    fail_next: AtomicBool,
}

impl RecordingOracle {
    fn new() -> Self {
        Self {
            turns: RwLock::new(VecDeque::new()),
            seen_contexts: RwLock::new(Vec::new()),
            fail_next: AtomicBool::new(false),
        }
    }

    fn fail_next_infer(&self) {
        self.fail_next.store(true, Ordering::Release);
    }

    fn push_turn(&self, calls: Vec<CapabilityCall>) {
        self.turns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(calls);
    }

    fn take_seen(&self) -> Vec<(String, String, Vec<String>)> {
        std::mem::take(
            &mut *self
                .seen_contexts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn seen_snapshot(&self) -> Vec<(String, String, Vec<String>)> {
        self.seen_contexts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn seen_count(&self) -> usize {
        self.seen_contexts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[async_trait]
impl Oracle for RecordingOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("mock/default")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let mut sys = String::new();
        for p in &req.context.system {
            if let Part::Text { text } = p {
                sys.push_str(text);
                sys.push('\n');
            }
        }
        let mut user = String::new();
        for item in &req.context.items {
            if let EventKind::User { parts } = item {
                for p in parts {
                    if let Part::Text { text } = p {
                        user.push_str(text);
                        user.push('\n');
                    }
                }
            }
        }
        if req.capabilities.is_empty() && sys.contains("conflict_probability") {
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text(
                        r#"{"conflict_probability": 0.0, "revoked_call_ids": [], "reason": "independent"}"#,
                    )],
                    calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                usage: Usage {
                    model: "mock/default".to_owned(),
                    vendor: "mock".to_owned(),
                    input_tokens: 4,
                    cached_read_tokens: 0,
                    cached_write_tokens: 0,
                    output_tokens: 4,
                    reasoning_tokens: 0,
                    cost_usd: None,
                    ttft_ms: None,
                    latency_ms: 1,
                },
                finish_reason: FinishReason::Stop,
            });
        }

        let caps: Vec<String> = req.capabilities.iter().map(|c| c.name.clone()).collect();
        self.seen_contexts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((sys, user, caps));

        if self.fail_next.swap(false, Ordering::AcqRel) {
            return Err(kernel::KernelError::oracle(
                kernel::OracleErrorKind::AuthFailed,
                "simulated oracle failure",
            ));
        }

        let next = self
            .turns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or_default();
        let finish_reason = if next.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: if next.is_empty() {
                    vec![Part::text("ok")]
                } else {
                    Vec::new()
                },
                calls: next,
                reasoning: Vec::new(),
            },
            usage: Usage {
                model: "mock/default".to_owned(),
                vendor: "mock".to_owned(),
                input_tokens: 10,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 5,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason,
        })
    }
}

struct BlockingTool {
    spec: CapabilitySpec,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl BlockingTool {
    fn new(name: &str, started: Arc<Notify>, release: Arc<Notify>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: name.to_owned(),
                description: "Blocks until released by test harness".to_owned(),
                params_schema: json!({ "type": "object" }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Atomic,
                effect: CapabilityEffect::read_only(Vec::new()),
                surface: proto::InvocationSurface::Direct,
            },
            started,
            release,
        }
    }
}

#[async_trait]
impl Capability for BlockingTool {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(CapabilityOutput::text("released"))
    }
}

struct SchedulerHarness {
    kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    bundle: StorageBundle,
    oracle: Arc<RecordingOracle>,
    admin: OMachineClient,
    endpoint: String,
    ext_source: SourceId,
    store: Arc<SqliteSchedulerStore>,
    manager: Arc<SchedulerManager>,
    fg_turn_finished_count: Arc<AtomicUsize>,
    handled_custom_signals: Arc<tokio::sync::Mutex<Vec<String>>>,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl SchedulerHarness {
    async fn start(
        root: &std::path::Path,
        fallback_config: SchedulerRuntimeConfig,
        seed_jobs: Vec<JobRecord>,
        seed_meta: Vec<(&str, String)>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::start_with_extension_id(root, None, fallback_config, seed_jobs, seed_meta).await
    }

    #[allow(clippy::too_many_lines)]
    async fn start_with_extension_id(
        root: &std::path::Path,
        custom_extension_id: Option<&str>,
        fallback_config: SchedulerRuntimeConfig,
        seed_jobs: Vec<JobRecord>,
        seed_meta: Vec<(&str, String)>,
    ) -> Result<Self, Box<dyn Error>> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_id = match custom_extension_id {
            Some(custom_id) => ExtensionId::new(custom_id)?,
            None => manifest.default_extension_id()?,
        };
        let mut ext_perms = manifest.bind_permissions(&ext_id)?;
        let has_control = custom_extension_id.is_none();
        if custom_extension_id.is_some() {
            ext_perms.upcalls.remove(&proto::UpcallKind::Control);
            ext_perms.control_provide.clear();
        }
        let ext_source = ext_perms.extension_id.source_id();

        let bundle = StorageBundle::in_memory();
        let oracle = Arc::new(RecordingOracle::new());
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            bundle
                .clone()
                .into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>),
        ));

        let admin_token = "tok_admin_sched_e2e";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let ext_token = "tok_ext_scheduler_e2e";
        // Strictly least-privilege `TokenPolicy::extension(manifest.to_permissions())` per Spec 0018/0021!
        kernel
            .gateway()
            .set_memory_token(ext_token, TokenPolicy::extension(ext_perms))?;

        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move {
            let _ = kernel_runner.run().await;
        });

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let server_handle = server.clone();
        let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });

        let admin = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;
        let ext_omachine = OMachineClient::new(ClientConfig::new(&endpoint, ext_token))?;

        let db_path = root.join("scheduler.db");
        let store = Arc::new(SqliteSchedulerStore::open(&db_path).await?);
        for (k, v) in seed_meta {
            store.set_meta(k, &v).await?;
        }
        for job in seed_jobs {
            store.upsert_job(job, None).await?;
        }

        let manager = Arc::new(
            SchedulerManager::spawn(
                Arc::clone(&store) as Arc<dyn om_ext_scheduler::SchedulerStore>,
                ext_omachine.clone(),
                ext_source.clone(),
                fallback_config,
            )
            .await?,
        );

        let mut registration =
            SchedulerManager::registration(Source::new(ext_source.clone(), "extension"));
        if !has_control {
            registration.control_services.clear();
            registration.signal_specs.clear();
        }
        let ext_client = ExtensionClient::connect(ext_omachine, registration);
        let ext_shutdown = CancelToken::new();
        let shutdown_bg = ext_shutdown.clone();
        let reconciled = Arc::new(AtomicBool::new(false));
        let fg_turn_finished_count = Arc::new(AtomicUsize::new(0));
        let handled_custom_signals = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let tracked_handler = Arc::new(ReconcileTrackingHandler {
            inner: Arc::clone(&manager),
            reconciled: Arc::clone(&reconciled),
            fg_turn_finished_count: Arc::clone(&fg_turn_finished_count),
            handled_custom_signals: Arc::clone(&handled_custom_signals),
        });
        let ext_task = tokio::spawn(async move {
            ext_client.run(tracked_handler, shutdown_bg).await;
        });

        wait_until(
            Duration::from_secs(10),
            "scheduler registration and startup reconciliation",
            || async {
                let ready = kernel
                    .gateway()
                    .extension_session_epoch(&ext_source)
                    .is_some()
                    && reconciled.load(Ordering::Acquire);
                Ok(ready.then_some(()))
            },
        )
        .await?;

        Ok(Self {
            kernel,
            kernel_task,
            bundle,
            oracle,
            admin,
            endpoint,
            ext_source,
            store,
            manager,
            fg_turn_finished_count,
            handled_custom_signals,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    async fn sync_custom_signals(&self, marker: &str) -> TestResult {
        self.admin
            .signals()
            .emit(&proto::signal::SignalEmitRequest::new(marker, json!({})))
            .await?;
        wait_until(
            Duration::from_secs(10),
            "scheduler custom signal barrier",
            || async {
                let seen = self
                    .handled_custom_signals
                    .lock()
                    .await
                    .iter()
                    .any(|name| name == marker);
                Ok(seen.then_some(()))
            },
        )
        .await
    }

    fn fg_tool(&self, name: &str) -> String {
        encode_remote_capability_name(&self.ext_source, SCHEDULER_JOBS_GROUP, name)
    }

    fn bot_tool(&self, name: &str) -> String {
        encode_remote_capability_name(&self.ext_source, SCHEDULER_WAKE_GROUP, name)
    }

    async fn wait_fg_turns(&self, min_assistant: usize) -> Result<Vec<Event>, Box<dyn Error>> {
        wait_until(
            Duration::from_secs(10),
            "foreground turns to complete",
            || async {
                let events = self
                    .bundle
                    .events
                    .list_since(Timeline::Foreground, 0, 200)
                    .await?;
                let count = events
                    .iter()
                    .filter(|e| matches!(e.kind, EventKind::Assistant(_)))
                    .count();
                Ok((count >= min_assistant).then_some(events))
            },
        )
        .await
    }

    async fn wait_bot_idle(
        &self,
        bot_id: &BotId,
        min_assistant: usize,
    ) -> Result<Vec<Event>, Box<dyn Error>> {
        wait_until(Duration::from_secs(10), "bot turn to complete", || async {
            let events = self
                .bundle
                .events
                .list_since(Timeline::Bot(bot_id), 0, 200)
                .await?;
            let count = events
                .iter()
                .filter(|e| matches!(e.kind, EventKind::Assistant(_)))
                .count();
            if count >= min_assistant
                && let Some(rec) = self.kernel.bots().get(bot_id).await?
                && rec.status == BotStatus::Idle
            {
                return Ok(Some(events));
            }
            Ok(None)
        })
        .await
    }

    async fn shutdown(self) {
        self.ext_shutdown.cancel();
        let _ = self.ext_task.await;
        self.manager.shutdown().await;
        drop(self.manager);
        if let Ok(owned) = Arc::try_unwrap(self.store) {
            let _ = owned.close().await;
        }
        self.server.shutdown();
        let _ = self.server_task.await;
        self.kernel.shutdown();
        let _ = self.kernel_task.await;
    }
}

fn find_cap_result(events: &[Event], wanted_call_id: &str) -> Option<(bool, String)> {
    events.iter().find_map(|ev| match &ev.kind {
        EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } if call_id == wanted_call_id => {
            let text = parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            Some((*is_error, text))
        }
        _ => None,
    })
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_1_foreground_at_cron_zone3a_title_only_and_idempotency() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // Turn 1: Foreground calls `ext_scheduler_jobs__create` for both an `at` (60s so it never
    // races the awareness check) and `cron` job.
    h.oracle.push_turn(vec![
        CapabilityCall::new(
            "c1",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Hydrate reminder",
                "key": "hydrate",
                "after_secs": 60,
                "prompt": "SECRET_PROMPT_DO_NOT_LEAK_IN_ZONE3A: drink water"
            }),
        ),
        CapabilityCall::new(
            "c2",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Weekday morning brief",
                "key": "morning-brief",
                "cron": "0 9 * * 1-5",
                "prompt": "ANOTHER_SECRET_CRON_PROMPT"
            }),
        ),
    ]);
    h.oracle.push_turn(Vec::new()); // Turn 1 final text response

    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("Please schedule two reminders")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;

    let evs = h.wait_fg_turns(2).await?;
    let (err1, out1) = find_cap_result(&evs, "c1").ok_or("missing c1 result")?;
    assert!(!err1, "create_at failed: {out1}");
    let (err2, out2) = find_cap_result(&evs, "c2").ok_or("missing c2 result")?;
    assert!(!err2, "create_cron failed: {out2}");

    // Verify exposure split: Foreground sees `ext_scheduler_jobs__*` and NEVER `ext_scheduler_wake__*`.
    let turn1_seen = h.oracle.take_seen();
    assert!(turn1_seen[0].2.contains(&h.fg_tool(TOOL_JOBS_CREATE)));
    assert!(!turn1_seen[0].2.contains(&h.bot_tool(TOOL_WAKE_SET)));

    // Submit a second user message to verify `<scheduler_context>` in Zone 3A shows titles ONLY!
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("check awareness")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let _ = h.wait_fg_turns(3).await?;

    let check_seen = h.oracle.take_seen();
    let check_turn_all = format!("{}\n{}", check_seen[0].0, check_seen[0].1);
    assert!(check_turn_all.contains("<scheduler_context>"));
    assert!(check_turn_all.contains("Hydrate reminder"));
    assert!(check_turn_all.contains("Weekday morning brief"));
    assert!(
        !check_turn_all.contains("SECRET_PROMPT_DO_NOT_LEAK_IN_ZONE3A")
            && !check_turn_all.contains("ANOTHER_SECRET_CRON_PROMPT"),
        "Zone 3A must NEVER leak job.target.prompt"
    );

    // Reschedule `hydrate` to 1s now that the awareness check is complete, and wait for it
    // to fire automatically onto Foreground.
    h.oracle.push_turn(Vec::new());
    let _ = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            key: Some("hydrate".to_owned()),
            trigger: Some(TriggerInput::At {
                at: None,
                after_secs: Some(1),
            }),
            ..JobUpdateRequest::default()
        })
        .await?;

    let run = wait_until(
        Duration::from_secs(10),
        "1s `at` job to fire automatically",
        || async {
            let runs = h
                .admin
                .scheduler_run_list(&RunListRequest::default())
                .await?;
            Ok(runs
                .runs
                .into_iter()
                .find(|r| r.outcome == RunOutcome::Dispatched))
        },
    )
    .await?;
    assert!(run.idempotency_key.starts_with("sched:job_"));

    let _ = h.wait_fg_turns(4).await?;
    let seen = h.oracle.take_seen();
    let fired_found = seen.iter().any(|(_, user, _)| {
        user.contains("[Scheduler Trigger Fired]")
            && user.contains("<scheduled_task>")
            && user.contains("SECRET_PROMPT_DO_NOT_LEAK_IN_ZONE3A")
    });
    assert!(
        fired_found,
        "expected fired reminder turn with <scheduled_task>"
    );

    let detail = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some(run.job_id.clone()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(detail.job.status, JobStatus::Completed);

    // Replaying exact same `idempotency_key` deduplicates in kernel EventStore!
    let replay = h
        .admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("duplicate replay")],
            priority: Priority::Normal,
            source_kind: Some("scheduler".to_owned()),
            source_id: Some(SourceId::new("ext:scheduler")?),
            idempotency_key: Some(run.idempotency_key.clone()),
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    assert!(
        !replay.created,
        "idempotent replay must deduplicate cleanly"
    );

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_2_bot_self_wake_direct_talk_replacement_acl_and_close_reaping() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // Spawn a Foreground-owned persistent Bot (`owner == None`).
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("trainer", "Long-running training monitor"),
        )
        .await?;

    // Queue BOTH Turn 1 (b0/b1 + end) AND the automated 1s wakeup turn (b2/b3/b4 + end)
    // before talking to the Bot so CI pauses can never fire the 1s wake before b2..b4 are queued.
    h.oracle.push_turn(vec![
        CapabilityCall::new("b0", h.fg_tool(TOOL_JOBS_LIST), json!({})),
        CapabilityCall::new(
            "b1",
            h.bot_tool(TOOL_WAKE_SET),
            json!({
                "title": "Check GPU loss curve",
                "after_secs": 1,
                "prompt": "Inspect epoch 3 loss and report to foreground."
            }),
        ),
    ]);
    h.oracle.push_turn(Vec::new()); // End Bot turn 1 -> sleeps Idle
    h.oracle.push_turn(vec![CapabilityCall::new(
        "b2",
        h.bot_tool(TOOL_WAKE_SET),
        json!({ "title": "Wake A", "after_secs": 300 }),
    )]);
    h.oracle.push_turn(vec![CapabilityCall::new(
        "b3",
        h.bot_tool(TOOL_WAKE_SET),
        json!({ "title": "Wake B replacement", "after_secs": 600 }),
    )]);
    h.oracle.push_turn(vec![CapabilityCall::new(
        "b4",
        h.bot_tool(TOOL_WAKE_LIST),
        json!({}),
    )]);
    h.oracle.push_turn(Vec::new());

    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Start monitoring training")],
            Priority::Normal,
            None,
        )
        .await?;

    let evs2 = h.wait_bot_idle(&bot.id, 6).await?;
    let (err0, out0) = find_cap_result(&evs2, "b0").ok_or("missing b0 result")?;
    assert!(
        err0 && out0.starts_with("[unauthorized]"),
        "Bot must receive [unauthorized] on ext_scheduler_jobs__list: {out0}"
    );
    let (err1, out1) = find_cap_result(&evs2, "b1").ok_or("missing b1 result")?;
    assert!(!err1, "wake__set failed: {out1}");

    // Verify Bot sees `ext_scheduler_wake__*` and NEVER `ext_scheduler_jobs__*`,
    // and wakes directly via `bot.talk` (zero Foreground turns!).
    let seen = h.oracle.take_seen();
    assert!(seen[0].2.contains(&h.bot_tool(TOOL_WAKE_SET)));
    assert!(!seen[0].2.contains(&h.fg_tool(TOOL_JOBS_CREATE)));
    assert!(
        seen.iter().any(|(_, u, _)| {
            u.contains("[Scheduler Wakeup — Automated Timer]")
                && u.contains("Inspect epoch 3 loss")
                && u.contains("talk(to: \"foreground\", text:")
        }),
        "Bot must wake directly via bot.talk"
    );

    // Zero Foreground turns were triggered!
    let fg_events = h
        .bundle
        .events
        .list_since(Timeline::Foreground, 0, 50)
        .await?;
    assert!(
        fg_events.is_empty(),
        "Bot wakeup must not trigger Foreground turns"
    );

    let (err3, out3) = find_cap_result(&evs2, "b3").ok_or("missing b3 result")?;
    assert!(
        !err3 && out3.contains("\"replaced\""),
        "expected replaced action: {out3}"
    );
    let (err4, out4) = find_cap_result(&evs2, "b4").ok_or("missing b4 result")?;
    assert!(
        !err4
            && out4.contains("Wake B replacement")
            && !out4.contains("owner_scope")
            && !out4.contains("created_by_actor")
            && !out4.contains("\"prompt\""),
        "wake list should return compact job summary without DTO noise: {out4}"
    );

    // Closing the Bot automatically cancels its pending wakes!
    h.admin.bots().close(&bot.id).await?;
    wait_until(
        Duration::from_secs(10),
        "bot close to automatically cancel its pending wakes",
        || async {
            let jobs = h
                .admin
                .scheduler_job_list(&JobListRequest {
                    status: JobStatusFilter::Active,
                    bot_id: Some(bot.id.clone()),
                    ..JobListRequest::default()
                })
                .await?;
            Ok(jobs.jobs.is_empty().then_some(()))
        },
    )
    .await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn scenario_3_signal_or_timeout_race_watch_and_payload_filter() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    let bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest::new("builder", "CI watcher"))
        .await?;

    h.oracle.push_turn(vec![CapabilityCall::new(
        "s1",
        h.bot_tool(TOOL_WAKE_SET),
        json!({
            "title": "Wait for build p1",
            "after_secs": 3600,
            "until_signal": {
                "pattern": "demo.proc.exited",
                "payload_match": { "proc_id": "p1" }
            },
            "prompt": "Build finished; inspect exit_code."
        }),
    )]);
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("watch p1")],
            Priority::Normal,
            None,
        )
        .await?;
    let evs = h.wait_bot_idle(&bot.id, 2).await?;
    let (err, out) = find_cap_result(&evs, "s1").ok_or("missing s1 result")?;
    assert!(!err, "signal race wake__set failed: {out}");
    h.oracle.take_seen();

    // Emit non-matching `"p2"` immediately followed by matching `"p1"`: FIFO WS signal delivery
    // ensures `"p2"` is processed before `"p1"`, so `seen.len() == 1` proves `"p2"` was ignored.
    h.oracle.push_turn(Vec::new());
    h.admin
        .signals()
        .emit_simple(
            "demo.proc.exited",
            json!({ "proc_id": "p2", "exit_code": 1 }),
        )
        .await?;
    h.admin
        .signals()
        .emit_simple(
            "demo.proc.exited",
            json!({ "proc_id": "p1", "exit_code": 0 }),
        )
        .await?;

    let _ = h.wait_bot_idle(&bot.id, 3).await?;
    let seen = h.oracle.take_seen();
    assert_eq!(
        seen.len(),
        1,
        "non-matching p2 must be ignored and only p1 must wake Bot"
    );
    assert!(
        seen[0].1.contains("signal_matched demo.proc.exited")
            && seen[0].1.contains("<trigger_signal_payload>")
            && seen[0].1.contains("\"proc_id\":\"p1\"")
            && !seen[0].1.contains("\"proc_id\":\"p2\""),
        "matching custom signal must wake Bot with <trigger_signal_payload>"
    );

    // Wait for `execute_job_locked` to finish committing the post-dispatch `Completed` state
    // (the fast MockOracle Bot turn can complete before `record_run_and_update_job` commits).
    wait_until(
        Duration::from_secs(10),
        "one-shot signal watch to complete on match",
        || async {
            let active = h
                .admin
                .scheduler_job_list(&JobListRequest {
                    status: JobStatusFilter::Active,
                    bot_id: Some(bot.id.clone()),
                    ..JobListRequest::default()
                })
                .await?;
            Ok(active.jobs.is_empty().then_some(()))
        },
    )
    .await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_4_ephemeral_bot_auto_close_and_quiet_policy_scoping() -> TestResult {
    let tmp = tempdir()?;
    let (quiet_hours_start, quiet_hours_end) = always_quiet_window_around(now_ms())?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: true,
        quiet_hours_start,
        quiet_hours_end,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    let fg_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Quiet-deferred reminder".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(1),
            },
            target: TargetSpec::Foreground {
                prompt: "Should be deferred".to_owned(),
            },
            key: Some("fg-quiet".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Defer),
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    let eph_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Nightly isolated collector".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(1),
            },
            target: TargetSpec::EphemeralBot {
                name: "collector".to_owned(),
                role: "Isolated batch worker".to_owned(),
                instructions: None,
                prompt: "Run nightly collection".to_owned(),
                groups: Some(vec![]),
                skills: None,
            },
            key: Some("eph-night".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    let sig_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Tick ping".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(1),
            },
            target: TargetSpec::Signal {
                slug: "ping".to_owned(),
                data: json!({ "n": 1 }),
            },
            key: Some("sig-ping".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    let spawned_id = wait_until(
        Duration::from_secs(10),
        "quiet-hour deferral, ephemeral bot spawn, and signal dispatch",
        || async {
            let fg_runs = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(fg_job.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            let fg_deferred = fg_runs
                .runs
                .iter()
                .any(|r| r.outcome == RunOutcome::DeferredQuiet);
            let eph_runs = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(eph_job.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            let eph_dispatched_bot = eph_runs
                .runs
                .iter()
                .find(|r| r.outcome == RunOutcome::Dispatched)
                .and_then(|r| r.receipt.as_ref())
                .and_then(|v| v.get("bot_id"))
                .and_then(Value::as_str)
                .and_then(|id_str| BotId::new(id_str).ok());
            let sig_runs = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(sig_job.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            let sig_dispatched = sig_runs
                .runs
                .iter()
                .any(|r| r.outcome == RunOutcome::Dispatched);
            Ok(if fg_deferred && sig_dispatched {
                eph_dispatched_bot
            } else {
                None
            })
        },
    )
    .await?;

    wait_until(
        Duration::from_secs(10),
        "ephemeral Bot auto-close after Idle",
        || async {
            if let Some(rec) = h.admin.bots().get(&spawned_id).await? {
                assert!(
                    !rec.policy.in_roster,
                    "ephemeral Bot must have in_roster=false"
                );
                if rec.status == BotStatus::Closed {
                    return Ok(Some(()));
                }
            }
            Ok(None)
        },
    )
    .await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_5_idle_gating_misfire_run_once_and_circuit_breaker() -> TestResult {
    let tmp = tempdir()?;
    let past_ms = now_ms() - 120_000;

    let overdue_job = JobRecord {
        id: "job_0000000000m1".to_owned(),
        owner_scope: OWNER_SCOPE_USER.to_owned(),
        created_by_actor: "foreground".to_owned(),
        key: Some("overdue-once".to_owned()),
        title: "Overdue startup catch-up".to_owned(),
        status: JobStatus::Active,
        pause_reason: None,
        managed_by: None,
        trigger: TriggerSpec::At { at_ms: past_ms },
        target: TargetSpec::Foreground {
            prompt: "Catch up once after downtime".to_owned(),
        },
        priority: Priority::Normal,
        quiet_policy: Some(QuietPolicy::Bypass),
        overlap_policy: OverlapPolicy::Queue,
        misfire_policy: MisfirePolicy::RunOnce,
        tags: vec![],
        metadata: Map::new(),
        max_runs: None,
        expires_at_ms: None,
        next_fire_at_ms: Some(past_ms),
        next_fire_at: None,
        next_fire_in_secs: None,
        pending_coalesce: false,
        pending_delivery: None,
        active_ephemeral_bot_id: None,
        run_count: 0,
        consecutive_failures: 0,
        last_fired_at_ms: None,
        created_at_ms: past_ms - 10_000,
        updated_at_ms: past_ms - 10_000,
    };

    let failing_job = JobRecord {
        id: "job_0000000000cb".to_owned(),
        owner_scope: OWNER_SCOPE_USER.to_owned(),
        created_by_actor: "foreground".to_owned(),
        key: Some("broken-bot-job".to_owned()),
        title: "Broken Bot target".to_owned(),
        status: JobStatus::Active,
        pause_reason: None,
        managed_by: None,
        trigger: TriggerSpec::Every {
            interval_secs: 60,
            jitter_secs: None,
        },
        target: TargetSpec::Bot {
            bot_id: BotId::new("bot_missing_cb")?,
            prompt: "Will fail bot.talk".to_owned(),
            on_bot_close: OnBotClose::Pause,
        },
        priority: Priority::Normal,
        quiet_policy: None,
        overlap_policy: OverlapPolicy::Skip,
        misfire_policy: MisfirePolicy::SkipStale,
        tags: vec![],
        metadata: Map::new(),
        max_runs: None,
        expires_at_ms: None,
        next_fire_at_ms: Some(now_ms() + 3_600_000),
        next_fire_at: None,
        next_fire_in_secs: None,
        pending_coalesce: false,
        pending_delivery: None,
        active_ephemeral_bot_id: None,
        run_count: 0,
        consecutive_failures: 0,
        last_fired_at_ms: None,
        created_at_ms: past_ms,
        updated_at_ms: past_ms,
    };

    let stale_eph_job = JobRecord {
        id: "job_0000000000ep".to_owned(),
        owner_scope: OWNER_SCOPE_USER.to_owned(),
        created_by_actor: "foreground".to_owned(),
        key: Some("stale-eph".to_owned()),
        title: "Stale ephemeral lock".to_owned(),
        status: JobStatus::Active,
        pause_reason: None,
        managed_by: None,
        trigger: TriggerSpec::Every {
            interval_secs: 3600,
            jitter_secs: None,
        },
        target: TargetSpec::EphemeralBot {
            name: "stale".to_owned(),
            role: "test".to_owned(),
            instructions: None,
            prompt: "test".to_owned(),
            groups: None,
            skills: None,
        },
        priority: Priority::Normal,
        quiet_policy: None,
        overlap_policy: OverlapPolicy::Skip,
        misfire_policy: MisfirePolicy::SkipStale,
        tags: vec![],
        metadata: Map::new(),
        max_runs: None,
        expires_at_ms: None,
        next_fire_at_ms: Some(now_ms() + 3_600_000),
        next_fire_at: None,
        next_fire_in_secs: None,
        pending_coalesce: false,
        pending_delivery: None,
        active_ephemeral_bot_id: Some(BotId::new("bot_gone_before_restart")?),
        run_count: 0,
        consecutive_failures: 0,
        last_fired_at_ms: None,
        created_at_ms: past_ms,
        updated_at_ms: past_ms,
    };

    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        circuit_breaker_threshold: 2,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(
        tmp.path(),
        cfg,
        vec![overdue_job, failing_job, stale_eph_job],
        vec![],
    )
    .await?;

    // 1. Startup reconciliation cleared `active_ephemeral_bot_id` for the vanished Bot!
    let eph = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_0000000000ep".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert!(
        eph.job.active_ephemeral_bot_id.is_none(),
        "startup reconciliation must clear stale active_ephemeral_bot_id"
    );

    // 2. Overdue job fires once with `delayed_by` annotation, and does NOT record external activity!
    let _ = h.wait_fg_turns(1).await?;
    let seen_misfire = h.oracle.take_seen();
    assert!(
        seen_misfire.iter().any(
            |(_, u, _)| u.contains("Catch up once after downtime") && u.contains("delayed_by:")
        ),
        "misfire=run_once must fire once with delayed_by"
    );
    let status_after_sched_turn = h.admin.scheduler_status().await?;
    assert!(
        status_after_sched_turn
            .last_external_fg_activity_ms
            .is_none(),
        "scheduler-triggered Foreground turn must NOT count as external user activity"
    );

    // 3. Resuming a job targeting a missing/closed Bot is rejected; manually triggering it twice
    //    still trips `circuit_breaker_threshold = 2` (`circuit_open`) and surfaces Zone 3A ALERT!
    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some("job_0000000000cb".to_owned()),
                paused: Some(false),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "resuming a job whose target Bot does not exist must be rejected"
    );
    for _ in 0..2 {
        let resp = h
            .admin
            .scheduler_job_trigger(&JobTriggerRequest {
                job_id: Some("job_0000000000cb".to_owned()),
                ..JobTriggerRequest::default()
            })
            .await?;
        assert_eq!(
            resp.run.as_ref().map(|r| r.outcome),
            Some(RunOutcome::Failed)
        );
    }
    let broken = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_0000000000cb".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(broken.job.status, JobStatus::Paused);
    assert_eq!(broken.job.pause_reason.as_deref(), Some("circuit_open"));

    // Real user turn surfaces `ALERT paused(circuit_open)` AND commits `last_external_fg_activity_ms`!
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("real user message")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let _ = h.wait_fg_turns(2).await?;
    let seen_alert = h.oracle.take_seen();
    assert!(
        seen_alert.iter().any(|(s, u, _)| {
            let all = format!("{s}\n{u}");
            all.contains("ALERT paused(circuit_open)") && all.contains("Broken Bot target")
        }),
        "circuit_open job must surface alert in Zone 3A"
    );
    // Wait for TurnFinished signal to commit `last_external_fg_activity_ms`.
    wait_until(
        Duration::from_secs(10),
        "real user turn to record last_external_fg_activity_ms",
        || async {
            Ok(h.admin
                .scheduler_status()
                .await?
                .last_external_fg_activity_ms
                .is_some()
                .then_some(()))
        },
    )
    .await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_6_default_on_managed_heartbeat_idle_skip_hot_reload_and_dry_run() -> TestResult {
    let tmp = tempdir()?;
    let ten_days_ago = now_ms() - 10 * 86_400_000;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("Asia/Shanghai".to_owned()),
        heartbeat_enabled: true,
        heartbeat_skip_if_idle_days: 7,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(
        tmp.path(),
        cfg,
        vec![],
        vec![("last_external_fg_activity_ms", ten_days_ago.to_string())],
    )
    .await?;

    let status = h.admin.scheduler_status().await?;
    assert!(status.heartbeat.enabled);
    assert!(status.heartbeat.job_id.is_some());
    assert_eq!(status.timezone, "Asia/Shanghai");

    let hb_detail = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            key: Some(HEARTBEAT_JOB_KEY.to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(
        hb_detail.job.managed_by.as_deref(),
        Some(HEARTBEAT_MANAGED_BY)
    );
    assert_eq!(hb_detail.job.priority, Priority::Low);
    assert_eq!(hb_detail.job.quiet_policy, Some(QuietPolicy::RunSilent));

    // Tampering via update or cancel is REJECTED!
    assert!(
        h.admin
            .scheduler_job_cancel(&JobCancelRequest {
                job_id: Some(hb_detail.job.id.clone()),
                ..JobCancelRequest::default()
            })
            .await
            .is_err()
    );
    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some(hb_detail.job.id.clone()),
                title: Some("tampered".to_owned()),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err()
    );

    // Dry-run renders the full 5-step triage prompt + live situational counters with zero dispatch!
    let dry = h
        .admin
        .scheduler_job_trigger(&JobTriggerRequest {
            key: Some(HEARTBEAT_JOB_KEY.to_owned()),
            dry_run: true,
            ..JobTriggerRequest::default()
        })
        .await?;
    assert!(dry.dry_run && dry.run.is_none());
    assert!(dry.rendered_payload.contains("five-step triage discipline"));
    assert!(dry.rendered_payload.contains("active_bots:"));
    assert!(dry.rendered_payload.contains("upcoming_48h:"));

    // Hot reload disabling Heartbeat cancels `system:heartbeat`; re-enabling restores it!
    let mut vals_off = BTreeMap::new();
    vals_off.insert("heartbeat_enabled".to_owned(), json!(false));
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "scheduler".to_owned(),
            schema_version: 1,
            revision: 2,
            values: vals_off,
            secrets: BTreeMap::new(),
        }))
        .await;
    let status_off = h.admin.scheduler_status().await?;
    assert!(!status_off.heartbeat.enabled);
    assert!(status_off.heartbeat.job_id.is_none());

    let mut vals_on = BTreeMap::new();
    vals_on.insert("heartbeat_enabled".to_owned(), json!(true));
    vals_on.insert("heartbeat_cron".to_owned(), json!("0 10 * * *"));
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "scheduler".to_owned(),
            schema_version: 1,
            revision: 3,
            values: vals_on,
            secrets: BTreeMap::new(),
        }))
        .await;
    let status_on = h.admin.scheduler_status().await?;
    assert!(status_on.heartbeat.enabled);
    assert_eq!(status_on.heartbeat.cron, "0 10 * * *");
    assert!(status_on.heartbeat.job_id.is_some());

    // Simulate due Heartbeat tick while user has been inactive for 10 days (> 7d cutoff)
    // -> must short-circuit with `SkippedIdleInactive` and 0 LLM turns!
    let hb_id = status_on
        .heartbeat
        .job_id
        .as_deref()
        .ok_or("heartbeat job_id must be present")?;
    let mut hb_job = h
        .store
        .get_job(hb_id)
        .await?
        .ok_or("heartbeat job record must exist")?;
    hb_job.next_fire_at_ms = Some(now_ms() - 100);
    h.store.update_job(hb_job.clone()).await?;
    // Trigger config reload or wait up to 2s? Wait: let's re-send the exact config revision with
    // same cron? Better: update an arbitrary non-managed job or nudge loop by creating & cancelling
    // a throwaway job so `wake_notify` wakes immediately!
    let _ = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Nudge".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(300_000), // > 48h so Heartbeat idle-skip still applies!
            },
            target: TargetSpec::Signal {
                slug: "nudge".to_owned(),
                data: json!({}),
            },
            key: Some("nudge".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    wait_until(
        Duration::from_secs(10),
        "Heartbeat past heartbeat_skip_if_idle_days to record SkippedIdleInactive",
        || async {
            let runs = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(hb_job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            Ok(runs
                .runs
                .iter()
                .any(|r| r.outcome == RunOutcome::SkippedIdleInactive)
                .then_some(()))
        },
    )
    .await?;
    assert_eq!(
        h.oracle.seen_count(),
        0,
        "idle-skipped Heartbeat must use 0 LLM tokens"
    );

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_7_client_api_cross_device_keys_and_sibling_extension_isolation() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("Asia/Shanghai".to_owned()),
        heartbeat_enabled: true,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    let probe = h.admin.scheduler_test_config().await?;
    assert!(probe.ok);
    assert_eq!(probe.effective_timezone, "Asia/Shanghai");

    let preview = h
        .admin
        .scheduler_job_preview(&JobPreviewRequest {
            trigger: TriggerInput::Cron {
                expr: "0 2 * * *".to_owned(),
                tz: Some("Asia/Shanghai".to_owned()),
            },
            target_kind: Some("foreground".to_owned()),
            quiet_policy: Some(QuietPolicy::Defer),
            count: Some(3),
        })
        .await?;
    assert!(preview.valid);
    assert_eq!(preview.upcoming_fires.len(), 3);
    assert!(preview.upcoming_fires.iter().all(|f| f.quiet_deferred));

    // Cross-device `"user"` scope sharing: Control creates `key = "shared-key"`,
    // Foreground updates and cancels it via the exact same `key`!
    let created = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Shared calendar event".to_owned(),
            trigger: TriggerInput::Cron {
                expr: "0 10 * * *".to_owned(),
                tz: None,
            },
            target: TargetSpec::Foreground {
                prompt: "Original prompt".to_owned(),
            },
            key: Some("shared-key".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec!["sync".to_owned()],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    assert_eq!(created.job.owner_scope, OWNER_SCOPE_USER);

    h.oracle.push_turn(vec![CapabilityCall::new(
        "u1",
        h.fg_tool(TOOL_JOBS_UPDATE),
        json!({
            "key": "shared-key",
            "title": "Updated from Foreground"
        }),
    )]);
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("update shared-key")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let evs = h.wait_fg_turns(2).await?;
    let (err_u, out_u) = find_cap_result(&evs, "u1").ok_or("missing u1 result")?;
    assert!(
        !err_u,
        "Foreground must update Control-created user key: {out_u}"
    );

    let cal = h
        .admin
        .scheduler_calendar(&CalendarRequest {
            from_ms: Some(now_ms()),
            to_ms: Some(now_ms() + 3 * 86_400_000),
            ..CalendarRequest::default()
        })
        .await?;
    assert!(
        cal.occurrences
            .iter()
            .any(|o| o.title == "Updated from Foreground")
    );

    // Regression: hourly Foreground job with quiet_policy=defer over 24h across 23:00-08:00
    // produces at most ONE quiet-deferred 08:00 occurrence per night (never stacked duplicates).
    let hourly = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Hourly quiet check".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 3600,
                jitter_secs: None,
            },
            target: TargetSpec::Foreground {
                prompt: "ping".to_owned(),
            },
            key: Some("hourly-quiet-regression".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Defer),
            overlap_policy: None,
            misfire_policy: None,
            tags: vec!["hourly-cal".to_owned()],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let noon_shanghai_ms = ((now_ms() / 86_400_000) + 2) * 86_400_000 + 4 * 3_600_000;
    let hourly_cal = h
        .admin
        .scheduler_calendar(&CalendarRequest {
            from_ms: Some(noon_shanghai_ms),
            to_ms: Some(noon_shanghai_ms + 86_400_000),
            tag: Some("hourly-cal".to_owned()),
            include_managed: false,
            ..CalendarRequest::default()
        })
        .await?;
    let deferred_count = hourly_cal
        .occurrences
        .iter()
        .filter(|o| o.quiet_deferred)
        .count();
    assert_eq!(
        deferred_count, 1,
        "hourly Foreground job over a daytime-to-daytime 24h window must produce exactly one quiet-deferred 08:00 occurrence"
    );
    h.admin
        .scheduler_job_cancel(&JobCancelRequest {
            job_id: Some(hourly.job.id),
            ..JobCancelRequest::default()
        })
        .await?;

    let md_export = h
        .admin
        .scheduler_export(&SchedulerExportRequest {
            format: ExportFormat::Markdown,
            include_managed: true,
            include_terminal: false,
        })
        .await?;
    assert!(
        md_export
            .markdown
            .as_deref()
            .is_some_and(|m| m.contains("Updated from Foreground"))
    );

    let stats = h
        .admin
        .scheduler_stats(&SchedulerStatsRequest {
            window: Some("7d".to_owned()),
        })
        .await?;
    assert_eq!(stats.window, "7d");

    // Sibling extension (`Actor::Extension { id: "peer" }`) isolation & anti-privilege-laundering!
    let mut peer_perms = ExtensionPermissions::minimal(ExtensionId::new("peer")?);
    peer_perms.control_call.insert("scheduler.*".to_owned());
    let peer_token = "tok_ext_peer_e2e";
    h.kernel
        .gateway()
        .set_memory_token(peer_token, TokenPolicy::extension(peer_perms))?;
    let peer = OMachineClient::new(ClientConfig::new(&h.endpoint, peer_token))?;

    let peer_sig = peer
        .scheduler_job_create(&JobCreateRequest {
            title: "Peer hourly tick".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 3600,
                jitter_secs: None,
            },
            target: TargetSpec::Signal {
                slug: "peer_tick".to_owned(),
                data: json!({ "src": "peer" }),
            },
            key: Some("tick".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    assert_eq!(peer_sig.job.owner_scope, "ext:peer");

    // Sibling extension CANNOT launder `bot_control` via `ephemeral_bot` or `bot` targets!
    assert!(
        peer.scheduler_job_create(&JobCreateRequest {
            title: "Launder attempt".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(60),
            },
            target: TargetSpec::EphemeralBot {
                name: "evil".to_owned(),
                role: "should fail".to_owned(),
                instructions: None,
                prompt: "nope".to_owned(),
                groups: None,
                skills: None,
            },
            key: None,
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await
        .is_err()
    );

    // Sibling extension CANNOT inspect or cancel `"user"` jobs!
    assert!(
        peer.scheduler_job_get(&JobGetRequest {
            job_id: Some(created.job.id.clone()),
            ..JobGetRequest::default()
        })
        .await
        .is_err()
    );
    assert!(
        peer.scheduler_job_cancel(&JobCancelRequest {
            job_id: Some(created.job.id.clone()),
            ..JobCancelRequest::default()
        })
        .await
        .is_err()
    );

    let peer_list = peer.scheduler_job_list(&JobListRequest::default()).await?;
    assert_eq!(peer_list.jobs.len(), 1);
    assert_eq!(peer_list.jobs[0].owner_scope, "ext:peer");

    // Sibling extension `scheduler.status` scopes `next_job` strictly to `ext:peer` and omits user activity.
    let peer_status = peer.scheduler_status().await?;
    assert_eq!(
        peer_status.next_job.as_ref().map(|j| j.title.as_str()),
        Some("Peer hourly tick")
    );
    assert!(peer_status.last_external_fg_activity_ms.is_none());

    let trig = peer
        .scheduler_job_trigger(&JobTriggerRequest {
            job_id: Some(peer_sig.job.id.clone()),
            ..JobTriggerRequest::default()
        })
        .await?;
    let run_id = trig.run.ok_or("expected run recorded")?.run_id;
    let got_run = peer
        .scheduler_run_get(&RunGetRequest {
            run_id: run_id.clone(),
        })
        .await?;
    assert_eq!(got_run.run.run_id, run_id);

    // Foreground cancels `shared-key`!
    h.oracle.push_turn(vec![CapabilityCall::new(
        "c9",
        h.fg_tool(TOOL_JOBS_CANCEL),
        json!({ "key": "shared-key" }),
    )]);
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("cancel shared-key")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let evs2 = h.wait_fg_turns(4).await?;
    let (err_c, _) = find_cap_result(&evs2, "c9").ok_or("missing c9 result")?;
    assert!(!err_c);

    let batch = h
        .admin
        .scheduler_job_cancel_batch(&JobCancelBatchRequest {
            owner_scope: Some("ext:peer".to_owned()),
            ..JobCancelBatchRequest::default()
        })
        .await?;
    assert_eq!(batch.cancelled, 1);

    h.shutdown().await;
    Ok(())
}

/// Scenario 8 (ADR 0019 alignment): kernel precompiled JSON Schema validation rejects nested
/// `trigger` and `target` field typos with self-correcting `"did you mean"` hints before calling
/// `oms-ext-scheduler`, and surfaces semantic `[not_found]` errors without legacy wrapping.
fn build_invalid_flat_scheduler_calls(h: &SchedulerHarness) -> Vec<CapabilityCall> {
    vec![
        CapabilityCall::new(
            "bad_trigger_typo",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({ "title": "Typo in trigger", "after_sec": 30, "prompt": "check" }),
        ),
        CapabilityCall::new(
            "bad_prompt_typo",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({ "title": "Typo in prompt", "after_secs": 30, "promtp": "check" }),
        ),
        CapabilityCall::new(
            "conflict_triggers",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({ "title": "Two triggers", "after_secs": 30, "cron": "0 9 * * *", "prompt": "check" }),
        ),
        CapabilityCall::new(
            "tz_without_cron",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({ "title": "Orphan tz", "after_secs": 30, "tz": "Asia/Shanghai", "prompt": "check" }),
        ),
        CapabilityCall::new(
            "conflict_targets",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Two targets",
                "after_secs": 30,
                "prompt": "check",
                "bot_id": "bot_1",
                "ephemeral_bot": { "name": "tmp", "role": "helper" }
            }),
        ),
        CapabilityCall::new(
            "recurring_signal_timeout",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Bad recurring timeout",
                "after_secs": 30,
                "on_signal": { "pattern": "ci.*", "one_shot": false },
                "prompt": "check"
            }),
        ),
        CapabilityCall::new(
            "missing_cancel",
            h.fg_tool(TOOL_JOBS_CANCEL),
            json!({ "key": "does-not-exist" }),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_8_semantic_capability_errors_and_strict_nested_schemas() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    h.oracle.push_turn(build_invalid_flat_scheduler_calls(&h));
    h.oracle.push_turn(Vec::new());

    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("verify semantic scheduler errors")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let evs = h.wait_fg_turns(2).await?;

    let expected_errors = [
        (
            "bad_trigger_typo",
            "[invalid_arguments]",
            "did you mean 'after_secs'",
        ),
        (
            "bad_prompt_typo",
            "[invalid_arguments]",
            "did you mean 'prompt'",
        ),
        (
            "conflict_triggers",
            "[invalid_argument]",
            "specify only one trigger mode",
        ),
        (
            "tz_without_cron",
            "[invalid_argument]",
            "'tz' is only valid together with 'cron'",
        ),
        (
            "conflict_targets",
            "[invalid_argument]",
            "at most one of 'bot_id' or 'ephemeral_bot'",
        ),
        (
            "recurring_signal_timeout",
            "[invalid_argument]",
            "on_signal.one_shot",
        ),
        ("missing_cancel", "[not_found]", ""),
    ];
    for (cid, prefix, needle) in expected_errors {
        let (is_err, out) = find_cap_result(&evs, cid).ok_or_else(|| format!("missing {cid}"))?;
        assert!(
            is_err && out.starts_with(prefix) && out.contains(needle),
            "expected '{prefix}' containing '{needle}' for {cid}, got: {out}"
        );
    }

    let listed = h
        .admin
        .scheduler_job_list(&JobListRequest::default())
        .await?;
    assert_eq!(listed.jobs, Vec::new());

    h.shutdown().await;
    Ok(())
}

fn build_flat_create_calls(h: &SchedulerHarness, bot_id: &proto::BotId) -> Vec<CapabilityCall> {
    vec![
        CapabilityCall::new(
            "c_every_bot",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Poll builds",
                "key": "poll-builds",
                "every_secs": 30,
                "bot_id": bot_id,
                "prompt": "Check CI status",
                "max_runs": 3
            }),
        ),
        CapabilityCall::new(
            "c_idle_eph",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Idle cleanup",
                "key": "idle-cleanup",
                "idle_secs": 60,
                "ephemeral_bot": { "name": "cleaner", "role": "Tidies notes" },
                "prompt": "Summarize recent notes"
            }),
        ),
        CapabilityCall::new(
            "c_signal_race",
            h.fg_tool(TOOL_JOBS_CREATE),
            json!({
                "title": "Wait auth",
                "key": "wait-auth",
                "after_secs": 120,
                "on_signal": { "pattern": "auth.completed" },
                "prompt": "Continue after login"
            }),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_11_flat_create_update_all_triggers_targets_and_nullable_clear() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        min_interval_secs: 10,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("sched-worker", "Checks builds"),
        )
        .await?;

    h.oracle.push_turn(build_flat_create_calls(&h, &bot.id));
    h.oracle.push_turn(vec![CapabilityCall::new(
        "u_flat",
        h.fg_tool(TOOL_JOBS_UPDATE),
        json!({
            "key": "poll-builds",
            "cron": "0 9 * * *",
            "tz": "Asia/Shanghai",
            "prompt": "Daily CI summary",
            "max_runs": null
        }),
    )]);
    h.oracle.push_turn(Vec::new());

    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("create and update flat jobs")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let evs = h.wait_fg_turns(3).await?;
    for cid in ["c_every_bot", "c_idle_eph", "c_signal_race", "u_flat"] {
        let (is_err, out) = find_cap_result(&evs, cid).ok_or_else(|| format!("missing {cid}"))?;
        assert!(!is_err, "{cid} failed: {out}");
    }

    let updated = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            key: Some("poll-builds".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(updated.job.max_runs, None);
    assert_eq!(
        updated.job.trigger,
        TriggerSpec::Cron {
            expr: "0 9 * * *".to_owned(),
            tz: "Asia/Shanghai".to_owned(),
        }
    );
    assert!(matches!(
        &updated.job.target,
        TargetSpec::Bot { bot_id, prompt, .. } if bot_id == &bot.id && prompt == "Daily CI summary"
    ));

    let sig_job = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            key: Some("wait-auth".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert!(matches!(
        sig_job.job.trigger,
        TriggerSpec::Signal { ref pattern, one_shot: true, timeout_at_ms: Some(_), .. }
            if pattern == "auth.completed"
    ));

    h.shutdown().await;
    Ok(())
}

fn seed_custom_source_job(
    id: &str,
    title: &str,
    next_fire_at_ms: i64,
    target: TargetSpec,
) -> JobRecord {
    JobRecord {
        id: id.to_owned(),
        owner_scope: OWNER_SCOPE_USER.to_owned(),
        created_by_actor: "foreground".to_owned(),
        key: Some(format!("custom-{id}")),
        title: title.to_owned(),
        status: JobStatus::Active,
        pause_reason: None,
        managed_by: None,
        trigger: TriggerSpec::At {
            at_ms: next_fire_at_ms,
        },
        target,
        priority: Priority::Normal,
        quiet_policy: Some(QuietPolicy::Bypass),
        overlap_policy: OverlapPolicy::Queue,
        misfire_policy: MisfirePolicy::RunOnce,
        tags: vec![],
        metadata: Map::new(),
        max_runs: None,
        expires_at_ms: None,
        next_fire_at_ms: Some(next_fire_at_ms),
        next_fire_at: None,
        next_fire_in_secs: None,
        pending_coalesce: false,
        pending_delivery: None,
        active_ephemeral_bot_id: None,
        run_count: 0,
        consecutive_failures: 0,
        last_fired_at_ms: None,
        created_at_ms: next_fire_at_ms - 10_000,
        updated_at_ms: next_fire_at_ms - 10_000,
    }
}

fn seed_custom_source_suite(now: i64) -> Vec<JobRecord> {
    let mut seed_jobs: Vec<JobRecord> = (0..6)
        .map(|idx| {
            seed_custom_source_job(
                &format!("job_custom_fg_{idx}"),
                &format!("Future task {idx}"),
                now + 3_600_000 + idx * 60_000,
                TargetSpec::Foreground {
                    prompt: format!("Run task {idx}"),
                },
            )
        })
        .collect();
    seed_jobs.push(seed_custom_source_job(
        "job_custom_bot_0",
        "Custom source bot wake",
        now - 1_000,
        TargetSpec::EphemeralBot {
            name: "custom-wake".to_owned(),
            role: "Verify attribution".to_owned(),
            instructions: None,
            prompt: "Report custom source status".to_owned(),
            groups: None,
            skills: None,
        },
    ));
    seed_jobs
}

/// Scenario 9 (ADR 0021 / Spec 0022): a custom `SourceId` (`ext:scheduler-work`) links
/// `# Capability Group Instructions` into Foreground's static prompt, renders exact wire names in
/// `<scheduler_context>` overflow hints, links managed Heartbeat prompts without cross-extension
/// hardcodes, and attributes fired Bot wakeups to the active `SourceId`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_9_custom_source_id_links_awareness_heartbeat_and_bot_wakeup_cleanly() -> TestResult
{
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: true,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start_with_extension_id(
        tmp.path(),
        Some("scheduler-work"),
        cfg,
        seed_custom_source_suite(now_ms()),
        vec![],
    )
    .await?;

    // Wait for the overdue ephemeral Bot job to fire and check its recorded prompt.
    let bot_user = wait_until(
        Duration::from_secs(10),
        "fired ephemeral Bot wakeup prompt",
        || async {
            Ok(h.oracle
                .seen_snapshot()
                .into_iter()
                .find(|(_, u, _)| u.contains("Report custom source status"))
                .map(|(_, user, _)| user))
        },
    )
    .await?;
    h.oracle.take_seen();
    assert!(
        bot_user.contains("[source: ext:scheduler-work]")
            && !bot_user.contains("[source: ext:scheduler]"),
        "Bot wakeup note must reference active SourceId: {bot_user}"
    );

    // Trigger one Foreground turn and verify linked static instructions + `<scheduler_context>`.
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("check custom scheduler context")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let _ = h.wait_fg_turns(1).await?;
    let seen = h.oracle.take_seen();
    let (fg_sys, fg_user, _) = seen
        .iter()
        .find(|(_, u, _)| u.contains("check custom scheduler context"))
        .ok_or("missing recorded foreground turn")?;

    let expected_create = h.fg_tool(TOOL_JOBS_CREATE);
    let expected_list = h.fg_tool(TOOL_JOBS_LIST);
    assert!(
        fg_sys.contains("# Capability Group Instructions") && fg_sys.contains(&expected_create),
        "Foreground static system prompt must include linked instructions with '{expected_create}': {fg_sys}"
    );
    assert!(
        fg_user.contains(&expected_list) && !fg_user.contains("ext_scheduler_jobs__list"),
        "<scheduler_context> overflow hint must use '{expected_list}': {fg_user}"
    );

    // Managed Heartbeat persisted in SQLite links `{{tool:create}}` to `ext_scheduler-work_jobs__create`
    // and contains zero cross-extension hardcodes.
    let hb = h
        .store
        .get_live_job_by_key(om_ext_scheduler::OWNER_SCOPE_SYSTEM, HEARTBEAT_JOB_KEY)
        .await?
        .ok_or("missing managed Heartbeat job")?;
    let TargetSpec::Foreground { prompt: hb_prompt } = hb.target else {
        return Err("expected Foreground Heartbeat target".into());
    };
    assert!(
        hb_prompt.contains(&expected_create) && !hb_prompt.contains("ext_scheduler_jobs__create"),
        "unexpected Heartbeat prompt: {hb_prompt}"
    );

    h.shutdown().await;
    Ok(())
}

async fn poll_fg_scheduler_context(
    h: &SchedulerHarness,
    turns_seen: &mut usize,
    label: &str,
    predicate: impl Fn(&str) -> bool,
) -> Result<String, Box<dyn Error>> {
    let turns = AtomicUsize::new(*turns_seen);
    let attempt = AtomicUsize::new(0);
    let result = wait_until(Duration::from_secs(10), label, || async {
        h.oracle.push_turn(Vec::new());
        let n = attempt.fetch_add(1, Ordering::Relaxed);
        let marker = format!("{label} #{n}");
        h.admin
            .timeline()
            .submit(&TimelineSubmitRequest {
                parts: vec![Part::text(marker.clone())],
                priority: Priority::Normal,
                source_kind: Some("cli".to_owned()),
                source_id: None,
                idempotency_key: None,
                reply_to: None,
                meta: Map::new(),
            })
            .await?;
        let expected_turns = turns.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = h.wait_fg_turns(expected_turns).await?;
        let seen = h.oracle.take_seen();
        if let Some((_, user, _)) = seen.into_iter().find(|(_, u, _)| u.contains(&marker))
            && predicate(&user)
        {
            return Ok(Some(user));
        }
        Ok(None)
    })
    .await;
    *turns_seen = turns.load(Ordering::Relaxed);
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_10_live_custom_signal_discovery_surfaces_in_scheduler_context() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // Connect a peer extension declaring two watchable custom signals; Kernel emits
    // `Signal::RuntimeChanged { kind: Signals }` and scheduler refreshes via `signal.list`.
    let peer_id = ExtensionId::new("ci")?;
    let mut peer_perms = ExtensionPermissions::minimal(peer_id.clone());
    peer_perms.signal_emit.insert("ci".to_owned());
    h.kernel
        .gateway()
        .set_memory_token("tok_peer_ci", TokenPolicy::extension(peer_perms))?;
    let peer_reg =
        proto::wire::ExtensionRegistration::new(Source::new(peer_id.source_id(), "extension"))
            .with_signal_specs(vec![
                proto::signal::SignalSpec::new("ci.build.finished")
                    .with_description("Emitted when a CI pipeline completes"),
                proto::signal::SignalSpec::new("ci.deploy.completed")
                    .with_description("Emitted when a deployment finishes"),
            ]);
    let (peer_session, _peer_rx, _) = h
        .kernel
        .gateway()
        .connect_extension("tok_peer_ci", peer_reg)
        .await?;

    wait_until(
        Duration::from_secs(10),
        "peer signal specs visible in gateway",
        || async {
            let specs = h.admin.signals().list().await?;
            let registered = specs.iter().any(|s| s.name == "ci.build.finished")
                && specs.iter().any(|s| s.name == "ci.deploy.completed");
            Ok(registered.then_some(()))
        },
    )
    .await?;

    let mut turns_seen = 0;
    let user_ctx = poll_fg_scheduler_context(&h, &mut turns_seen, "live-signals", |u| {
        u.contains("Watchable custom signals:")
    })
    .await?;
    assert!(
        user_ctx.contains("Watchable custom signals: ci.build.finished, ci.deploy.completed")
            && !user_ctx.contains("scheduler.run.fired"),
        "scheduler must list external watchable signals and exclude scheduler.*: {user_ctx}"
    );

    // Dropping the peer extension removes its signal specs and clears the line cleanly.
    drop(peer_session);
    wait_until(
        Duration::from_secs(10),
        "peer signal specs removed from gateway",
        || async {
            let specs = h.admin.signals().list().await?;
            Ok(specs
                .iter()
                .all(|s| s.name != "ci.build.finished")
                .then_some(()))
        },
    )
    .await?;
    let _ = poll_fg_scheduler_context(&h, &mut turns_seen, "cleared-signals", |u| {
        !u.contains("Watchable custom signals:")
    })
    .await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_12_hardening_timezone_flag_startup_gate_and_first_boot_idle_cutoff() -> TestResult
{
    // 1. Before `on_registered` completes, `run_loop` stays gated (`connected_and_reconciled == false`)
    //    and never dispatches overdue jobs prematurely.
    let gate_tmp = tempdir()?;
    let gate_store =
        Arc::new(SqliteSchedulerStore::open(gate_tmp.path().join("scheduler.db")).await?);
    let due_job = seed_custom_source_job(
        "job_gate_due_01",
        "Must wait for connect gate",
        now_ms() - 500,
        TargetSpec::Signal {
            slug: "gate_check".to_owned(),
            data: json!({}),
        },
    );
    gate_store.upsert_job(due_job, None).await?;
    let dummy_client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:9", "tok_unused"))?;
    let gate_mgr = SchedulerManager::spawn(
        Arc::clone(&gate_store) as Arc<dyn om_ext_scheduler::SchedulerStore>,
        dummy_client,
        SourceId::new("ext:scheduler")?,
        SchedulerRuntimeConfig {
            default_timezone: Some("UTC".to_owned()),
            heartbeat_enabled: false,
            ..SchedulerRuntimeConfig::default()
        },
    )
    .await?;
    // `SchedulerManager::spawn` awaits run_loop startup; apply two config snapshots (signaling
    // `wake_notify` and executing serialized SQLite roundtrips) before cleanly joining run_loop.
    let mut gate_vals = BTreeMap::new();
    gate_vals.insert("heartbeat_enabled".to_owned(), json!(false));
    for rev in 1..=2 {
        gate_mgr
            .on_config_changed(Arc::new(ExtensionConfigSnapshot {
                extension_id: "scheduler".to_owned(),
                schema_version: 1,
                revision: rev,
                values: gate_vals.clone(),
                secrets: BTreeMap::new(),
            }))
            .await;
    }
    let stored_before_shutdown = gate_store
        .get_job("job_gate_due_01")
        .await?
        .ok_or("expected seeded gate job")?;
    assert_eq!(stored_before_shutdown.run_count, 0);
    gate_mgr.shutdown().await;
    drop(gate_mgr);
    let pre_runs = gate_store.list_runs(&RunListRequest::default()).await?;
    assert!(
        pre_runs.runs.is_empty(),
        "run_loop must not fire jobs before connect + reconciliation completes"
    );
    if let Ok(owned) = Arc::try_unwrap(gate_store) {
        let _ = owned.close().await;
    }

    // 2. Unconfigured timezone reports `timezone_configured == false`, and `first_boot_ms`
    //    serves as inactivity cutoff baseline on untouched installs.
    let tmp = tempdir()?;
    let ten_days_ago = now_ms() - 10 * 86_400_000;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: None,
        heartbeat_enabled: true,
        heartbeat_skip_if_idle_days: 7,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(
        tmp.path(),
        cfg,
        vec![],
        vec![("first_boot_ms", ten_days_ago.to_string())],
    )
    .await?;

    let status = h.admin.scheduler_status().await?;
    assert!(!status.timezone_configured);
    assert!(status.last_external_fg_activity_ms.is_none());
    let test_cfg = h.admin.scheduler_test_config().await?;
    assert!(!test_cfg.timezone_configured);

    // Due Heartbeat with zero external activity ever recorded (only `first_boot_ms` 10d ago)
    // short-circuits with `SkippedIdleInactive` and 0 LLM turns.
    let hb_id = status
        .heartbeat
        .job_id
        .as_deref()
        .ok_or("expected managed heartbeat job_id")?;
    let mut hb_job = h
        .store
        .get_job(hb_id)
        .await?
        .ok_or("expected managed heartbeat job")?;
    hb_job.next_fire_at_ms = Some(now_ms() - 100);
    h.store.update_job(hb_job).await?;
    let _ = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Nudge loop".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(300_000),
            },
            target: TargetSpec::Signal {
                slug: "nudge_boot".to_owned(),
                data: json!({}),
            },
            key: Some("nudge-boot".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    wait_until(
        Duration::from_secs(10),
        "untouched install past first_boot_ms + heartbeat_skip_if_idle_days to skip Heartbeat",
        || async {
            let runs = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(hb_id.to_owned()),
                    ..RunListRequest::default()
                })
                .await?;
            Ok(runs
                .runs
                .iter()
                .any(|r| r.outcome == RunOutcome::SkippedIdleInactive)
                .then_some(()))
        },
    )
    .await?;
    assert_eq!(h.oracle.seen_count(), 0);

    h.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_13_hardening_wake_policies_quiet_signal_preservation_and_cooldown() -> TestResult
{
    let tmp = tempdir()?;
    let (quiet_hours_start, quiet_hours_end) = always_quiet_window_around(now_ms())?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: true,
        quiet_hours_start,
        quiet_hours_end,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // 1. `ext_scheduler_wake__set` uses `OverlapPolicy::Queue` for `until_signal` and
    //    `OverlapPolicy::Coalesce` for one-shot timers.
    let bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest::new(
            "wake-policy-bot",
            "Checks wake policies",
        ))
        .await?;
    h.oracle.push_turn(vec![
        CapabilityCall::new(
            "w_sig",
            h.bot_tool(TOOL_WAKE_SET),
            json!({
                "key": "sig-wake",
                "title": "Wait for build",
                "after_secs": 3600,
                "until_signal": { "pattern": "demo.build.done" }
            }),
        ),
        CapabilityCall::new(
            "w_tmr",
            h.bot_tool(TOOL_WAKE_SET),
            json!({
                "key": "timer-wake",
                "title": "Timer check",
                "after_secs": 300
            }),
        ),
    ]);
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("schedule both wakes")],
            Priority::Normal,
            None,
        )
        .await?;
    let evs = h.wait_bot_idle(&bot.id, 2).await?;
    for cid in ["w_sig", "w_tmr"] {
        let (is_err, out) = find_cap_result(&evs, cid).ok_or_else(|| format!("missing {cid}"))?;
        assert!(!is_err, "{cid} failed: {out}");
    }
    h.oracle.take_seen();

    let bot_scope = format!("bot:{}", bot.id);
    let sig_wake = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            key: Some("sig-wake".to_owned()),
            owner_scope: Some(bot_scope.clone()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(sig_wake.job.overlap_policy, OverlapPolicy::Queue);
    let timer_wake = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            key: Some("timer-wake".to_owned()),
            owner_scope: Some(bot_scope),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(timer_wake.job.overlap_policy, OverlapPolicy::Coalesce);

    // 2. Quiet-deferred `Signal` jobs preserve `PendingDeliveryContext` (`SignalMatched` + payload)
    //    and recurring `Signal` jobs stamp cooldown on quiet deferral so bursts do not flood runs.
    let once_sig = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Quiet deferred one-shot signal".to_owned(),
            trigger: TriggerInput::Signal {
                pattern: "demo.deploy.ready".to_owned(),
                payload_match: None,
                one_shot: true,
                timeout_secs: Some(3600),
                timeout_at: None,
                cooldown_secs: None,
            },
            target: TargetSpec::Foreground {
                prompt: "Report deploy readiness".to_owned(),
            },
            key: Some("quiet-sig-once".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Defer),
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let recur_sig = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Quiet deferred recurring signal".to_owned(),
            trigger: TriggerInput::Signal {
                pattern: "demo.deploy.ready".to_owned(),
                payload_match: None,
                one_shot: false,
                timeout_secs: None,
                timeout_at: None,
                cooldown_secs: Some(60),
            },
            target: TargetSpec::Foreground {
                prompt: "Recurring deploy check".to_owned(),
            },
            key: Some("quiet-sig-recur".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Defer),
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    let sentinel_sig = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "FIFO sentinel signal".to_owned(),
            trigger: TriggerInput::Signal {
                pattern: "demo.deploy.sentinel".to_owned(),
                payload_match: None,
                one_shot: true,
                timeout_secs: Some(3600),
                timeout_at: None,
                cooldown_secs: None,
            },
            target: TargetSpec::Signal {
                slug: "sentinel_ack".to_owned(),
                data: json!({}),
            },
            key: Some("quiet-sig-sentinel".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;

    // Emit two matching signals back-to-back during quiet hours, followed by a FIFO sentinel
    // signal so completing the sentinel proves `v10` was processed deterministically.
    h.admin
        .signals()
        .emit_simple("demo.deploy.ready", json!({ "release": "v9" }))
        .await?;
    h.admin
        .signals()
        .emit_simple("demo.deploy.ready", json!({ "release": "v10" }))
        .await?;
    h.admin
        .signals()
        .emit_simple("demo.deploy.sentinel", json!({}))
        .await?;

    wait_until(
        Duration::from_secs(10),
        "quiet deferral and FIFO sentinel completion",
        || async {
            let r1 = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(once_sig.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            let r2 = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(recur_sig.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            let r_sentinel = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(sentinel_sig.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            let ready = r1
                .runs
                .iter()
                .any(|r| r.outcome == RunOutcome::DeferredQuiet)
                && r2
                    .runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::DeferredQuiet)
                && r_sentinel
                    .runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::Dispatched);
            Ok(ready.then_some(()))
        },
    )
    .await?;

    // Recurring signal stamped cooldown on quiet deferral, so second burst signal was suppressed.
    let recur_runs = h
        .admin
        .scheduler_run_list(&RunListRequest {
            job_id: Some(recur_sig.job.id.clone()),
            ..RunListRequest::default()
        })
        .await?;
    assert_eq!(
        recur_runs.runs.len(),
        1,
        "recurring signal must stamp cooldown on quiet deferral"
    );

    // One-shot signal persisted `PendingDeliveryContext` (`SignalMatched` + `"v9"` payload).
    let mut persisted_once = h
        .store
        .get_job(&once_sig.job.id)
        .await?
        .ok_or("expected quiet-deferred one-shot signal job")?;
    assert_eq!(
        persisted_once
            .pending_delivery
            .as_ref()
            .map(|p| p.fired_reason),
        Some(FiredReason::SignalMatched)
    );

    // Simulate quiet hours ending and due tick arriving -> must deliver `SignalMatched` with
    // preserved `<trigger_signal_payload>` (never phantom `SignalTimeout`).
    h.oracle.push_turn(Vec::new());
    persisted_once.next_fire_at_ms = Some(now_ms() - 50);
    h.store.update_job(persisted_once).await?;
    let mut vals = BTreeMap::new();
    vals.insert("default_timezone".to_owned(), json!("UTC"));
    vals.insert("quiet_hours_enabled".to_owned(), json!(false));
    vals.insert("heartbeat_enabled".to_owned(), json!(false));
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "scheduler".to_owned(),
            schema_version: 1,
            revision: 2,
            values: vals,
            secrets: BTreeMap::new(),
        }))
        .await;

    let dispatched = wait_until(
        Duration::from_secs(10),
        "quiet-deferred signal to dispatch once quiet ends",
        || async {
            let runs = h
                .admin
                .scheduler_run_list(&RunListRequest {
                    job_id: Some(once_sig.job.id.clone()),
                    ..RunListRequest::default()
                })
                .await?;
            Ok(runs
                .runs
                .into_iter()
                .find(|r| r.outcome == RunOutcome::Dispatched))
        },
    )
    .await?;
    assert_eq!(dispatched.fired_reason, FiredReason::SignalMatched);
    assert!(
        dispatched
            .signal_summary
            .as_ref()
            .is_some_and(|v| v.to_string().contains("\"v9\"")),
        "dispatched signal run must preserve original payload"
    );

    let _ = h.wait_fg_turns(1).await?;
    let seen = h.oracle.take_seen();
    assert!(
        seen.iter().any(|(_, u, _)| {
            u.contains("fired_reason: signal_matched")
                && u.contains("<trigger_signal_payload>")
                && u.contains("\"release\":\"v9\"")
        }),
        "Foreground must receive preserved signal payload after quiet deferral"
    );
    let completed_once = h
        .store
        .get_job(&once_sig.job.id)
        .await?
        .ok_or("expected completed one-shot signal job")?;
    assert_eq!(completed_once.status, JobStatus::Completed);
    assert!(completed_once.pending_delivery.is_none());

    h.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_14_hardening_export_pagination_quiet_tz_resume_guards_and_ephemeral_upsert()
-> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("Asia/Shanghai".to_owned()),
        quiet_hours_enabled: true,
        quiet_hours_start: "23:00".to_owned(),
        quiet_hours_end: "08:00".to_owned(),
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // 1. `preview_job` and `calendar` evaluate quiet hours in server `default_timezone`
    //    (`Asia/Shanghai`) separately from `display_tz` (`America/New_York`): 12:00 NY is
    //    00:00 or 01:00 Shanghai year-round (always inside Shanghai 23:00-08:00 quiet hours).
    let preview = h
        .admin
        .scheduler_job_preview(&JobPreviewRequest {
            trigger: TriggerInput::Cron {
                expr: "0 12 * * *".to_owned(),
                tz: Some("America/New_York".to_owned()),
            },
            target_kind: Some("foreground".to_owned()),
            quiet_policy: Some(QuietPolicy::Defer),
            count: Some(2),
        })
        .await?;
    assert_eq!(preview.timezone, "America/New_York");
    assert_eq!(preview.upcoming_fires.len(), 2);
    assert!(
        preview.upcoming_fires.iter().all(|f| f.quiet_deferred),
        "preview_job must evaluate quiet hours in server default_tz (Asia/Shanghai)"
    );

    let ny_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "NY noon cron".to_owned(),
            trigger: TriggerInput::Cron {
                expr: "0 12 * * *".to_owned(),
                tz: Some("America/New_York".to_owned()),
            },
            target: TargetSpec::Foreground {
                prompt: "Check US noon".to_owned(),
            },
            key: Some("ny-noon".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Defer),
            overlap_policy: None,
            misfire_policy: None,
            tags: vec!["ny-tz".to_owned()],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let now = now_ms();
    let cal = h
        .admin
        .scheduler_calendar(&CalendarRequest {
            from_ms: Some(now),
            to_ms: Some(now + 3 * 86_400_000),
            tz: Some("America/New_York".to_owned()),
            tag: Some("ny-tz".to_owned()),
            include_managed: false,
            limit: Some(10),
            ..CalendarRequest::default()
        })
        .await?;
    assert_eq!(cal.timezone, "America/New_York");
    assert!(!cal.occurrences.is_empty());
    assert!(
        cal.occurrences.iter().all(|o| o.quiet_deferred),
        "calendar must evaluate quiet hours in server default_tz separately from display tz"
    );
    h.admin
        .scheduler_job_cancel(&JobCancelRequest {
            job_id: Some(ny_job.job.id),
            ..JobCancelRequest::default()
        })
        .await?;

    // 2. `update_job(paused=false)` rejects past `At` timestamps and `Closed` Bots.
    let at_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Past-at resume guard".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(300),
            },
            target: TargetSpec::Foreground {
                prompt: "Check".to_owned(),
            },
            key: Some("past-at".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    h.admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some(at_job.job.id.clone()),
            paused: Some(true),
            ..JobUpdateRequest::default()
        })
        .await?;
    let mut backdated = h
        .store
        .get_job(&at_job.job.id)
        .await?
        .ok_or("expected paused at job")?;
    backdated.trigger = TriggerSpec::At {
        at_ms: now_ms() - 60_000,
    };
    h.store.update_job(backdated).await?;
    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some(at_job.job.id.clone()),
                paused: Some(false),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "resuming a past one-shot At job without a new trigger must fail"
    );
    // Supplying a new future trigger while unpausing succeeds.
    let resumed_at = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some(at_job.job.id.clone()),
            paused: Some(false),
            trigger: Some(TriggerInput::At {
                at: None,
                after_secs: Some(600),
            }),
            ..JobUpdateRequest::default()
        })
        .await?;
    assert_eq!(resumed_at.job.status, JobStatus::Active);

    // Closed Bot resume guard.
    let temp_bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest::new("closable", "Will be closed"))
        .await?;
    let bot_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Closable bot job".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 600,
                jitter_secs: None,
            },
            target: TargetSpec::Bot {
                bot_id: temp_bot.id.clone(),
                prompt: "Ping".to_owned(),
                on_bot_close: OnBotClose::Pause,
            },
            key: Some("closable-job".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    h.admin.bots().close(&temp_bot.id).await?;
    wait_until(
        Duration::from_secs(10),
        "closed Bot job to transition to Paused",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some(bot_job.job.id.clone()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((got.job.status == JobStatus::Paused).then_some(()))
        },
    )
    .await?;
    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some(bot_job.job.id),
                paused: Some(false),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "resuming a job targeting a Closed Bot must fail"
    );

    // 3. Keyed upsert preserves `active_ephemeral_bot_id` on EphemeralBot target and closes the
    //    old ephemeral Bot when target switches away from EphemeralBot.
    let eph_live = h
        .admin
        .bots()
        .spawn(
            &BotSpawnRequest::new("eph-live", "Existing ephemeral").with_policy(
                proto::policy::BotPolicy {
                    layers: BTreeMap::new(),
                    in_roster: false,
                },
            ),
        )
        .await?;
    let eph_created = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Ephemeral keyed v1".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 3600,
                jitter_secs: None,
            },
            target: TargetSpec::EphemeralBot {
                name: "eph".to_owned(),
                role: "worker".to_owned(),
                instructions: None,
                prompt: "v1".to_owned(),
                groups: None,
                skills: None,
            },
            key: Some("eph-live-key".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let mut eph_row = h
        .store
        .get_job(&eph_created.job.id)
        .await?
        .ok_or("expected ephemeral job row")?;
    eph_row.active_ephemeral_bot_id = Some(eph_live.id.clone());
    h.store.update_job(eph_row).await?;

    let eph_replaced = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Ephemeral keyed v2".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 7200,
                jitter_secs: None,
            },
            target: TargetSpec::EphemeralBot {
                name: "eph".to_owned(),
                role: "worker v2".to_owned(),
                instructions: None,
                prompt: "v2".to_owned(),
                groups: None,
                skills: None,
            },
            key: Some("eph-live-key".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    assert_eq!(
        eph_replaced.job.active_ephemeral_bot_id.as_ref(),
        Some(&eph_live.id),
        "keyed upsert keeping EphemeralBot must preserve active_ephemeral_bot_id"
    );

    let switched = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Switched to Foreground".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 7200,
                jitter_secs: None,
            },
            target: TargetSpec::Foreground {
                prompt: "Now foreground".to_owned(),
            },
            key: Some("eph-live-key".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    assert!(switched.job.active_ephemeral_bot_id.is_none());
    let old_bot_state = h
        .admin
        .bots()
        .get(&eph_live.id)
        .await?
        .ok_or("expected old ephemeral bot record")?;
    assert_eq!(
        old_bot_state.status,
        BotStatus::Closed,
        "switching keyed job away from EphemeralBot must close the previous ephemeral Bot"
    );

    // 4. `scheduler.export` paginates past the 100-item page cap until `!has_more`.
    let base_future = now_ms() + 7_200_000;
    for idx in 0_i64..115 {
        let mut bulk = seed_custom_source_job(
            &format!("job_bulk_{idx:04}"),
            &format!("Bulk job {idx}"),
            base_future + idx * 1_000,
            TargetSpec::Signal {
                slug: "bulk".to_owned(),
                data: json!({ "idx": idx }),
            },
        );
        bulk.owner_scope = "ext:bulk".to_owned();
        bulk.key = Some(format!("bulk-{idx}"));
        bulk.quiet_policy = None;
        h.store.upsert_job(bulk, None).await?;
    }
    let exported = h
        .admin
        .scheduler_export(&SchedulerExportRequest::default())
        .await?;
    assert!(
        exported.job_count >= 115 && exported.jobs.len() == exported.job_count,
        "scheduler.export must paginate across next_cursor beyond 100 jobs (got {})",
        exported.job_count
    );

    h.shutdown().await;
    Ok(())
}

/// Scenario 15 (Hardening regression): `pending_coalesce` self-heals on Bot `Failed` and
/// reconnect (honoring `misfire_policy`), preserving original `scheduled_for_ms` + `delayed_by`
/// for both one-shot and recurring jobs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_15_pending_coalesce_self_heals_and_preserves_scheduled_delay() -> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        default_misfire_grace_secs: 60,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    let hold_started = Arc::new(Notify::new());
    let hold_release = Arc::new(Notify::new());
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "test_hold".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(BlockingTool::new(
            "hold",
            Arc::clone(&hold_started),
            Arc::clone(&hold_release),
        ))],
    )?;

    // 1. Run `coal-bot` into a real `BotStatus::Running` tool call, trigger a one-shot `at` job
    //    scheduled 120s ago with `OverlapPolicy::Coalesce` -> hits `SkippedOverlap`, enters
    //    `pending_coalesce = true`, renders `pending (fires when idle)` in the real `<scheduler_context>`
    //    injected on step-2 `BeforeInfer`, then recovers when `coal-bot` exits with `BotStatus::Failed`
    //    preserving exact `scheduled_for_ms` and `delayed_by:`!
    h.oracle.push_turn(vec![CapabilityCall::new(
        "bot_hold_1",
        "test_hold__hold",
        json!({}),
    )]);
    let bot = h
        .admin
        .bots()
        .spawn(
            &BotSpawnRequest::new("coal-bot", "Coalesce recovery bot")
                .with_parts(vec![Part::text("start holding")]),
        )
        .await?;
    hold_started.notified().await;

    let orig_at_ms = now_ms() - 120_000;
    let mut oneshot_job = seed_custom_source_job(
        "job_coal_bot_fail",
        "Check delayed wakeup",
        orig_at_ms,
        TargetSpec::Bot {
            bot_id: bot.id.clone(),
            prompt: "Inspect sleep status".to_owned(),
            on_bot_close: OnBotClose::Cancel,
        },
    );
    oneshot_job.owner_scope = format!("bot:{}", bot.id);
    oneshot_job.key = Some("sleep".to_owned());
    oneshot_job.trigger = TriggerSpec::At { at_ms: orig_at_ms };
    oneshot_job.quiet_policy = None;
    oneshot_job.overlap_policy = OverlapPolicy::Coalesce;
    oneshot_job.misfire_policy = MisfirePolicy::RunOnce;
    h.store.upsert_job(oneshot_job, None).await?;
    // Nudge run_loop via config/create wakeup.
    let nudge = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Nudge wake".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(3600),
            },
            target: TargetSpec::Signal {
                slug: "nudge_coal".to_owned(),
                data: json!({}),
            },
            key: Some("nudge-coal".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let _ = h
        .admin
        .scheduler_job_cancel(&JobCancelRequest {
            job_id: Some(nudge.job.id),
            ..JobCancelRequest::default()
        })
        .await;

    wait_until(
        Duration::from_secs(10),
        "one-shot coalesce job to record SkippedOverlap",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_coal_bot_fail".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((got.job.pending_coalesce
                && got.job.next_fire_at_ms.is_none()
                && got
                    .recent_runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::SkippedOverlap))
            .then_some(()))
        },
    )
    .await?;

    // Release `hold` while arming the next oracle call to fail -> Kernel transitions `coal-bot`
    // to real `BotStatus::Failed`, which MUST drain `pending_coalesce` with original
    // `scheduled_for_ms` and `delayed_by:`!
    h.oracle.push_turn(Vec::new()); // consumed by the drained coalesced wakeup turn
    h.oracle.fail_next_infer();
    hold_release.notify_one();

    let drained = wait_until(
        Duration::from_secs(10),
        "coalesced one-shot job to dispatch after BotStatus::Failed",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_coal_bot_fail".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok(got
                .recent_runs
                .into_iter()
                .find(|r| r.outcome == RunOutcome::Dispatched))
        },
    )
    .await?;
    assert_eq!(drained.fired_reason, FiredReason::CoalescedReady);
    assert_eq!(
        drained.scheduled_for_ms, orig_at_ms,
        "coalesced dispatch must preserve original scheduled_for_ms instead of fabricating now"
    );

    let bot_evs = h.wait_bot_idle(&bot.id, 1).await?;
    let delivered_text: String = bot_evs
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::User { parts } => Some(
                parts
                    .iter()
                    .filter_map(Part::as_text)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        delivered_text.contains("delayed_by:"),
        "delayed coalesced Bot wake must annotate delayed_by, got:\n{delivered_text}"
    );

    // 2. Simulate going offline FIRST (`on_disconnected`), seed two stranded
    //    `pending_coalesce = true, next_fire_at_ms = None` jobs (one RunOnce, one SkipAll past
    //    grace), then reconnect (`on_registered`): RunOnce drains and completes; SkipAll records
    //    `SkippedMisfire` and completes without `run_loop` racing misfire policy!
    h.manager.on_disconnected(true).await;

    let mut run_once_stranded = seed_custom_source_job(
        "job_coal_reconn_ok",
        "Stranded run-once",
        now_ms() - 180_000,
        TargetSpec::Signal {
            slug: "reconn_coal".to_owned(),
            data: json!({ "recovered": true }),
        },
    );
    run_once_stranded.quiet_policy = None;
    run_once_stranded.overlap_policy = OverlapPolicy::Coalesce;
    run_once_stranded.misfire_policy = MisfirePolicy::RunOnce;
    run_once_stranded.next_fire_at_ms = None;
    run_once_stranded.pending_coalesce = true;
    run_once_stranded.pending_delivery = Some(om_ext_scheduler::PendingDeliveryContext {
        fired_reason: FiredReason::TimerElapsed,
        scheduled_for_ms: Some(now_ms() - 180_000),
        signal_summary: None,
        parent_signal_id: None,
    });
    h.store.upsert_job(run_once_stranded, None).await?;

    let mut skip_all_stranded = seed_custom_source_job(
        "job_coal_reconn_skip",
        "Stranded skip-all",
        now_ms() - 180_000,
        TargetSpec::Signal {
            slug: "reconn_skip".to_owned(),
            data: json!({}),
        },
    );
    skip_all_stranded.quiet_policy = None;
    skip_all_stranded.overlap_policy = OverlapPolicy::Coalesce;
    skip_all_stranded.misfire_policy = MisfirePolicy::SkipAll;
    skip_all_stranded.next_fire_at_ms = None;
    skip_all_stranded.pending_coalesce = true;
    skip_all_stranded.pending_delivery = Some(om_ext_scheduler::PendingDeliveryContext {
        fired_reason: FiredReason::TimerElapsed,
        scheduled_for_ms: Some(now_ms() - 180_000),
        signal_summary: None,
        parent_signal_id: None,
    });
    h.store.upsert_job(skip_all_stranded, None).await?;

    h.manager.on_registered(99, true).await;

    wait_until(
        Duration::from_secs(10),
        "reconnect to drain RunOnce and skip SkipAll pending_coalesce jobs",
        || async {
            let ok_j = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_coal_reconn_ok".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            let skip_j = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_coal_reconn_skip".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((ok_j.job.status == JobStatus::Completed
                && ok_j
                    .recent_runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::Dispatched)
                && skip_j.job.status == JobStatus::Completed
                && skip_j
                    .recent_runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::SkippedMisfire))
            .then_some(()))
        },
    )
    .await?;

    // 3. Recurring cron job coalesced after SkippedOverlap preserves the skipped slot's
    //    `scheduled_for_ms`, NOT yesterday's `last_fired_at_ms`.
    let yesterday_ms = now_ms() - 86_400_000;
    let skipped_slot_ms = now_ms() - 300_000;
    let mut recurring = seed_custom_source_job(
        "job_coal_cron_sched",
        "Recurring coalesce slot",
        skipped_slot_ms,
        TargetSpec::Bot {
            bot_id: bot.id.clone(),
            prompt: "Periodic check".to_owned(),
            on_bot_close: OnBotClose::Cancel,
        },
    );
    recurring.trigger = TriggerSpec::Cron {
        expr: "0 * * * *".to_owned(),
        tz: "UTC".to_owned(),
    };
    recurring.quiet_policy = None;
    recurring.overlap_policy = OverlapPolicy::Coalesce;
    recurring.misfire_policy = MisfirePolicy::RunOnce;
    recurring.last_fired_at_ms = Some(yesterday_ms);
    recurring.next_fire_at_ms = Some(now_ms() + 3_600_000);
    recurring.pending_coalesce = true;
    recurring.pending_delivery = Some(om_ext_scheduler::PendingDeliveryContext {
        fired_reason: FiredReason::TimerElapsed,
        scheduled_for_ms: Some(skipped_slot_ms),
        signal_summary: None,
        parent_signal_id: None,
    });
    h.store.upsert_job(recurring, None).await?;
    h.oracle.push_turn(Vec::new());
    h.kernel.signals().publish(Signal::BotStatusChanged {
        bot_id: bot.id.clone(),
        name: "coal-bot".to_owned(),
        status: BotStatus::Idle,
        status_note: None,
    });

    let cron_run = wait_until(
        Duration::from_secs(10),
        "recurring coalesced job to dispatch with skipped slot scheduled_for_ms",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_coal_cron_sched".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok(got
                .recent_runs
                .into_iter()
                .find(|r| r.outcome == RunOutcome::Dispatched))
        },
    )
    .await?;
    assert_eq!(cron_run.fired_reason, FiredReason::CoalescedReady);
    assert_eq!(cron_run.scheduled_for_ms, skipped_slot_ms);
    assert_ne!(cron_run.scheduled_for_ms, yesterday_ms);

    h.shutdown().await;
    Ok(())
}

/// Scenario 16 (Hardening regression): Bot reports to Foreground NEVER spoof
/// `last_external_fg_activity_ms`, concurrent Foreground trajectories stay isolated by `turn_id`
/// (with `<scheduler_context>` showing `pending (fires when idle)` instead of `unscheduled`),
/// and a failing Foreground turn (`finish_error`) clears busyness immediately without a 15m lockup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_16_human_activity_isolation_concurrent_fg_turns_and_error_recovery() -> TestResult
{
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // 1. Spawn a Bot that calls `talk(to: "foreground", text: "report from bot")`.
    //    Foreground finishes processing the Bot report, yet `last_external_fg_activity_ms`
    //    MUST remain `None` (Bot reports are NOT human activity)!
    h.oracle.push_turn(vec![CapabilityCall::new(
        "bot_talk_1",
        "talk",
        json!({ "to": "foreground", "text": "status report from bot" }),
    )]);
    h.oracle.push_turn(Vec::new()); // bot final turn
    h.oracle.push_turn(Vec::new()); // foreground turn processing bot report

    let reporter = h
        .admin
        .bots()
        .spawn(
            &BotSpawnRequest::new("reporter", "Reports to foreground")
                .with_parts(vec![Part::text("send a report")]),
        )
        .await?;
    let _ = h.wait_bot_idle(&reporter.id, 2).await?;
    let _ = h.wait_fg_turns(1).await?;

    let status_after_bot = h.admin.scheduler_status().await?;
    assert_eq!(
        status_after_bot.last_external_fg_activity_ms, None,
        "Bot talk to Foreground must NOT stamp last_external_fg_activity_ms"
    );

    // 2. Concurrent Foreground trajectories tracked by `turn_id`:
    //    Human desktop turn holds a read-only `fg_hold__hold` tool while an independent
    //    `OverlapPolicy::Allow` scheduler job runs and completes a concurrent Foreground turn.
    //    Finishing the scheduler turn MUST keep Foreground busy and NOT stamp human activity!
    let fg_started = Arc::new(Notify::new());
    let fg_release = Arc::new(Notify::new());
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "fg_hold".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(BlockingTool::new(
            "hold",
            Arc::clone(&fg_started),
            Arc::clone(&fg_release),
        ))],
    )?;

    h.oracle.push_turn(vec![CapabilityCall::new(
        "fg_hold_1",
        "fg_hold__hold",
        json!({}),
    )]);
    let _ = h
        .admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("hi from desktop")],
            priority: Priority::Normal,
            source_kind: Some("desktop".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    fg_started.notified().await;

    // A Foreground `Coalesce` job firing while human turn #1 holds `fg_hold__hold` MUST hit
    // `SkippedOverlap` and set `pending_coalesce = true`, `next_fire_at_ms = None`.
    let mut fg_coal = seed_custom_source_job(
        "job_fg_conc_coal",
        "Wait for desktop turn",
        now_ms() - 10,
        TargetSpec::Foreground {
            prompt: "coalesced after desktop".to_owned(),
        },
    );
    fg_coal.overlap_policy = OverlapPolicy::Coalesce;
    fg_coal.quiet_policy = Some(QuietPolicy::Bypass);
    h.store.upsert_job(fg_coal, None).await?;
    let n1 = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Nudge fg".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(3600),
            },
            target: TargetSpec::Signal {
                slug: "nudge_fg".to_owned(),
                data: json!({}),
            },
            key: Some("nudge-fg".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let _ = h
        .admin
        .scheduler_job_cancel(&JobCancelRequest {
            job_id: Some(n1.job.id),
            ..JobCancelRequest::default()
        })
        .await;

    wait_until(
        Duration::from_secs(10),
        "fg coalesce job to hit SkippedOverlap while human turn is still active",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_fg_conc_coal".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((got.job.pending_coalesce
                && got.job.next_fire_at_ms.is_none()
                && got
                    .recent_runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::SkippedOverlap))
            .then_some(()))
        },
    )
    .await?;

    // Trigger an independent `OverlapPolicy::Queue` scheduler turn concurrently while human turn #1
    // is STILL blocked inside `fg_hold__hold` and `job_fg_conc_coal` has `pending_coalesce = true`:
    // 1. Its real `BeforeInfer` Zone 3A `<scheduler_context>` MUST render `pending (fires when idle)`
    //    instead of `unscheduled`.
    // 2. When this scheduler turn finishes, `last_external_fg_activity_ms` MUST stay `None` and
    //    `job_fg_conc_coal` MUST stay pending (human turn #1 is still active!).
    let allow_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Concurrent scheduler ping".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(3600),
            },
            target: TargetSpec::Foreground {
                prompt: "Independent background check".to_owned(),
            },
            key: Some("conc-allow-ping".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Bypass),
            overlap_policy: Some(OverlapPolicy::Queue),
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let seen_before_conc = h.oracle.seen_count();
    let fg_finished_before = h.fg_turn_finished_count.load(Ordering::Acquire);
    h.oracle.push_turn(Vec::new()); // completes the concurrent scheduler turn
    let _ = h
        .admin
        .scheduler_job_trigger(&JobTriggerRequest {
            job_id: Some(allow_job.job.id.clone()),
            key: None,
            owner_scope: None,
            bypass_quiet: true,
            dry_run: false,
        })
        .await?;
    // Turn 1 = Bot report, Turn 2 = concurrent scheduler ping (human turn is still holding).
    let _ = h.wait_fg_turns(2).await?;
    // Synchronize deterministically on SchedulerManager finishing TurnFinished + a FIFO signal barrier.
    wait_until(
        Duration::from_secs(10),
        "scheduler on_signal to process concurrent TurnFinished",
        || async {
            Ok(
                (h.fg_turn_finished_count.load(Ordering::Acquire) > fg_finished_before)
                    .then_some(()),
            )
        },
    )
    .await?;
    h.sync_custom_signals("scenario16.after_concurrent_turn")
        .await?;
    let seen_after_conc = h.oracle.seen_snapshot();
    let conc_zone3a = &seen_after_conc
        .get(seen_before_conc)
        .ok_or("expected concurrent Foreground BeforeInfer context")?
        .1;
    assert!(
        conc_zone3a.contains("pending (fires when idle)") && !conc_zone3a.contains("unscheduled"),
        "expected pending (fires when idle) in real Zone 3A <scheduler_context>, got:\n{conc_zone3a}"
    );
    assert_eq!(
        h.admin
            .scheduler_status()
            .await?
            .last_external_fg_activity_ms,
        None,
        "finishing concurrent scheduler turn must not commit human activity from still-running desktop turn"
    );
    assert!(
        h.admin
            .scheduler_job_get(&JobGetRequest {
                job_id: Some("job_fg_conc_coal".to_owned()),
                ..JobGetRequest::default()
            })
            .await?
            .job
            .pending_coalesce,
        "finishing concurrent scheduler turn must NOT drain coalesce jobs while human turn is still running"
    );

    // Release desktop turn -> finishes human turn, stamps `last_external_fg_activity_ms`, AND
    // drains `job_fg_conc_coal`!
    h.oracle.push_turn(Vec::new()); // desktop turn step 2
    h.oracle.push_turn(Vec::new()); // drained job_fg_conc_coal turn
    fg_release.notify_one();

    wait_until(
        Duration::from_secs(10),
        "human turn completion to stamp activity and drain fg coalesce job",
        || async {
            let st = h.admin.scheduler_status().await?;
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_fg_conc_coal".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((st.last_external_fg_activity_ms.is_some()
                && got.job.status == JobStatus::Completed
                && got
                    .recent_runs
                    .iter()
                    .any(|r| r.outcome == RunOutcome::Dispatched))
            .then_some(()))
        },
    )
    .await?;
    let _ = h.wait_fg_turns(4).await?;

    // 3. Real Foreground `finish_error` through Kernel emits `Signal::TurnFinished`, clearing
    //    `ForegroundTurnTracker` immediately (NOT stuck busy for 15 minutes)!
    let mut turn_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Turns]));
    h.oracle.fail_next_infer();
    let _ = h
        .admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("real human message that errors in oracle")],
            priority: Priority::High,
            source_kind: Some("desktop".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    // Deterministically await the failed Foreground turn's Signal::TurnFinished.
    let err_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rem = err_deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for failed TurnFinished");
        if let kernel::signal::SignalRecv::Signal(sig) =
            tokio::time::timeout(rem, turn_sub.recv()).await?
            && matches!(
                sig.as_ref(),
                Signal::TurnFinished {
                    actor: proto::Actor::Foreground,
                    aborted: true,
                    ..
                }
            )
        {
            break;
        }
    }

    h.oracle.push_turn(Vec::new());
    let after_err = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Post-error skip job".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(1),
            },
            target: TargetSpec::Foreground {
                prompt: "Should dispatch cleanly after failed turn".to_owned(),
            },
            key: Some("post-err-skip".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Bypass),
            overlap_policy: Some(OverlapPolicy::Skip),
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    wait_until(
        Duration::from_secs(10),
        "Foreground Skip job to dispatch cleanly right after a failed Foreground turn",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some(after_err.job.id.clone()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok(got
                .recent_runs
                .iter()
                .any(|r| r.outcome == RunOutcome::Dispatched)
                .then_some(()))
        },
    )
    .await?;

    h.shutdown().await;
    Ok(())
}

/// Scenario 17 (Hardening regression): disconnect gate prevents dead-link dispatch/backoff,
/// `update_job` handles all 4 edge cases cleanly, `calendar` preserves `Every` phase alignment,
/// and reconnect reaps `Paused` jobs targeting a closed Bot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_17_disconnect_gate_update_edges_calendar_phase_and_paused_bot_reap() -> TestResult
{
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // 1. Disconnect gate pauses `run_loop`: an overdue job while disconnected records ZERO failed
    //    runs and ZERO consecutive_failures until reconnect!
    h.manager.on_disconnected(true).await;
    let mut offline_job = seed_custom_source_job(
        "job_offline_gate",
        "Must wait for reconnect",
        now_ms() - 50,
        TargetSpec::Signal {
            slug: "offline_gate".to_owned(),
            data: json!({}),
        },
    );
    offline_job.quiet_policy = None;
    offline_job.misfire_policy = MisfirePolicy::RunOnce;
    h.store.upsert_job(offline_job, None).await?;
    // Actively nudge `wake_notify` and complete a live control RPC roundtrip while disconnected
    // instead of sleeping blindly, proving `run_loop` ignores wakeups until reconnect.
    let dc_nudge = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Offline gate nudge".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(3600),
            },
            target: TargetSpec::Signal {
                slug: "offline_gate_nudge".to_owned(),
                data: json!({}),
            },
            key: Some("offline-gate-nudge".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: None,
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let _ = h
        .admin
        .scheduler_job_cancel(&JobCancelRequest {
            job_id: Some(dc_nudge.job.id),
            ..JobCancelRequest::default()
        })
        .await?;
    let _ = h.admin.scheduler_status().await?;
    let during_dc = h
        .store
        .get_job("job_offline_gate")
        .await?
        .ok_or("expected offline job")?;
    assert_eq!(during_dc.consecutive_failures, 0);
    assert_eq!(during_dc.run_count, 0);
    assert!(
        h.store
            .list_recent_runs_for_job("job_offline_gate", 5)
            .await?
            .is_empty()
    );

    // Reconnect -> immediately dispatches cleanly.
    h.manager.on_registered(50, true).await;
    wait_until(
        Duration::from_secs(10),
        "offline job to dispatch cleanly upon reconnect",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_offline_gate".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((got.job.status == JobStatus::Completed && got.job.run_count == 1).then_some(()))
        },
    )
    .await?;

    // 2. `update_job` 4 edge cases:
    //    (a) Switching trigger to `Idle` or resuming a paused `Idle` job arms `next_fire_at_ms`
    //        from recent human activity.
    h.oracle.push_turn(Vec::new());
    let _ = h
        .admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("human ping")],
            priority: Priority::Normal,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    let _ = h.wait_fg_turns(1).await?;
    wait_until(
        Duration::from_secs(10),
        "real human CLI turn to stamp last_external_fg_activity_ms",
        || async {
            Ok(h.admin
                .scheduler_status()
                .await?
                .last_external_fg_activity_ms)
        },
    )
    .await?;

    let idle_candidate = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Will become idle".to_owned(),
            trigger: TriggerInput::Every {
                interval_secs: 600,
                jitter_secs: None,
            },
            target: TargetSpec::Signal {
                slug: "idle_arm".to_owned(),
                data: json!({}),
            },
            key: Some("idle-update-test".to_owned()),
            priority: None,
            quiet_policy: None,
            overlap_policy: Some(OverlapPolicy::Coalesce),
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let switched_idle = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some(idle_candidate.job.id.clone()),
            trigger: Some(TriggerInput::Idle {
                idle_secs: 300,
                cooldown_secs: Some(600),
            }),
            ..JobUpdateRequest::default()
        })
        .await?;
    assert!(
        switched_idle.job.next_fire_at_ms.is_some(),
        "switching trigger to Idle with recent human activity must arm next_fire_at_ms"
    );

    let _ = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some(idle_candidate.job.id.clone()),
            paused: Some(true),
            ..JobUpdateRequest::default()
        })
        .await?;
    let resumed_idle = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some(idle_candidate.job.id.clone()),
            paused: Some(false),
            ..JobUpdateRequest::default()
        })
        .await?;
    assert!(
        resumed_idle.job.next_fire_at_ms.is_some(),
        "resuming paused Idle job with recent human activity must re-arm next_fire_at_ms"
    );

    //    (b) Switching `overlap_policy` away from `Coalesce` clears `pending_coalesce`.
    let mut row = h
        .store
        .get_job(&idle_candidate.job.id)
        .await?
        .ok_or("expected job")?;
    row.pending_coalesce = true;
    row.run_count = 3;
    h.store.update_job(row).await?;
    let cleared_coal = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some(idle_candidate.job.id.clone()),
            overlap_policy: Some(OverlapPolicy::Skip),
            ..JobUpdateRequest::default()
        })
        .await?;
    assert!(!cleared_coal.job.pending_coalesce);

    //    (c) Lowering `max_runs <= run_count` is rejected cleanly.
    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some(idle_candidate.job.id.clone()),
                max_runs: Some(Some(3)),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "max_runs <= run_count must be rejected"
    );

    //    (d) Resuming paused one-shot `Signal` job with expired `timeout_at_ms` is rejected.
    let mut exp_sig = seed_custom_source_job(
        "job_paused_exp_sig",
        "Expired signal timeout",
        now_ms() - 60_000,
        TargetSpec::Signal {
            slug: "exp_sig".to_owned(),
            data: json!({}),
        },
    );
    exp_sig.status = JobStatus::Paused;
    exp_sig.pause_reason = Some("manual".to_owned());
    exp_sig.next_fire_at_ms = None;
    exp_sig.quiet_policy = None;
    exp_sig.trigger = TriggerSpec::Signal {
        pattern: "ci.done".to_owned(),
        payload_match: None,
        one_shot: true,
        timeout_at_ms: Some(now_ms() - 60_000),
        cooldown_secs: None,
    };
    h.store.upsert_job(exp_sig, None).await?;
    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some("job_paused_exp_sig".to_owned()),
                paused: Some(false),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "resuming paused one-shot Signal job with past timeout_at_ms must fail"
    );

    // 3. `calendar` future window (`from_ms > next_fire_at_ms`) preserves exact `Every` phase.
    let anchor_ms = now_ms() + 123_456;
    let interval_secs: u64 = 600;
    let interval_ms = i64::try_from(interval_secs * 1_000)?;
    let mut every_job = seed_custom_source_job(
        "job_every_phase",
        "Every phase check",
        anchor_ms,
        TargetSpec::Signal {
            slug: "every_phase".to_owned(),
            data: json!({}),
        },
    );
    every_job.trigger = TriggerSpec::Every {
        interval_secs,
        jitter_secs: None,
    };
    every_job.quiet_policy = None;
    every_job.tags = vec!["phase-test".to_owned()];
    h.store.upsert_job(every_job, None).await?;

    // Query window starting 2.5 intervals AFTER `anchor_ms`: first occurrence must land at
    // `anchor_ms + 3 * interval_ms`, NOT `from_ms + interval_ms`!
    let from_ms = anchor_ms + 2 * interval_ms + (interval_ms / 2);
    let to_ms = from_ms + 3 * interval_ms;
    let cal = h
        .admin
        .scheduler_calendar(&CalendarRequest {
            from_ms: Some(from_ms),
            to_ms: Some(to_ms),
            tag: Some("phase-test".to_owned()),
            include_managed: false,
            ..CalendarRequest::default()
        })
        .await?;
    assert_eq!(cal.occurrences.len(), 3);
    assert_eq!(
        cal.occurrences[0].scheduled_at_ms,
        anchor_ms + 3 * interval_ms
    );
    assert_eq!(
        cal.occurrences[1].scheduled_at_ms,
        anchor_ms + 4 * interval_ms
    );
    assert_eq!(
        cal.occurrences[2].scheduled_at_ms,
        anchor_ms + 5 * interval_ms
    );

    // 4. Reconnect reaps `Paused` persistent Bot jobs whose target Bot closed while offline.
    let closed_bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest::new(
            "paused-reap-bot",
            "Will close offline",
        ))
        .await?;
    let mut paused_bot_job = seed_custom_source_job(
        "job_paused_closed_bot",
        "Paused bot job",
        now_ms() + 60_000,
        TargetSpec::Bot {
            bot_id: closed_bot.id.clone(),
            prompt: "ping".to_owned(),
            on_bot_close: OnBotClose::Cancel,
        },
    );
    paused_bot_job.status = JobStatus::Paused;
    paused_bot_job.pause_reason = Some("manual".to_owned());
    paused_bot_job.next_fire_at_ms = None;
    paused_bot_job.quiet_policy = None;
    h.store.upsert_job(paused_bot_job, None).await?;

    // Disconnect scheduler, close the Bot while offline, then reconnect -> Paused job must be reaped!
    h.manager.on_disconnected(true).await;
    h.admin.bots().close(&closed_bot.id).await?;
    h.manager.on_registered(51, true).await;

    let reaped = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_paused_closed_bot".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(
        reaped.job.status,
        JobStatus::Cancelled,
        "reconnect reconciliation must reap Paused jobs targeting a Closed Bot"
    );

    h.shutdown().await;
    Ok(())
}

/// Scenario 18 (PR #28 review regressions):
/// 1. Recurring `Coalesce` jobs with both `pending_coalesce = true` and overdue `next_fire_at_ms`
///    clear `pending_coalesce` on `SkipStale` and `RunOnce` misfire recovery without double-firing.
/// 2. Coalesced/barge-in human + scheduler Foreground turns drain `pending_submits` cleanly via
///    exact `own_source_id` matching without leaving a 15-second ghost busy window.
/// 3. Switching `overlap_policy` away from `Coalesce` on an expired coalesced one-shot `At` or
///    `Signal` job rejects cleanly unless a new future trigger is supplied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn scenario_18_review_regressions_coalesce_leak_source_matching_and_expired_update()
-> TestResult {
    let tmp = tempdir()?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        quiet_hours_enabled: false,
        heartbeat_enabled: false,
        default_misfire_grace_secs: 60,
        ..SchedulerRuntimeConfig::default()
    };
    let h = SchedulerHarness::start(tmp.path(), cfg, vec![], vec![]).await?;

    // 1. Recurring `Coalesce` jobs with both `pending_coalesce = true` and overdue
    //    `next_fire_at_ms` across reconnect must never bypass `SkipStale` or double-fire `RunOnce`.
    h.manager.on_disconnected(true).await;

    let stale_ms = now_ms() - 600_000;
    let mut recur_skip = seed_custom_source_job(
        "job_recur_coal_skip",
        "Recurring coalesce skip stale",
        stale_ms,
        TargetSpec::Signal {
            slug: "recur_coal_skip".to_owned(),
            data: json!({}),
        },
    );
    recur_skip.trigger = TriggerSpec::Every {
        interval_secs: 3600,
        jitter_secs: None,
    };
    recur_skip.quiet_policy = None;
    recur_skip.overlap_policy = OverlapPolicy::Coalesce;
    recur_skip.misfire_policy = MisfirePolicy::SkipStale;
    recur_skip.pending_coalesce = true;
    recur_skip.pending_delivery = Some(om_ext_scheduler::PendingDeliveryContext {
        fired_reason: FiredReason::TimerElapsed,
        scheduled_for_ms: Some(stale_ms),
        signal_summary: None,
        parent_signal_id: None,
    });
    h.store.upsert_job(recur_skip, None).await?;

    let mut recur_run = seed_custom_source_job(
        "job_recur_coal_run",
        "Recurring coalesce run once",
        stale_ms,
        TargetSpec::Signal {
            slug: "recur_coal_run".to_owned(),
            data: json!({}),
        },
    );
    recur_run.trigger = TriggerSpec::Every {
        interval_secs: 3600,
        jitter_secs: None,
    };
    recur_run.quiet_policy = None;
    recur_run.overlap_policy = OverlapPolicy::Coalesce;
    recur_run.misfire_policy = MisfirePolicy::RunOnce;
    recur_run.pending_coalesce = true;
    recur_run.pending_delivery = Some(om_ext_scheduler::PendingDeliveryContext {
        fired_reason: FiredReason::TimerElapsed,
        scheduled_for_ms: Some(stale_ms),
        signal_summary: None,
        parent_signal_id: None,
    });
    h.store.upsert_job(recur_run, None).await?;

    h.manager.on_registered(101, true).await;

    let (skip_after, run_after) = wait_until(
        Duration::from_secs(10),
        "reconnect recovery to clear pending_coalesce on recurring SkipStale and RunOnce jobs",
        || async {
            let s = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_recur_coal_skip".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            let r = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some("job_recur_coal_run".to_owned()),
                    ..JobGetRequest::default()
                })
                .await?;
            let now = now_ms();
            let ready = !s.job.pending_coalesce
                && s.job.next_fire_at_ms.is_some_and(|ms| ms > now)
                && !s.recent_runs.is_empty()
                && !r.job.pending_coalesce
                && r.job.next_fire_at_ms.is_some_and(|ms| ms > now)
                && r.job.run_count == 1
                && !r.recent_runs.is_empty();
            Ok(ready.then_some((s, r)))
        },
    )
    .await?;

    assert_eq!(skip_after.job.run_count, 0);
    assert_eq!(skip_after.recent_runs.len(), 1);
    assert_eq!(
        skip_after.recent_runs[0].outcome,
        RunOutcome::SkippedMisfire
    );
    assert_eq!(run_after.job.run_count, 1);
    assert_eq!(run_after.recent_runs.len(), 1);
    assert_eq!(run_after.recent_runs[0].outcome, RunOutcome::Dispatched);
    assert!(
        h.store.list_pending_coalesce_jobs().await?.is_empty(),
        "neither recurring job may retain pending_coalesce after misfire recovery"
    );

    // A second reconnect pass must NOT trigger a duplicate run for either job.
    h.manager.on_registered(102, true).await;
    let skip_recheck = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_recur_coal_skip".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    let run_recheck = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_recur_coal_run".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert_eq!(skip_recheck.recent_runs.len(), 1);
    assert_eq!(run_recheck.job.run_count, 1);
    assert_eq!(run_recheck.recent_runs.len(), 1);

    // 2. Coalesced/barge-in human + scheduler Foreground turn must consume `pending_submits`
    //    via exact `own_source_id` matching (so Foreground returns idle immediately when the
    //    human turn finishes, instead of staying falsely busy for PENDING_SUBMIT_TTL_MS = 15s).
    let fg_started = Arc::new(Notify::new());
    let fg_release = Arc::new(Notify::new());
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "fg_barge_hold".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(BlockingTool::new(
            "hold",
            Arc::clone(&fg_started),
            Arc::clone(&fg_release),
        ))],
    )?;

    let mut turn_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Turns]));

    h.oracle.push_turn(vec![CapabilityCall::new(
        "barge_hold_1",
        "fg_barge_hold__hold",
        json!({}),
    )]);
    let _ = h
        .admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("human message holding tool")],
            priority: Priority::Normal,
            source_kind: Some("desktop".to_owned()),
            source_id: None,
            idempotency_key: None,
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    fg_started.notified().await;

    // Trigger an `Urgent` Foreground scheduler job while the human turn holds the atomic tool:
    // the kernel delivers this scheduler message into the active human trajectory (`BargeInLeased`),
    // so step 2 `BeforeInfer` carries BOTH the desktop human source AND the scheduler source!
    let urgent_job = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Urgent scheduler barge-in".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(3600),
            },
            target: TargetSpec::Foreground {
                prompt: "Urgent check coalesced with active human turn".to_owned(),
            },
            key: Some("urgent-barge-in".to_owned()),
            priority: Some(Priority::Urgent),
            quiet_policy: Some(QuietPolicy::Bypass),
            overlap_policy: Some(OverlapPolicy::Queue),
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let _ = h
        .admin
        .scheduler_job_trigger(&JobTriggerRequest {
            job_id: Some(urgent_job.job.id.clone()),
            key: None,
            owner_scope: None,
            bypass_quiet: true,
            dry_run: false,
        })
        .await?;

    // Release the atomic tool so the coalesced human+scheduler trajectory runs step 2 and finishes.
    h.oracle.push_turn(Vec::new());
    fg_release.notify_one();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for coalesced FG turn");
        if let kernel::signal::SignalRecv::Signal(sig) =
            tokio::time::timeout(rem, turn_sub.recv()).await?
            && matches!(
                sig.as_ref(),
                Signal::TurnFinished {
                    actor: proto::Actor::Foreground,
                    aborted: false,
                    ..
                }
            )
        {
            break;
        }
    }

    // Immediately fire a `Skip` Foreground job (well inside the 15s `PENDING_SUBMIT_TTL_MS`):
    // if `pending_submits` had leaked on the coalesced human+scheduler turn, this would record
    // `SkippedOverlap` instead of `Dispatched`!
    h.oracle.push_turn(Vec::new());
    let post_barge = h
        .admin
        .scheduler_job_create(&JobCreateRequest {
            title: "Immediate post-barge skip check".to_owned(),
            trigger: TriggerInput::At {
                at: None,
                after_secs: Some(1),
            },
            target: TargetSpec::Foreground {
                prompt: "Must dispatch cleanly without 15s ghost busy lockup".to_owned(),
            },
            key: Some("post-barge-skip".to_owned()),
            priority: None,
            quiet_policy: Some(QuietPolicy::Bypass),
            overlap_policy: Some(OverlapPolicy::Skip),
            misfire_policy: None,
            tags: vec![],
            metadata: Map::new(),
            max_runs: None,
            expires_at: None,
        })
        .await?;
    let post_barge_got = wait_until(
        Duration::from_secs(10),
        "post-barge Skip job to dispatch cleanly (no 15s pending_submits leak)",
        || async {
            let got = h
                .admin
                .scheduler_job_get(&JobGetRequest {
                    job_id: Some(post_barge.job.id.clone()),
                    ..JobGetRequest::default()
                })
                .await?;
            Ok((!got.recent_runs.is_empty()).then_some(got))
        },
    )
    .await?;
    assert_eq!(
        post_barge_got.recent_runs[0].outcome,
        RunOutcome::Dispatched,
        "coalesced human+scheduler turn must drain pending_submits instead of causing SkippedOverlap"
    );

    // 3. Switching `overlap_policy` away from `Coalesce` on an expired coalesced one-shot `At`
    //    or `Signal` job without supplying a new future trigger MUST fail cleanly instead of
    //    re-arming a stale past timestamp into `next_fire_at_ms`.
    // Pause timer dispatch before seeding pending jobs. The admin RPCs stay live,
    // so only the update under test can consume or change their pending state.
    h.manager.on_disconnected(true).await;
    let mut expired_coal_at = seed_custom_source_job(
        "job_exp_coal_at",
        "Expired coalesced one-shot at",
        now_ms() - 60_000,
        TargetSpec::Signal {
            slug: "exp_coal_at".to_owned(),
            data: json!({}),
        },
    );
    expired_coal_at.quiet_policy = None;
    expired_coal_at.overlap_policy = OverlapPolicy::Coalesce;
    expired_coal_at.pending_coalesce = true;
    expired_coal_at.next_fire_at_ms = None;
    h.store.upsert_job(expired_coal_at, None).await?;

    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some("job_exp_coal_at".to_owned()),
                overlap_policy: Some(OverlapPolicy::Skip),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "switching overlap_policy away from Coalesce on an expired one-shot At job without a new trigger must fail"
    );
    let unchanged_at = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_exp_coal_at".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert!(unchanged_at.job.pending_coalesce);
    assert_eq!(unchanged_at.job.next_fire_at_ms, None);

    // Supplying a new future trigger alongside the overlap_policy change MUST succeed cleanly.
    let updated_at = h
        .admin
        .scheduler_job_update(&JobUpdateRequest {
            job_id: Some("job_exp_coal_at".to_owned()),
            trigger: Some(TriggerInput::At {
                at: None,
                after_secs: Some(3600),
            }),
            overlap_policy: Some(OverlapPolicy::Skip),
            ..JobUpdateRequest::default()
        })
        .await?;
    assert!(!updated_at.job.pending_coalesce);
    assert!(
        updated_at
            .job
            .next_fire_at_ms
            .is_some_and(|ms| ms > now_ms())
    );

    // Same guard for an expired coalesced one-shot `Signal` job with past `timeout_at_ms`.
    let mut expired_coal_sig = seed_custom_source_job(
        "job_exp_coal_sig",
        "Expired coalesced one-shot signal",
        now_ms() - 60_000,
        TargetSpec::Signal {
            slug: "exp_coal_sig".to_owned(),
            data: json!({}),
        },
    );
    expired_coal_sig.quiet_policy = None;
    expired_coal_sig.overlap_policy = OverlapPolicy::Coalesce;
    expired_coal_sig.pending_coalesce = true;
    expired_coal_sig.next_fire_at_ms = None;
    expired_coal_sig.trigger = TriggerSpec::Signal {
        pattern: "ci.done".to_owned(),
        payload_match: None,
        one_shot: true,
        timeout_at_ms: Some(now_ms() - 60_000),
        cooldown_secs: None,
    };
    h.store.upsert_job(expired_coal_sig, None).await?;

    assert!(
        h.admin
            .scheduler_job_update(&JobUpdateRequest {
                job_id: Some("job_exp_coal_sig".to_owned()),
                overlap_policy: Some(OverlapPolicy::Skip),
                ..JobUpdateRequest::default()
            })
            .await
            .is_err(),
        "switching overlap_policy away from Coalesce on an expired one-shot Signal job without a new trigger must fail"
    );
    let unchanged_signal = h
        .admin
        .scheduler_job_get(&JobGetRequest {
            job_id: Some("job_exp_coal_sig".to_owned()),
            ..JobGetRequest::default()
        })
        .await?;
    assert!(unchanged_signal.job.pending_coalesce);
    assert_eq!(unchanged_signal.job.next_fire_at_ms, None);

    h.shutdown().await;
    Ok(())
}
