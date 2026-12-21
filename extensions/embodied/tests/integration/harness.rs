// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reusable loopback `GatewayServer` + `EmbodiedManager` + `MockCerebellumServer` + `MockWsBody`
//! integration test harness.

#![allow(dead_code)]

pub(crate) mod coordination;
pub(crate) mod inbox;

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt as _, StreamExt as _};
use gateway::{GatewayServer, ServerConfig};
use http::Request;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_embodied::{
    ActionMode, BODY_PROTOCOL_VERSION, BodyActivityEvent, BodyControlCommand, BodyEvent,
    BodyExecuteAck, BodyExecuteCommand, BodyExecuteStatus, BodyHandshake, BodyHandshakeAck,
    BodyInboundEnvelope, BodyInvokeToolCommand, BodyOutboundEnvelope, BodyPerceptionFrame,
    BodyProjectionContext, BodySenseRequest, BodyToolCancelCommand, BodyToolPart, BodyToolProgress,
    BodyToolResult, DiscreteOption, EMBODIED_CONTROL_NAMESPACE, EmbodiedLayout, EmbodiedManager,
    EmbodiedRuntimeConfig, MediaFrameCodec, MediaFrameHeader, MediaKindByte,
};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Event, EventKind, Part, Source};
use proto::hook::{HookInput, HookOutput};
use proto::signal::{Signal, SignalChannel};
use proto::{BotId, CapabilityOutput, ExtensionConfigSnapshot, ExtensionManifest, SourceId};
use sdk::{
    CancelToken, ClientConfig, ExtensionCallContext, ExtensionClient, ExtensionHandler,
    ExtensionHandlerError, ExtensionSignalContext, OMachineClient,
};
use serde_json::{Value, json};
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

pub(crate) const TINY_JPEG: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF_MOCK_FRAME\xff\xd9";

/// Deterministic one-shot rendezvous barrier for synchronizing tests with in-flight async work
/// without timing sleeps.
pub(crate) struct BarrierGate {
    entered_tx: Option<tokio::sync::oneshot::Sender<()>>,
    release_rx: tokio::sync::oneshot::Receiver<()>,
}

impl BarrierGate {
    pub(crate) fn pair() -> (
        Self,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        (
            Self {
                entered_tx: Some(entered_tx),
                release_rx,
            },
            entered_rx,
            release_tx,
        )
    }

    pub(crate) async fn enter_and_wait(mut self) {
        if let Some(tx) = self.entered_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.release_rx.await;
    }
}

/// Test-only `ExtensionHandler` wrapper tracking completion of `EmbodiedManager::on_registered`
/// and selected `on_signal` deliveries so tests synchronize without timing sleeps.
pub(crate) struct TrackedEmbodiedHandler {
    inner: Arc<EmbodiedManager>,
    registered: Arc<AtomicBool>,
    handled_custom_signals: Arc<Mutex<Vec<String>>>,
    bot_idle_signals_handled: Arc<AtomicU64>,
}

impl TrackedEmbodiedHandler {
    pub(crate) fn new(inner: Arc<EmbodiedManager>, registered: Arc<AtomicBool>) -> Self {
        Self {
            inner,
            registered,
            handled_custom_signals: Arc::new(Mutex::new(Vec::new())),
            bot_idle_signals_handled: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn with_signal_trackers(
        inner: Arc<EmbodiedManager>,
        registered: Arc<AtomicBool>,
        handled_custom_signals: Arc<Mutex<Vec<String>>>,
        bot_idle_signals_handled: Arc<AtomicU64>,
    ) -> Self {
        Self {
            inner,
            registered,
            handled_custom_signals,
            bot_idle_signals_handled,
        }
    }
}

#[async_trait]
impl ExtensionHandler for TrackedEmbodiedHandler {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.inner.on_registered(epoch, reconnected).await;
        self.registered.store(true, Ordering::Release);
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
        let custom_name = match &signal {
            Signal::Custom(c) => Some(c.name.clone()),
            _ => None,
        };
        let is_bot_idle = matches!(
            signal,
            Signal::BotStatusChanged {
                status: BotStatus::Idle,
                ..
            }
        );
        self.inner.on_signal(signal, ctx).await;
        if let Some(name) = custom_name {
            self.handled_custom_signals.lock().await.push(name);
        }
        if is_bot_idle {
            self.bot_idle_signals_handled
                .fetch_add(1, Ordering::Release);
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

/// Deterministic scripted `Oracle` recording `Zone 3A` `BeforeInfer` injections and user prompts.
pub(crate) struct RecordingOracle {
    turns: RwLock<VecDeque<Vec<CapabilityCall>>>,
    seen_contexts: RwLock<Vec<(String, String, Vec<String>)>>,
    infer_gate: Mutex<Option<BarrierGate>>,
}

impl RecordingOracle {
    pub(crate) fn new() -> Self {
        Self {
            turns: RwLock::new(VecDeque::new()),
            seen_contexts: RwLock::new(Vec::new()),
            infer_gate: Mutex::new(None),
        }
    }

    pub(crate) async fn arm_infer_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (gate, entered_rx, release_tx) = BarrierGate::pair();
        *self.infer_gate.lock().await = Some(gate);
        (entered_rx, release_tx)
    }

    pub(crate) fn push_turn(&self, calls: Vec<CapabilityCall>) {
        self.turns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(calls);
    }

    pub(crate) fn take_seen(&self) -> Vec<(String, String, Vec<String>)> {
        std::mem::take(
            &mut *self
                .seen_contexts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(crate) fn seen_snapshot(&self) -> Vec<(String, String, Vec<String>)> {
        self.seen_contexts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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
        let caps: Vec<String> = req.capabilities.iter().map(|c| c.name.clone()).collect();
        self.seen_contexts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((sys, user, caps));

        let gate = self.infer_gate.lock().await.take();
        if let Some(gate) = gate {
            gate.enter_and_wait().await;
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

/// Complete loopback harness hosting real `Kernel`, `GatewayServer`, and `EmbodiedManager`.
pub(crate) struct EmbodiedHarness {
    pub(crate) kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    pub(crate) bundle: StorageBundle,
    pub(crate) oracle: Arc<RecordingOracle>,
    pub(crate) admin: OMachineClient,
    pub(crate) endpoint: String,
    pub(crate) ext_source: SourceId,
    pub(crate) ext_token: String,
    pub(crate) manager: Arc<EmbodiedManager>,
    pub(crate) ws_addr: SocketAddr,
    handled_custom_signals: Arc<Mutex<Vec<String>>>,
    pub(crate) bot_idle_signals_handled: Arc<AtomicU64>,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
    bot_event_cursors: Mutex<BTreeMap<BotId, usize>>,
}

impl EmbodiedHarness {
    pub(crate) async fn start(
        data_dir: &std::path::Path,
        fallback_config: EmbodiedRuntimeConfig,
    ) -> TestResult<Self> {
        Self::start_with_storage(data_dir, fallback_config, StorageBundle::in_memory()).await
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn start_with_storage(
        data_dir: &std::path::Path,
        mut fallback_config: EmbodiedRuntimeConfig,
        bundle: StorageBundle,
    ) -> TestResult<Self> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_id = manifest.default_extension_id()?;
        let ext_perms = manifest.bind_permissions(&ext_id)?;
        let ext_source = ext_id.source_id();

        let oracle = Arc::new(RecordingOracle::new());
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            bundle
                .clone()
                .into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>),
        ));

        let admin_token = "tok_admin_embodied_e2e";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let ext_token = "tok_ext_embodied_e2e".to_owned();
        // Strictly least-privilege `TokenPolicy::extension(manifest.to_permissions())`!
        kernel
            .gateway()
            .set_memory_token(&ext_token, TokenPolicy::extension(ext_perms))?;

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
        let ext_omachine = OMachineClient::new(ClientConfig::new(&endpoint, &ext_token))?;

        fallback_config.ws_listen_addr = Some("127.0.0.1:0".to_owned());
        let layout = EmbodiedLayout::ensure(data_dir)?;
        let registration = EmbodiedManager::registration(
            Source::new(ext_source.clone(), "extension"),
            Some(EMBODIED_CONTROL_NAMESPACE),
        );
        let ext_client = ExtensionClient::connect(ext_omachine.clone(), registration);
        let sender = ext_client.sender();

        let manager = EmbodiedManager::start(
            ext_omachine,
            ext_source.clone(),
            Some(EMBODIED_CONTROL_NAMESPACE.to_owned()),
            layout,
            None,
            fallback_config,
            Some(sender),
        )
        .await?;
        let ws_addr = manager
            .ws_bound_addr()
            .await
            .ok_or("ReverseWsTransport did not bind")?;

        let ext_shutdown = CancelToken::new();
        let shutdown_bg = ext_shutdown.clone();
        let registered = Arc::new(AtomicBool::new(false));
        let handled_custom_signals = Arc::new(Mutex::new(Vec::new()));
        let bot_idle_signals_handled = Arc::new(AtomicU64::new(0));
        let tracked = Arc::new(TrackedEmbodiedHandler::with_signal_trackers(
            Arc::clone(&manager),
            Arc::clone(&registered),
            Arc::clone(&handled_custom_signals),
            Arc::clone(&bot_idle_signals_handled),
        ));
        let ext_task = tokio::spawn(async move {
            ext_client.run(tracked, shutdown_bg).await;
        });

        let ready = wait_until(Duration::from_secs(10), || async {
            kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some()
                && registered.load(Ordering::Acquire)
        })
        .await;
        if !ready {
            return Err("embodied extension failed to register on ExtensionPlane".into());
        }

        Ok(Self {
            kernel,
            kernel_task,
            bundle,
            oracle,
            admin,
            endpoint,
            ext_source,
            ext_token,
            manager,
            ws_addr,
            handled_custom_signals,
            bot_idle_signals_handled,
            ext_shutdown,
            ext_task,
            server,
            server_task,
            bot_event_cursors: Mutex::new(BTreeMap::new()),
        })
    }

    /// Emits a harmless custom sentinel signal and waits until `EmbodiedManager::on_signal`
    /// has finished processing it, providing a FIFO happens-after barrier for prior custom signals.
    pub(crate) async fn sync_custom_signals(&self, marker: &str) -> TestResult {
        self.admin
            .signals()
            .emit(&proto::signal::SignalEmitRequest::new(marker, json!({})))
            .await?;
        let seen = wait_until(Duration::from_secs(5), || async {
            self.handled_custom_signals
                .lock()
                .await
                .iter()
                .any(|name| name == marker)
        })
        .await;
        if !seen {
            return Err(format!("timed out waiting for custom signal barrier '{marker}'").into());
        }
        Ok(())
    }

    pub(crate) async fn bot_events(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        Ok(self
            .bundle
            .events
            .list_since(Timeline::Bot(bot_id.as_str()), 0, 500)
            .await?)
    }

    pub(crate) async fn wait_bot_idle(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        let prev_events = self
            .bot_event_cursors
            .lock()
            .await
            .get(bot_id)
            .copied()
            .unwrap_or(0);
        self.wait_bot_idle_after(bot_id, prev_events).await
    }

    pub(crate) async fn wait_bot_idle_after(
        &self,
        bot_id: &BotId,
        prev_events: usize,
    ) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let events = self
                .bundle
                .events
                .list_since(Timeline::Bot(bot_id.as_str()), 0, 500)
                .await?;
            if let Some(rec) = self.admin.bots().get(bot_id).await?
                && matches!(
                    rec.status,
                    BotStatus::Idle | BotStatus::Failed | BotStatus::Closed
                )
            {
                let terminal = matches!(rec.status, BotStatus::Failed | BotStatus::Closed);
                let tail = events.get(prev_events..).unwrap_or(&[]);
                let completed_new_turn = !tail.is_empty()
                    && (terminal
                        || (tail.iter().any(
                            |ev| matches!(&ev.kind, EventKind::Assistant(t) if t.calls.is_empty()),
                        ) && events.last().is_some_and(
                            |ev| matches!(&ev.kind, EventKind::Assistant(t) if t.calls.is_empty()),
                        )));
                if completed_new_turn {
                    self.bot_event_cursors
                        .lock()
                        .await
                        .insert(bot_id.clone(), events.len());
                    return Ok(events);
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "timed out waiting for bot '{bot_id}' to finish turn after {prev_events} events and return Idle (saw {} events)",
                    events.len()
                )
                .into());
            }
            tokio::time::sleep(Duration::from_millis(10).min(deadline - now)).await;
        }
    }

    pub(crate) async fn wait_bot_call_idle(
        &self,
        bot_id: &BotId,
        expected_call_id: &str,
    ) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let events = self
                .bundle
                .events
                .list_since(Timeline::Bot(bot_id.as_str()), 0, 500)
                .await?;
            let seen_call = events.iter().any(|ev| {
                matches!(
                    &ev.kind,
                    EventKind::CapabilityResult { call_id, .. } if call_id == expected_call_id
                )
            });
            if seen_call
                && let Some(rec) = self.admin.bots().get(bot_id).await?
                && matches!(
                    rec.status,
                    BotStatus::Idle | BotStatus::Failed | BotStatus::Closed
                )
            {
                let terminal = matches!(rec.status, BotStatus::Failed | BotStatus::Closed);
                let settled = terminal
                    || events.last().is_some_and(
                        |ev| matches!(&ev.kind, EventKind::Assistant(t) if t.calls.is_empty()),
                    );
                if settled {
                    self.bot_event_cursors
                        .lock()
                        .await
                        .insert(bot_id.clone(), events.len());
                    return Ok(events);
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "timed out waiting for bot '{bot_id}' to finish call '{expected_call_id}' and return Idle"
                )
                .into());
            }
            tokio::time::sleep(Duration::from_millis(10).min(deadline - now)).await;
        }
    }

    pub(crate) async fn shutdown(self) {
        self.ext_shutdown.cancel();
        let _ = self.ext_task.await;
        self.manager.shutdown().await;
        self.server.shutdown();
        let _ = self.server_task.await;
        self.kernel.shutdown();
        let _ = self.kernel_task.await;
    }
}

// ---------------------------------------------------------------------------
// Real Loopback HTTP Mock Cerebellum Server (all 8 protocols + model discovery!)
// ---------------------------------------------------------------------------

pub(crate) type MockAxisAnswers = BTreeMap<String, (String, BTreeMap<String, f32>)>;

#[derive(Clone)]
pub(crate) struct MockCerebellumConfig {
    pub(crate) delay_ms: Arc<AtomicU64>,
    pub(crate) fail_requests: Arc<AtomicBool>,
    pub(crate) gemini_flat_response: Arc<AtomicBool>,
    pub(crate) models_fetch_count: Arc<AtomicU64>,
    pub(crate) selected_option: Arc<RwLock<String>>,
    pub(crate) probabilities: Arc<RwLock<BTreeMap<String, f32>>>,
    pub(crate) axis_answers: Arc<RwLock<MockAxisAnswers>>,
    pub(crate) escalation_code: Arc<RwLock<Option<String>>>,
    pub(crate) stop_probability: Arc<RwLock<Option<f32>>>,
    pub(crate) step_requests: Arc<Mutex<Vec<Value>>>,
    pub(crate) step_headers: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    pub(crate) reset_calls: Arc<Mutex<Vec<String>>>,
    pub(crate) step_gate: Arc<Mutex<Option<BarrierGate>>>,
}

impl MockCerebellumConfig {
    pub(crate) async fn arm_step_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (gate, entered_rx, release_tx) = BarrierGate::pair();
        *self.step_gate.lock().await = Some(gate);
        (entered_rx, release_tx)
    }
}

impl Default for MockCerebellumConfig {
    fn default() -> Self {
        Self {
            delay_ms: Arc::new(AtomicU64::new(0)),
            fail_requests: Arc::new(AtomicBool::new(false)),
            gemini_flat_response: Arc::new(AtomicBool::new(false)),
            models_fetch_count: Arc::new(AtomicU64::new(0)),
            selected_option: Arc::new(RwLock::new("opt_a".to_owned())),
            probabilities: Arc::new(RwLock::new(BTreeMap::from([
                ("opt_a".to_owned(), 0.90),
                ("opt_b".to_owned(), 0.10),
            ]))),
            axis_answers: Arc::new(RwLock::new(BTreeMap::new())),
            escalation_code: Arc::new(RwLock::new(None)),
            stop_probability: Arc::new(RwLock::new(None)),
            step_requests: Arc::new(Mutex::new(Vec::new())),
            step_headers: Arc::new(Mutex::new(Vec::new())),
            reset_calls: Arc::new(Mutex::new(Vec::new())),
            step_gate: Arc::new(Mutex::new(None)),
        }
    }
}

pub(crate) struct MockCerebellumServer {
    pub(crate) base_url: String,
    pub(crate) cfg: MockCerebellumConfig,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockCerebellumServer {
    pub(crate) async fn start(
        cfg: MockCerebellumConfig,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let app = Router::new()
            .route("/health", get(handle_health))
            .route("/api/evaluate", post(handle_djev))
            .route("/v1/systemone", post(handle_typesafe_systemone))
            .route("/api/alpha/decisions", post(handle_openrouter_decisions))
            .route("/api/v1/models", get(handle_openrouter_models))
            .route("/v1beta/decisions", post(handle_gemini_decisions))
            .route("/v1/decisions", post(handle_openai_decisions))
            .route("/v1/chat/completions", post(handle_openai))
            .route("/step", post(handle_action_chunk))
            .route("/reset", post(handle_reset))
            .route("/custom", post(handle_custom))
            .route("/custom/health", get(handle_health))
            .route("/custom/reset", post(handle_reset))
            .with_state(cfg.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });

        Ok(Self {
            base_url: format!("http://{addr}"),
            cfg,
            shutdown_tx: Some(tx),
            task,
        })
    }

    pub(crate) async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}

async fn wait_step_gate(cfg: &MockCerebellumConfig) {
    let gate = cfg.step_gate.lock().await.take();
    if let Some(gate) = gate {
        gate.enter_and_wait().await;
    }
}

async fn maybe_delay_and_fail(cfg: &MockCerebellumConfig) -> Option<(StatusCode, Json<Value>)> {
    let delay = cfg.delay_ms.load(Ordering::Relaxed);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    if cfg.fail_requests.load(Ordering::Relaxed) {
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "injected mock cerebellum failure" })),
        ));
    }
    None
}

async fn handle_health(State(cfg): State<MockCerebellumConfig>) -> (StatusCode, Json<Value>) {
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn handle_djev(
    State(cfg): State<MockCerebellumConfig>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cfg.step_requests.lock().await.push(payload.clone());
    wait_step_gate(&cfg).await;
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    let configured_choice = cfg
        .selected_option
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let probs = cfg
        .probabilities
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let esc = cfg
        .escalation_code
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    // Respect the request's valid action choices (just like a real DJev server).
    let (choice, effective_probs) = if let Some(choices) = payload
        .get("questions")
        .and_then(Value::as_array)
        .and_then(|qs| {
            qs.iter()
                .find(|q| q.get("name").and_then(Value::as_str) == Some("action"))
        })
        .and_then(|q| q.get("choices"))
        .and_then(Value::as_object)
        && !choices.contains_key(&configured_choice)
    {
        let first = choices.keys().next().cloned().unwrap_or(configured_choice);
        let mut p = BTreeMap::new();
        p.insert(first.clone(), 0.95_f32);
        (first, p)
    } else {
        (configured_choice, probs)
    };

    let mut answers = serde_json::Map::new();
    answers.insert(
        "action".to_owned(),
        json!({
            "choice": choice,
            "probabilities": effective_probs,
            "candidate_mass": 1.0,
        }),
    );
    // Echo configured axis choice or first choice for every dynamic Body-declared `axis:*` question!
    let custom_axes = cfg
        .axis_answers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(questions) = payload.get("questions").and_then(Value::as_array) {
        for q in questions {
            if let Some(name) = q.get("name").and_then(Value::as_str)
                && let Some(axis_name) = name.strip_prefix("axis:")
                && let Some(choices) = q.get("choices").and_then(Value::as_object)
            {
                if let Some((chosen, axis_probs)) = custom_axes.get(axis_name)
                    && choices.contains_key(chosen)
                {
                    answers.insert(
                        name.to_owned(),
                        json!({
                            "choice": chosen,
                            "probabilities": axis_probs,
                            "confidence": axis_probs.get(chosen).copied().unwrap_or(0.95),
                        }),
                    );
                } else if let Some((first_key, _)) = choices.iter().next() {
                    answers.insert(
                        name.to_owned(),
                        json!({ "choice": first_key, "confidence": 0.95 }),
                    );
                }
            }
        }
    }
    answers.insert(
        "escalation".to_owned(),
        json!({ "choice": esc.unwrap_or_else(|| "none".to_owned()), "confidence": 0.95 }),
    );
    (StatusCode::OK, Json(json!({ "answers": answers })))
}

fn record_headers(headers: &HeaderMap) -> BTreeMap<String, String> {
    headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
        })
        .collect()
}

async fn handle_typesafe_systemone(
    State(cfg): State<MockCerebellumConfig>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cfg.step_headers.lock().await.push(record_headers(&headers));
    cfg.step_requests.lock().await.push(payload.clone());
    wait_step_gate(&cfg).await;
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    let configured_choice = cfg
        .selected_option
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let probs = cfg
        .probabilities
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let esc = cfg
        .escalation_code
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let (choice, effective_probs) = if let Some(criteria) = payload
        .pointer("/questions/action/criteria")
        .and_then(Value::as_object)
        && !criteria.contains_key(&configured_choice)
    {
        let first = criteria.keys().next().cloned().unwrap_or(configured_choice);
        let mut p = BTreeMap::new();
        p.insert(first.clone(), 0.96_f32);
        (first, p)
    } else {
        (configured_choice, probs)
    };

    let mut answers = serde_json::Map::new();
    if payload.pointer("/questions/action").is_some() {
        answers.insert(
            "action".to_owned(),
            json!({
                "type": "choice",
                "choice": choice,
                "confidence": 0.96,
                "probabilities": effective_probs,
            }),
        );
    }
    if let Some(questions) = payload.get("questions").and_then(Value::as_object) {
        for (name, q) in questions {
            if (name.starts_with("axis:") || name.starts_with("group"))
                && let Some(criteria) = q.get("criteria").and_then(Value::as_object)
                && let Some((first_key, _)) = criteria.iter().next()
            {
                answers.insert(
                    name.clone(),
                    json!({ "type": "choice", "choice": first_key, "confidence": 0.95 }),
                );
            }
        }
        if questions.contains_key("escalation") {
            answers.insert(
                "escalation".to_owned(),
                json!({
                    "type": "choice",
                    "choice": esc.unwrap_or_else(|| "none".to_owned()),
                    "confidence": 0.99,
                }),
            );
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "model": payload.get("model").and_then(Value::as_str).unwrap_or("jev-1.14.0"),
            "answers": answers,
            "usage": { "input_tokens": 120, "cached_tokens": 64 }
        })),
    )
}

async fn handle_openrouter_decisions(
    State(cfg): State<MockCerebellumConfig>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    // Mirror real OpenRouter / Liquid Decisions schema enforcement: every choice question must
    // carry >= 2 options (`A Choice needs at least 2 options.`), otherwise HTTP 422.
    if let Some(questions) = payload.get("questions").and_then(Value::as_object) {
        for (q_name, q_val) in questions {
            let count = q_val
                .get("criteria")
                .and_then(Value::as_object)
                .map_or(0, serde_json::Map::len);
            if count < 2 {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "error": {
                            "message": "A Choice needs at least 2 options.",
                            "type": "invalid_request_error",
                            "param": format!("questions.{q_name}.criteria")
                        }
                    })),
                );
            }
        }
    }
    let (status, Json(mut body)) =
        handle_typesafe_systemone(State(cfg), headers, Json(payload)).await;
    if let Some(answers) = body.as_object_mut().and_then(|o| o.remove("answers")) {
        body["choices"] = answers;
    }
    (status, Json(body))
}

async fn handle_gemini_decisions(
    State(cfg): State<MockCerebellumConfig>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let flat = cfg.gemini_flat_response.load(Ordering::Relaxed);
    let (status, Json(mut body)) =
        handle_typesafe_systemone(State(cfg), headers, Json(payload)).await;
    if status != StatusCode::OK {
        return (status, Json(body));
    }
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "usage".to_owned(),
            json!({ "total_input_tokens": 150, "cached_tokens": 40 }),
        );
        if flat && let Some(Value::Object(ans)) = obj.remove("answers") {
            for (k, v) in ans {
                obj.insert(k, v);
            }
        }
    }
    (status, Json(body))
}

async fn handle_openai_decisions(
    State(cfg): State<MockCerebellumConfig>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cfg.step_headers.lock().await.push(record_headers(&headers));
    cfg.step_requests.lock().await.push(payload.clone());
    wait_step_gate(&cfg).await;
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    let configured_choice = cfg
        .selected_option
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let probs = cfg
        .probabilities
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let esc = cfg
        .escalation_code
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let mut answers = Vec::new();
    if let Some(questions) = payload.get("questions").and_then(Value::as_array) {
        for q in questions {
            let name = q.get("name").and_then(Value::as_str).unwrap_or("");
            let choice_values: Vec<String> = q
                .get("choices")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("value").and_then(Value::as_str).map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if name == "action" {
                let picked = if choice_values.contains(&configured_choice) {
                    configured_choice.clone()
                } else {
                    choice_values
                        .first()
                        .cloned()
                        .unwrap_or_else(|| configured_choice.clone())
                };
                let prob_arr: Vec<Value> = if probs.contains_key(&picked) {
                    probs
                        .iter()
                        .map(|(k, v)| json!({ "value": k, "probability": v }))
                        .collect()
                } else {
                    vec![json!({ "value": picked, "probability": 0.94 })]
                };
                answers.push(json!({
                    "name": name,
                    "choice": picked,
                    "confidence": 0.94,
                    "probabilities": prob_arr,
                }));
            } else if name == "escalation" {
                answers.push(json!({
                    "name": name,
                    "choice": esc.clone().unwrap_or_else(|| "none".to_owned()),
                    "confidence": 0.99,
                }));
            } else if let Some(first) = choice_values.first() {
                answers.push(json!({
                    "name": name,
                    "choice": first,
                    "confidence": 0.95,
                }));
            }
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "model": payload.get("model").and_then(Value::as_str).unwrap_or("gpt-6-luna"),
            "answers": answers,
            "usage": { "input_tokens": 110, "cached_tokens": 30 }
        })),
    )
}

async fn handle_openrouter_models(
    State(cfg): State<MockCerebellumConfig>,
) -> (StatusCode, Json<Value>) {
    cfg.models_fetch_count.fetch_add(1, Ordering::Relaxed);
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    (
        StatusCode::OK,
        Json(json!({
            "data": [
                {
                    "id": "liquid/d1.3-ultra",
                    "name": "LiquidAI: D1.3 Ultra",
                    "context_length": 128_000,
                    "created": 1_796_700_000,
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["decisions"]
                    },
                    "pricing": { "prompt": "0.000000042", "completion": "0" }
                },
                {
                    "id": "openrouter/free-text-decision",
                    "name": "OpenRouter: Free Text Decision",
                    "context_length": 64_000,
                    "created": 1_796_600_000,
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["decisions"]
                    },
                    "pricing": { "prompt": "0", "completion": "0" }
                },
                {
                    "id": "google/gemini-decision-1",
                    "name": "Google: Gemini Decision 1",
                    "context_length": 1_048_576,
                    "created": 1_796_500_000,
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["decisions"]
                    },
                    "pricing": { "prompt": "0.0000002", "completion": "0" }
                }
            ]
        })),
    )
}

async fn handle_openai(
    State(cfg): State<MockCerebellumConfig>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cfg.step_requests.lock().await.push(payload);
    wait_step_gate(&cfg).await;
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    let choice = cfg
        .selected_option
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let esc = cfg
        .escalation_code
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let content = serde_json::to_string(&json!({
        "selected_option_id": choice,
        "axis_choices": {},
        "params": { "source": "mock_openai" },
        "confidence": 0.93,
        "escalation": {
            "code": esc,
            "urgency": "normal",
            "halt_cerebellum": false,
            "reason": null
        }
    }))
    .unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({
            "choices": [{ "message": { "role": "assistant", "content": content } }]
        })),
    )
}

async fn handle_action_chunk(
    State(cfg): State<MockCerebellumConfig>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cfg.step_requests.lock().await.push(payload.clone());
    wait_step_gate(&cfg).await;
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    let space_id = payload
        .pointer("/chunk_spec/action_space_id")
        .and_then(Value::as_str)
        .unwrap_or("arm_7dof_v1");
    let dt_ms = payload
        .pointer("/chunk_spec/dt_ms")
        .and_then(Value::as_u64)
        .unwrap_or(50);
    let horizon = usize::try_from(
        payload
            .pointer("/chunk_spec/horizon")
            .and_then(Value::as_u64)
            .unwrap_or(2)
            .clamp(1, 16),
    )
    .unwrap_or(2);
    let steps: Vec<Vec<f32>> = (0..horizon)
        .map(|i| {
            let step = f32::from(u16::try_from(i).unwrap_or(0));
            vec![0.1 + step * 0.05, 0.2 + step * 0.05]
        })
        .collect();
    let stop_p = *cfg
        .stop_probability
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
        StatusCode::OK,
        Json(json!({
            "chunk_id": "chk_1",
            "dt_ms": dt_ms,
            "action_space_id": space_id,
            "steps": steps,
            "stop_probability": stop_p,
        })),
    )
}

async fn handle_custom(
    State(cfg): State<MockCerebellumConfig>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cfg.step_requests.lock().await.push(payload.clone());
    wait_step_gate(&cfg).await;
    if let Some(err) = maybe_delay_and_fail(&cfg).await {
        return err;
    }
    let choice = cfg
        .selected_option
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    (
        StatusCode::OK,
        Json(json!({
            "request_id": payload.get("request_id").and_then(Value::as_str).unwrap_or("r1"),
            "cerebellum_id": "custom_mock",
            "directive_revision": payload.get("directive_revision").and_then(Value::as_u64).unwrap_or(1),
            "step_sequence": payload.get("step_sequence").and_then(Value::as_u64).unwrap_or(1),
            "latency_ms": 5,
            "decision": {
                "mode": "discrete_choice",
                "selected_option_id": choice,
                "axis_choices": {},
                "params": {}
            },
            "confidence": { "top1_probability": 0.95 },
            "escalation": {}
        })),
    )
}

async fn handle_reset(
    State(cfg): State<MockCerebellumConfig>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let sid = payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    cfg.reset_calls.lock().await.push(sid);
    (StatusCode::OK, Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------
// Real Loopback WebSocket Mock Body Client (`om-body/0-beta` + `OMBF`)
// ---------------------------------------------------------------------------

pub(crate) type MockToolOverride = (bool, String, Option<u64>);
pub(crate) type MockSenseOverride = (Value, Vec<DiscreteOption>);

pub(crate) struct MockWsBody {
    pub(crate) ack: BodyHandshakeAck,
    out_tx: mpsc::Sender<Message>,
    pub(crate) executes: Arc<Mutex<Vec<BodyExecuteCommand>>>,
    pub(crate) controls: Arc<Mutex<Vec<BodyControlCommand>>>,
    pub(crate) projection_contexts: Arc<Mutex<Vec<BodyProjectionContext>>>,
    pub(crate) activities: Arc<Mutex<Vec<BodyActivityEvent>>>,
    pub(crate) tool_calls: Arc<Mutex<Vec<BodyInvokeToolCommand>>>,
    pub(crate) tool_cancels: Arc<Mutex<Vec<BodyToolCancelCommand>>>,
    pub(crate) tool_delay_ms: Arc<AtomicU64>,
    pub(crate) tool_gate: Arc<Mutex<Option<BarrierGate>>>,
    pub(crate) control_ack_delay_ms: Arc<AtomicU64>,
    pub(crate) control_ack_gate: Arc<Mutex<Option<BarrierGate>>>,
    pub(crate) next_tool_override: Arc<Mutex<Option<MockToolOverride>>>,
    pub(crate) sense_with_media: Arc<AtomicBool>,
    pub(crate) sense_override: Arc<Mutex<Option<MockSenseOverride>>>,
    cancel: CancelToken,
    task: tokio::task::JoinHandle<()>,
}

impl MockWsBody {
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn connect(
        ws_addr: SocketAddr,
        bearer_token: &str,
        handshake: BodyHandshake,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let url = format!("ws://{ws_addr}/v1/body");
        let mut req: Request<()> = url.into_client_request()?;
        req.headers_mut().insert(
            http::header::AUTHORIZATION,
            format!("Bearer {bearer_token}").parse()?,
        );
        let (ws_stream, _) = connect_async(req).await?;
        let (mut sink, mut stream) = ws_stream.split();

        let hs_text =
            serde_json::to_string(&BodyInboundEnvelope::Handshake(Box::new(handshake.clone())))?;
        sink.send(Message::Text(hs_text.into())).await?;

        let ack = match tokio::time::timeout(Duration::from_secs(5), stream.next()).await? {
            Some(Ok(Message::Text(txt))) => {
                match serde_json::from_str::<BodyOutboundEnvelope>(&txt)? {
                    BodyOutboundEnvelope::HandshakeAck(ack) => ack,
                    other => return Err(format!("expected handshake_ack, got {other:?}").into()),
                }
            }
            other => return Err(format!("unexpected handshake response: {other:?}").into()),
        };

        let (out_tx, mut out_rx) = mpsc::channel::<Message>(128);
        let executes = Arc::new(Mutex::new(Vec::new()));
        let controls = Arc::new(Mutex::new(Vec::new()));
        let projection_contexts = Arc::new(Mutex::new(Vec::new()));
        let activities = Arc::new(Mutex::new(Vec::new()));
        let tool_calls = Arc::new(Mutex::new(Vec::new()));
        let tool_cancels = Arc::new(Mutex::new(Vec::new()));
        let tool_delay_ms = Arc::new(AtomicU64::new(0));
        let tool_gate: Arc<Mutex<Option<BarrierGate>>> = Arc::new(Mutex::new(None));
        let control_ack_delay_ms = Arc::new(AtomicU64::new(0));
        let control_ack_gate: Arc<Mutex<Option<BarrierGate>>> = Arc::new(Mutex::new(None));
        let next_tool_override: Arc<Mutex<Option<MockToolOverride>>> = Arc::new(Mutex::new(None));
        let sense_with_media = Arc::new(AtomicBool::new(false));
        let sense_override: Arc<Mutex<Option<MockSenseOverride>>> = Arc::new(Mutex::new(None));
        let cancel = CancelToken::new();

        let executes_bg = Arc::clone(&executes);
        let projection_contexts_bg = Arc::clone(&projection_contexts);
        let activities_bg = Arc::clone(&activities);
        let controls_bg = Arc::clone(&controls);
        let tool_calls_bg = Arc::clone(&tool_calls);
        let tool_cancels_bg = Arc::clone(&tool_cancels);
        let delay_bg = Arc::clone(&tool_delay_ms);
        let tool_gate_bg = Arc::clone(&tool_gate);
        let control_ack_delay_bg = Arc::clone(&control_ack_delay_ms);
        let control_ack_gate_bg = Arc::clone(&control_ack_gate);
        let override_bg = Arc::clone(&next_tool_override);
        let sense_media_bg = Arc::clone(&sense_with_media);
        let sense_override_bg = Arc::clone(&sense_override);
        let tx_bg = out_tx.clone();
        let cancel_bg = cancel.clone();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel_bg.cancelled() => {
                        let _ = sink.send(Message::Close(None)).await;
                        break;
                    }
                    maybe_msg = out_rx.recv() => {
                        let Some(msg) = maybe_msg else { break; };
                        if sink.send(msg).await.is_err() { break; }
                    }
                    maybe_in = stream.next() => {
                        let Some(Ok(msg)) = maybe_in else { break; };
                        if let Message::Text(txt) = msg
                            && let Ok(env) = serde_json::from_str::<BodyOutboundEnvelope>(&txt)
                        {
                            match env {
                                BodyOutboundEnvelope::Execute(cmd) => {
                                    let seq = cmd.sequence;
                                    executes_bg.lock().await.push(cmd);
                                    let ack_env = BodyInboundEnvelope::ExecuteAck(BodyExecuteAck {
                                        sequence: seq,
                                        status: BodyExecuteStatus::Accepted,
                                        reason: None,
                                    });
                                    if let Ok(s) = serde_json::to_string(&ack_env) {
                                        let _ = tx_bg.send(Message::Text(s.into())).await;
                                    }
                                }
                                BodyOutboundEnvelope::Control(cmd) => {
                                    let ack = BodyInboundEnvelope::ControlAck {
                                        mode: cmd.mode, directive_revision: cmd.directive_revision, control_revision: 0,
                                        held: matches!(cmd.mode, om_ext_embodied::BodyControlMode::SafetyLock | om_ext_embodied::BodyControlMode::EmergencyHold | om_ext_embodied::BodyControlMode::Manual),
                                    };
                                    controls_bg.lock().await.push(cmd);
                                    let ack_gate = control_ack_gate_bg.lock().await.take();
                                    let ack_delay = control_ack_delay_bg.load(Ordering::Relaxed);
                                    if let Ok(s) = serde_json::to_string(&ack) {
                                        if let Some(gate) = ack_gate {
                                            let tx_delayed = tx_bg.clone();
                                            tokio::spawn(async move {
                                                gate.enter_and_wait().await;
                                                let _ = tx_delayed.send(Message::Text(s.into())).await;
                                            });
                                        } else if ack_delay > 0 {
                                            let tx_delayed = tx_bg.clone();
                                            tokio::spawn(async move {
                                                tokio::time::sleep(Duration::from_millis(ack_delay)).await;
                                                let _ = tx_delayed.send(Message::Text(s.into())).await;
                                            });
                                        } else {
                                            let _ = tx_bg.send(Message::Text(s.into())).await;
                                        }
                                    }
                                }
                                BodyOutboundEnvelope::Sense(BodySenseRequest { request_id, include_media, .. }) => {
                                    let mut frames = Vec::new();
                                    if include_media || sense_media_bg.load(Ordering::Relaxed) {
                                        let frame_id = format!("frm_{request_id}");
                                        let header = MediaFrameHeader {
                                            frame_id: frame_id.clone(),
                                            stream_id: "primary_rgb".to_owned(),
                                            sequence: 900,
                                            timestamp_ms: 1_796_738_000_000,
                                            mime: "image/jpeg".to_owned(),
                                            width: Some(64),
                                            height: Some(64),
                                        };
                                        if let Ok(bin) = MediaFrameCodec::encode(&header, MediaKindByte::Image, TINY_JPEG) {
                                            let _ = tx_bg.send(Message::Binary(bin)).await;
                                        }
                                        frames.push(om_ext_embodied::MediaFrameRef {
                                            frame_id,
                                            stream_id: "primary_rgb".to_owned(),
                                            mime: "image/jpeg".to_owned(),
                                            width: Some(64),
                                            height: Some(64),
                                            data_base64: None,
                                        });
                                    }
                                    let (sense_state, sense_options) = sense_override_bg
                                        .lock()
                                        .await
                                        .clone()
                                        .unwrap_or_else(|| (json!({ "observed": true }), Vec::new()));
                                    let res = BodyInboundEnvelope::SenseResult {
                                        request_id,
                                        perception: Box::new(BodyPerceptionFrame {
                                            projection: None,
                                            control_revision: 0,
                                            sequence: 900,
                                            timestamp_ms: 1_796_738_000_000,
                                            summary_text: "fresh sense snapshot".to_owned(),
                                            state: sense_state,
                                            tensors: Vec::new(),
                                            frames,
                                            cues: Vec::new(),
                                            active_execution: None,
                                            options: sense_options,
                                        }),
                                    };
                                    if let Ok(s) = serde_json::to_string(&res) {
                                        let _ = tx_bg.send(Message::Text(s.into())).await;
                                    }
                                }
                                BodyOutboundEnvelope::InvokeTool(cmd) => {
                                    let call_id = cmd.call_id.clone();
                                    let tool_name = cmd.tool_name.clone();
                                    let args = cmd.args.clone();
                                    tool_calls_bg.lock().await.push(cmd);
                                    let tx_tool = tx_bg.clone();
                                    let d_ms = delay_bg.load(Ordering::Relaxed);
                                    let gate = tool_gate_bg.lock().await.take();
                                    let override_val = override_bg.lock().await.take();
                                    tokio::spawn(async move {
                                        if let Ok(s) = serde_json::to_string(&BodyInboundEnvelope::ToolProgress(BodyToolProgress {
                                            call_id: call_id.clone(),
                                            message: Some(format!("running {tool_name}")),
                                        })) {
                                            let _ = tx_tool.send(Message::Text(s.into())).await;
                                        }
                                        if let Some(gate) = gate {
                                            gate.enter_and_wait().await;
                                        }
                                        if d_ms > 0 {
                                            tokio::time::sleep(Duration::from_millis(d_ms)).await;
                                        }
                                        let (is_error, text, dialogue_watermark) =
                                            override_val.unwrap_or_else(|| {
                                                (
                                                    false,
                                                    format!("tool {tool_name} completed with args {args}"),
                                                    None,
                                                )
                                            });
                                        let res = BodyInboundEnvelope::ToolResult(BodyToolResult {
                                            call_id,
                                            parts: vec![BodyToolPart::Text { text }],
                                            is_error,
                                            dialogue_watermark,
                                        });
                                        if let Ok(s) = serde_json::to_string(&res) {
                                            let _ = tx_tool.send(Message::Text(s.into())).await;
                                        }
                                    });
                                }
                                BodyOutboundEnvelope::ToolCancel(cmd) => {
                                    tool_cancels_bg.lock().await.push(cmd);
                                }
                                BodyOutboundEnvelope::ProjectionContext(ctx) => {
                                    projection_contexts_bg.lock().await.push(ctx);
                                }
                                BodyOutboundEnvelope::Activity(ev) => {
                                    activities_bg.lock().await.push(ev);
                                }
                                BodyOutboundEnvelope::Ping { timestamp_ms } => {
                                    if let Ok(s) = serde_json::to_string(&BodyInboundEnvelope::Pong { timestamp_ms }) {
                                        let _ = tx_bg.send(Message::Text(s.into())).await;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            ack,
            out_tx,
            executes,
            controls,
            projection_contexts,
            activities,
            tool_calls,
            tool_cancels,
            tool_delay_ms,
            tool_gate,
            control_ack_delay_ms,
            control_ack_gate,
            next_tool_override,
            sense_with_media,
            sense_override,
            cancel,
            task,
        })
    }

    pub(crate) async fn arm_tool_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (gate, entered_rx, release_tx) = BarrierGate::pair();
        *self.tool_gate.lock().await = Some(gate);
        (entered_rx, release_tx)
    }

    pub(crate) async fn arm_control_ack_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (gate, entered_rx, release_tx) = BarrierGate::pair();
        *self.control_ack_gate.lock().await = Some(gate);
        (entered_rx, release_tx)
    }

    pub(crate) async fn send_perception(&self, frame: BodyPerceptionFrame) -> TestResult {
        let txt = serde_json::to_string(&BodyInboundEnvelope::Perception(Box::new(frame)))?;
        self.out_tx.send(Message::Text(txt.into())).await?;
        Ok(())
    }

    pub(crate) async fn send_media_frame(
        &self,
        header: &MediaFrameHeader,
        bytes: &[u8],
    ) -> TestResult {
        let bin = MediaFrameCodec::encode(header, MediaKindByte::Image, bytes)?;
        self.out_tx.send(Message::Binary(bin)).await?;
        Ok(())
    }

    pub(crate) async fn send_event(&self, event: BodyEvent) -> TestResult {
        let txt = serde_json::to_string(&BodyInboundEnvelope::Event(event))?;
        self.out_tx.send(Message::Text(txt.into())).await?;
        Ok(())
    }

    pub(crate) async fn disconnect(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

/// Helper to build a generic zero-prior Body handshake.
pub(crate) fn make_handshake(
    body_id: &str,
    require_safety_unlock: bool,
    modes: Vec<ActionMode>,
    domain_tools: Vec<proto::capability::CapabilitySpec>,
) -> BodyHandshake {
    BodyHandshake {
        protocol_version: BODY_PROTOCOL_VERSION.to_owned(),
        body_id: body_id.to_owned(),
        display_name: format!("Mock Body {body_id}"),
        kind_label: Some("synthetic".to_owned()),
        description: Some("Synthetic test body".to_owned()),
        domain_interface: None,
        requires: Vec::new(),
        supported_action_modes: modes,
        supports_projection_context: false,
        default_activity: None,
        cerebellum_guidance: None,
        observation_schema: None,
        action_space_spec: None,
        directive_params_schema: None,
        media_streams: vec![om_ext_embodied::MediaStreamSpec {
            stream_id: "primary_rgb".to_owned(),
            media_kind: "image".to_owned(),
            mime: "image/jpeg".to_owned(),
            width: Some(64),
            height: Some(64),
            max_rate_hz: 10,
        }],
        decision_axes: vec![om_ext_embodied::DecisionAxisSpec {
            name: "speed_mode".to_owned(),
            instructions: "Select speed".to_owned(),
            choices: BTreeMap::from([
                ("careful".to_owned(), "Careful".to_owned()),
                ("fast".to_owned(), "Fast".to_owned()),
            ]),
            min_hold_ms: None,
            switch_margin: None,
        }],
        escalation_codes: vec!["goal_done".to_owned(), "blocked".to_owned()],
        domain_tools,
        non_actuating_tools: Vec::new(),
        tool_blob_inputs: Vec::new(),
        skills: Vec::new(),
        disconnect_policy: om_ext_embodied::DisconnectPolicy::Stop,
        require_safety_unlock,
        watchdog_ms: Some(3_000),
        hysteresis_hint: None,
        max_rate_hz: 20,
    }
}

/// Polls `pred` up to `timeout` returning `true` if satisfied.
pub(crate) async fn wait_until<F, Fut>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pred().await {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10).min(deadline - now)).await;
    }
}
