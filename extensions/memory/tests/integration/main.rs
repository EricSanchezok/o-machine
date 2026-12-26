// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live loopback `GatewayServer` + `WS /v1/extension` + `SqliteBackend` end-to-end integration
//! tests for `om-ext-memory`:
//! 1. Manifest least-privilege permissions (`extension.toml`), `memory.test_config`, `memory.status`,
//!    explicit `remember`, `BeforeInfer` 3-hook automatic recall with per-turn memoized embedding,
//!    `memory__drill_down` lossless `EventStore` recovery, `memory__forget` Foreground-only guard,
//!    and `memory.search(explain: true)`.
//! 2. Semantic-free `bank` & Default-Deny Bot ACL isolation across `Foreground`, internal `Bot`
//!    (`owner == None`), and extension-owned `Bot` (`owner == Some("ext:social")`) + dynamic
//!    `memory.acl.set` unlocking read-only `share/public` and read-write `peer/alice`.
//! 3. Live hot configuration reload via `ExtensionHandler::on_config_changed` and full typed
//!    `MemoryControlClient` roundtrips.

mod cold_path;
mod warm_path;

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::bot::BotSender;
use kernel::capability::Caller;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, KernelError, OracleErrorKind, SystemClock};
use om_ext_memory::{
    BankAclGrantInput, BankAclResolver, BankPermission, CandidateQueryOpts, Dreamer, DreamerInit,
    E5_SMALL_INT8_BUNDLE, EdgeKind, Embedder, EmbedderMode, EmbeddingCalibration, EpisodeRecord,
    GatewayBotMetaProvider, GatewaySlotPublisher, GatewayTextGenerator, LocalOnnxEmbedder,
    LocalOnnxReranker, MEMORY_CAPABILITY_GROUP, MMARCO_MINILM_INT8_BUNDLE, MemoryAclGetRequest,
    MemoryAclSetRequest, MemoryBackend as _, MemoryControlClient as _, MemoryEntityListRequest,
    MemoryEpisodeListRequest, MemoryForgetRequest, MemoryGraphRequest, MemoryInspectRequest,
    MemoryKind, MemoryListRequest, MemoryManager, MemoryManagerInit, MemoryOrigin,
    MemoryRememberRequest, MemoryRuntimeConfig, MemorySearchRequest, ProviderStatus, RecallEngine,
    RecallQuery, Reranker, RerankerMode, Result as MemoryResult, SlotPublisher, SqliteBackend,
    TOOL_DRILL_DOWN, TOOL_FORGET, TOOL_RECALL, TOOL_REMEMBER, TextGenerator, WarmObserver,
    WarmObserverInit, WriteMemoryInput, dot_product, ensure_model_bundle, resolve_hf_endpoint,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::TimelineSubmitRequest;
use proto::event::{AssistantTurn, Event, EventKind, Part, Priority, Source};
use proto::{BotId, ExtensionConfigSnapshot, ExtensionManifest, PlaneAccess, SourceId};
use sdk::{CancelToken, ClientConfig, ExtensionClient, ExtensionHandler as _, OMachineClient};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn Error>>;

/// Deterministic counting embedder proving per-turn memoization across sibling `BeforeInfer` hooks.
struct CountingTestEmbedder {
    mode: RwLock<EmbedderMode>,
    status_override: RwLock<Option<ProviderStatus>>,
    query_calls: AtomicUsize,
}

impl CountingTestEmbedder {
    fn new() -> Self {
        Self {
            mode: RwLock::new(EmbedderMode::LocalOnnx),
            status_override: RwLock::new(None),
            query_calls: AtomicUsize::new(0),
        }
    }

    fn set_status_override(&self, override_status: Option<ProviderStatus>) {
        *self
            .status_override
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = override_status;
    }

    fn query_calls(&self) -> usize {
        self.query_calls.load(Ordering::SeqCst)
    }

    fn vec_for(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        let mut v = vec![0.85, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        if lower.contains("stalls") || lower.contains("eliminated") {
            v[5] = 0.5268;
        } else if lower.contains("wal") {
            v[4] = 0.5268;
        } else if lower.contains("forbidden") {
            v[6] = 0.5268;
        } else if lower.contains("read-only") {
            v[7] = 0.5268;
        } else if lower.contains("espresso") || lower.contains("咖啡") || lower.contains("coffee")
        {
            v[1] = 0.5268;
        } else if lower.contains("helios") || lower.contains("roadmap") {
            v[2] = 0.5268;
        } else if lower.contains("alice") || lower.contains("garden") || lower.contains("tea") {
            v[3] = 0.5268;
        } else {
            v[1] = -0.3;
            v[2] = -0.3;
            v[3] = -0.3;
        }
        v
    }
}

#[async_trait]
impl Embedder for CountingTestEmbedder {
    fn model_id(&self) -> &'static str {
        "test-e5-small"
    }

    fn dim(&self) -> usize {
        8
    }

    fn status(&self) -> ProviderStatus {
        if let Some(ref forced) = *self
            .status_override
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return forced.clone();
        }
        match *self
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            EmbedderMode::Disabled => ProviderStatus::Disabled,
            EmbedderMode::LocalOnnx => ProviderStatus::Ready,
        }
    }

    fn apply_config(&self, config: &MemoryRuntimeConfig) {
        *self
            .mode
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = config.embedder;
        if config.embedder == EmbedderMode::Disabled {
            self.set_status_override(None);
        }
    }

    async fn embed_query(&self, text: &str) -> MemoryResult<Option<Vec<f32>>> {
        if self.status() != ProviderStatus::Ready {
            return Ok(None);
        }
        self.query_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Self::vec_for(text)))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        if self.status() != ProviderStatus::Ready {
            return Ok(vec![None; texts.len()]);
        }
        Ok(texts.iter().map(|t| Some(Self::vec_for(t))).collect())
    }
}

pub(crate) type ColdPromptRouter = Arc<dyn Fn(&str, &str) -> Result<String, String> + Send + Sync>;

pub(crate) struct ScriptedOracle {
    turns: RwLock<VecDeque<Vec<CapabilityCall>>>,
    seen_contexts: RwLock<Vec<String>>,
    extraction_responses: RwLock<VecDeque<Result<String, String>>>,
    seen_extraction_prompts: RwLock<Vec<String>>,
    cold_router: RwLock<Option<ColdPromptRouter>>,
}

impl ScriptedOracle {
    fn new(turns: Vec<Vec<CapabilityCall>>) -> Self {
        Self {
            turns: RwLock::new(turns.into()),
            seen_contexts: RwLock::new(Vec::new()),
            extraction_responses: RwLock::new(VecDeque::new()),
            seen_extraction_prompts: RwLock::new(Vec::new()),
            cold_router: RwLock::new(None),
        }
    }

    pub(crate) fn set_cold_router(&self, router: ColdPromptRouter) {
        *self
            .cold_router
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(router);
    }

    pub(crate) fn push_turn(&self, calls: Vec<CapabilityCall>) {
        self.turns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(calls);
    }

    pub(crate) fn push_extraction_response(&self, resp: Result<String, String>) {
        self.extraction_responses
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(resp);
    }

    pub(crate) fn take_seen_contexts(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .seen_contexts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(crate) fn seen_extraction_prompts(&self) -> Vec<String> {
        self.seen_extraction_prompts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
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
        let mut system_rendered = String::new();
        for part in &req.context.system {
            if let Part::Text { text } = part {
                system_rendered.push_str(text);
                system_rendered.push('\n');
            }
        }
        let mut user_rendered = String::new();
        for item in &req.context.items {
            if let EventKind::User { parts } = item {
                for part in parts {
                    if let Part::Text { text } = part {
                        user_rendered.push_str(text);
                        user_rendered.push('\n');
                    }
                }
            }
        }
        let rendered = format!("{system_rendered}{user_rendered}");

        if is_cold_dream_system(&system_rendered) {
            let router = self
                .cold_router
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let text = match router {
                Some(f) => f(&system_rendered, &user_rendered).map_err(|message| {
                    KernelError::Oracle {
                        kind: OracleErrorKind::Unavailable,
                        message,
                    }
                })?,
                None => r#"{"reasoning":"default","is_hypothetical_or_question":false,"relation":"unrelated","same_entity":false}"#.to_owned(),
            };
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text(text)],
                    calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                usage: mock_usage(),
                finish_reason: FinishReason::Stop,
            });
        }

        if system_rendered.contains("extracting long-term memories") {
            self.seen_extraction_prompts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(rendered);
            let scripted = self
                .extraction_responses
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| {
                    Ok(r#"{"episode_summary":"","episode_tags":[],"memories":[]}"#.to_owned())
                });
            let text = scripted.map_err(|message| KernelError::Oracle {
                kind: OracleErrorKind::Unavailable,
                message,
            })?;
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text(text)],
                    calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                usage: mock_usage(),
                finish_reason: FinishReason::Stop,
            });
        }

        self.seen_contexts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(rendered);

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
                    vec![Part::text("done")]
                } else {
                    Vec::new()
                },
                calls: next,
                reasoning: Vec::new(),
            },
            usage: mock_usage(),
            finish_reason,
        })
    }
}

fn is_cold_dream_system(system: &str) -> bool {
    system.contains("evaluating bi-temporal memory conflicts")
        || system.contains("consolidating canonical memory entities")
        || system.contains("synthesizing higher-order memory observations")
        || system.contains("compiling a standing mental model")
}

struct DisabledReranker;

#[async_trait]
impl Reranker for DisabledReranker {
    fn model_id(&self) -> &'static str {
        "none"
    }
    fn status(&self) -> ProviderStatus {
        ProviderStatus::Disabled
    }
    async fn score_pairs(
        &self,
        _query: &str,
        _passages: &[&str],
    ) -> MemoryResult<Option<Vec<f32>>> {
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_test_manager(
    db_path: std::path::PathBuf,
    backend: Arc<SqliteBackend>,
    embedder: Arc<CountingTestEmbedder>,
    ext_omachine: &OMachineClient,
    ext_source: &SourceId,
    fallback_config: MemoryRuntimeConfig,
    enable_observer: bool,
    enable_dreamer: bool,
    debounce_override: Option<Duration>,
) -> Arc<MemoryManager> {
    let reranker = Arc::new(DisabledReranker);
    let acl = Arc::new(BankAclResolver::new(
        Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
        Arc::new(GatewayBotMetaProvider::new(ext_omachine.clone())),
    ));
    let generator: Arc<dyn TextGenerator> =
        Arc::new(GatewayTextGenerator::new(ext_omachine.clone()));
    let observer = enable_observer.then(|| {
        Arc::new(WarmObserver::spawn(WarmObserverInit {
            omachine: ext_omachine.clone(),
            own_source_id: ext_source.clone(),
            backend: Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
            acl: Arc::clone(&acl),
            embedder: Arc::clone(&embedder) as Arc<dyn Embedder>,
            generator: Arc::clone(&generator),
            coordinator: None,
            initial_config: fallback_config.clone(),
            debounce_override,
        }))
    });
    let slots: Arc<dyn SlotPublisher> = Arc::new(GatewaySlotPublisher::new(ext_omachine.clone()));
    // Start at legacy 8 KiB so live E2E tests prove `on_session_features` negotiates 16 KiB.
    let host_slot_quota = Arc::new(AtomicUsize::new(
        proto::runtime::LEGACY_MAX_SLOT_BYTES_PER_EXTENSION,
    ));
    let dreamer = enable_dreamer.then(|| {
        Arc::new(Dreamer::spawn(DreamerInit {
            omachine: Some(ext_omachine.clone()),
            backend: Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
            embedder: Arc::clone(&embedder) as Arc<dyn Embedder>,
            generator,
            slots: Arc::clone(&slots),
            observer: observer.clone(),
            coordinator: None,
            host_slot_quota: Some(Arc::clone(&host_slot_quota)),
            initial_config: fallback_config.clone(),
        }))
    });
    Arc::new(MemoryManager::new(MemoryManagerInit {
        db_path,
        own_source_id: Some(ext_source.clone()),
        backend: backend as Arc<dyn om_ext_memory::MemoryBackend>,
        embedder: embedder as Arc<dyn Embedder>,
        reranker,
        coordinator: None,
        acl,
        observer,
        dreamer,
        slots: Some(slots),
        host_slot_quota: Some(host_slot_quota),
        fallback_config,
    }))
}

fn mock_usage() -> Usage {
    Usage {
        model: "mock/default".to_owned(),
        vendor: "mock".to_owned(),
        input_tokens: 100,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 20,
        reasoning_tokens: 0,
        cost_usd: None,
        ttft_ms: None,
        latency_ms: 1,
    }
}

pub(crate) struct MemoryE2eHarness {
    pub(crate) kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    pub(crate) bundle: StorageBundle,
    pub(crate) oracle: Arc<ScriptedOracle>,
    pub(crate) admin: OMachineClient,
    embedder: Arc<CountingTestEmbedder>,
    pub(crate) backend: Arc<SqliteBackend>,
    pub(crate) manager: Arc<MemoryManager>,
    ext_source: SourceId,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl MemoryE2eHarness {
    async fn start(root: &std::path::Path) -> Result<Self, Box<dyn Error>> {
        Self::start_inner(
            root,
            MemoryRuntimeConfig {
                reranker: RerankerMode::Disabled,
                ..MemoryRuntimeConfig::default()
            },
            false,
            false,
            None,
        )
        .await
    }

    pub(crate) async fn start_with_warm_observer(
        root: &std::path::Path,
        fallback_config: MemoryRuntimeConfig,
        debounce_override: Option<Duration>,
    ) -> Result<Self, Box<dyn Error>> {
        let h = Self::start_inner(root, fallback_config, true, false, debounce_override).await?;
        h.await_registered_and_flush().await?;
        Ok(h)
    }

    pub(crate) async fn start_with_full_pipeline(
        root: &std::path::Path,
        fallback_config: MemoryRuntimeConfig,
        debounce_override: Option<Duration>,
    ) -> Result<Self, Box<dyn Error>> {
        let h = Self::start_inner(root, fallback_config, true, true, debounce_override).await?;
        h.await_registered_and_flush().await?;
        Ok(h)
    }

    async fn await_registered_and_flush(&self) -> TestResult {
        wait_for_extension_registration(&self.kernel, &self.ext_source).await?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        while Instant::now() < deadline {
            if self.admin.memory_status().await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if !ready {
            return Err("memory extension control plane did not respond within 5s".into());
        }
        if let Some(obs) = self.manager.observer() {
            let _ = obs.flush_now().await;
        }
        Ok(())
    }

    async fn start_inner(
        root: &std::path::Path,
        fallback_config: MemoryRuntimeConfig,
        enable_observer: bool,
        enable_dreamer: bool,
        debounce_override: Option<Duration>,
    ) -> Result<Self, Box<dyn Error>> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_id = manifest.default_extension_id()?;
        let ext_perms = manifest.bind_permissions(&ext_id)?;
        let ext_source = ext_id.source_id();

        let bundle = StorageBundle::in_memory();
        let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            bundle
                .clone()
                .into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>),
        ));

        let admin_token = "tok_admin_mem_e2e";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let ext_token = "tok_ext_memory_e2e";
        kernel.gateway().set_memory_token(
            ext_token,
            TokenPolicy {
                source_id: ext_source.clone(),
                label: Some("memory-extension".to_owned()),
                planes: PlaneAccess {
                    data: false,
                    control: true,
                    extension: true,
                },
                extension: Some(ext_perms),
            },
        )?;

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

        let db_path = root.join("memory.db");
        let backend = Arc::new(SqliteBackend::open(&db_path).await?);
        let embedder = Arc::new(CountingTestEmbedder::new());
        let manager = build_test_manager(
            db_path,
            Arc::clone(&backend),
            Arc::clone(&embedder),
            &ext_omachine,
            &ext_source,
            fallback_config,
            enable_observer,
            enable_dreamer,
            debounce_override,
        );

        let registration =
            MemoryManager::registration(Source::new(ext_source.clone(), "extension"));
        let ext_client = ExtensionClient::connect(ext_omachine, registration);
        let ext_shutdown = CancelToken::new();
        let shutdown_bg = ext_shutdown.clone();
        let mgr_bg = Arc::clone(&manager);
        let ext_task = tokio::spawn(async move {
            ext_client.run(mgr_bg, shutdown_bg).await;
        });
        wait_for_extension_registration(&kernel, &ext_source).await?;

        Ok(Self {
            kernel,
            kernel_task,
            bundle,
            oracle,
            admin,
            embedder,
            backend,
            manager,
            ext_source,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    pub(crate) fn tool_name(&self, tool: &str) -> String {
        encode_remote_capability_name(&self.ext_source, MEMORY_CAPABILITY_GROUP, tool)
    }

    pub(crate) async fn wait_bot_idle(
        &self,
        bot_id: &BotId,
        min_assistant_turns: usize,
    ) -> Result<Vec<Event>, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let events = self
                .bundle
                .events
                .list_since(Timeline::Bot(bot_id.as_str()), 0, 200)
                .await?;
            let assistant_count = events
                .iter()
                .filter(|e| matches!(&e.kind, EventKind::Assistant(_)))
                .count();
            if assistant_count >= min_assistant_turns
                && let Some(rec) = self.kernel.bots().get(bot_id).await?
                && rec.status == BotStatus::Idle
            {
                return Ok(events);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err("bot did not finish turn in time".into())
    }

    pub(crate) async fn wait_foreground_turns(
        &self,
        min_assistant_turns: usize,
    ) -> Result<Vec<Event>, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let events = self
                .bundle
                .events
                .list_since(Timeline::Foreground, 0, 200)
                .await?;
            let assistant_count = events
                .iter()
                .filter(|e| matches!(&e.kind, EventKind::Assistant(_)))
                .count();
            if assistant_count >= min_assistant_turns {
                return Ok(events);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err("foreground turn did not finish in time".into())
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
async fn extension_plane_e2e_remember_before_infer_memoization_drill_down_and_forget() -> TestResult
{
    let dir = tempdir()?;
    let h = MemoryE2eHarness::start(dir.path()).await?;

    let probe = h.admin.memory_test_config().await?;
    assert!(probe.ok);
    assert_eq!(probe.backend, "sqlite");
    assert_eq!(probe.schema_version, 2);
    assert_eq!(h.admin.memory_status().await?.active_memories, 0);

    let mem_id = seed_foreground_memory_and_verify_control_rpcs(&h).await?;
    verify_before_infer_memoization_and_drill_down(&h, &mem_id).await?;
    verify_bot_forget_denied_and_operator_forget(&h, &mem_id).await?;

    h.shutdown().await;
    Ok(())
}

async fn seed_foreground_memory_and_verify_control_rpcs(
    h: &MemoryE2eHarness,
) -> Result<String, Box<dyn Error>> {
    h.oracle.push_turn(Vec::new());
    let receipt = h
        .admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text(
                "Morning coffee note: I always drink double shot espresso.",
            )],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("mem_e2e_seed_1".to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    let fg_events = h.wait_foreground_turns(1).await?;
    let seed_event_id = fg_events
        .iter()
        .find(|e| matches!(&e.kind, EventKind::User { .. }))
        .map_or(receipt.event_id, |e| e.id);
    let _ = h.oracle.take_seen_contexts();

    let remembered = h
        .admin
        .memory_remember(&MemoryRememberRequest {
            content: "User strictly prefers double shot espresso every morning".to_owned(),
            bank: Some("self/prefs".to_owned()),
            kind: MemoryKind::World,
            tags: vec!["preference".to_owned()],
            entities: vec!["Espresso".to_owned()],
            valid_from_ms: None,
            stream_key: Some("foreground".to_owned()),
            start_event_id: Some(seed_event_id),
            end_event_id: Some(seed_event_id),
        })
        .await?;
    assert!(remembered.created);
    let mem_id = remembered.memory.id;

    let inspected = h
        .admin
        .memory_inspect(&MemoryInspectRequest {
            memory_id: mem_id.clone(),
        })
        .await?;
    assert_eq!(inspected.detail.memory.id, mem_id);
    assert_eq!(inspected.detail.entities.len(), 1);

    let banks = h.admin.memory_bank_list().await?;
    assert_eq!(banks.banks.len(), 1);
    assert_eq!(banks.banks[0].bank, "self/prefs");

    let explained = h
        .admin
        .memory_search(&MemorySearchRequest {
            query: "早上喝什么咖啡".to_owned(),
            bank: None,
            kind: None,
            tags: Vec::new(),
            since_ms: None,
            until_ms: None,
            include_historical: false,
            limit: Some(5),
            explain: true,
            as_bot: None,
        })
        .await?;
    assert!(!explained.abstained);
    assert_eq!(explained.hits.len(), 1);
    assert!(explained.hits[0].explain.is_some());
    Ok(mem_id)
}

async fn verify_before_infer_memoization_and_drill_down(
    h: &MemoryE2eHarness,
    mem_id: &str,
) -> TestResult {
    let calls_before = h.embedder.query_calls();
    h.oracle.push_turn(vec![CapabilityCall::new(
        "fg_drill_1",
        h.tool_name(TOOL_DRILL_DOWN),
        json!({ "memory_id": mem_id }),
    )]);
    h.oracle.push_turn(Vec::new());

    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("给我推荐一杯早上提神的咖啡")],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("mem_e2e_recall_2".to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    let fg_after = h.wait_foreground_turns(3).await?;
    let seen = h.oracle.take_seen_contexts();

    assert!(
        seen.iter().any(|ctx| {
            ctx.contains("<recalled_memory scope=\"self\">") && ctx.contains("double shot espresso")
        }),
        "expected BeforeInfer to inject recalled espresso memory into Zone 3A; saw: {seen:?}"
    );
    assert_eq!(h.embedder.query_calls(), calls_before + 1);

    // Async `BeforeInfer` `touch_accessed` feedback loop must increment `access_count` & `last_accessed_ms`.
    let touch_deadline = Instant::now() + Duration::from_secs(5);
    let mut touched = false;
    while Instant::now() < touch_deadline {
        let inspected = h
            .admin
            .memory_inspect(&MemoryInspectRequest {
                memory_id: mem_id.to_owned(),
            })
            .await?;
        if inspected.detail.memory.access_count >= 1
            && inspected.detail.memory.last_accessed_ms.is_some()
        {
            touched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if !touched {
        return Err(
            "expected BeforeInfer injection to asynchronously update access_count and last_accessed_ms within 5s"
                .into(),
        );
    }

    let (drill_err, drill_text) =
        find_cap_result(&fg_after, "fg_drill_1").ok_or("missing fg_drill_1 result")?;
    assert!(!drill_err, "drill_down failed: {drill_text}");
    assert!(
        drill_text.starts_with("[transcript stream=foreground ")
            && drill_text.contains("count=1]")
            && drill_text.contains("Morning coffee note: I always drink double shot espresso."),
        "unexpected drill_down transcript format: {drill_text}"
    );
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn verify_bot_forget_denied_and_operator_forget(
    h: &MemoryE2eHarness,
    mem_id: &str,
) -> TestResult {
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("helper-bot", "Tests forget guard"),
        )
        .await?;
    h.oracle.push_turn(vec![CapabilityCall::new(
        "bot_forget_denied",
        h.tool_name(TOOL_FORGET),
        json!({ "memory_id": mem_id }),
    )]);
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Forget the espresso preference")],
            Priority::Normal,
            None,
        )
        .await?;
    let bot_events = h.wait_bot_idle(&bot.id, 2).await?;
    assert!(
        !h.kernel
            .capabilities()
            .bot_capabilities()
            .iter()
            .any(|c| c.name == h.tool_name(TOOL_FORGET)),
        "memory__forget must be hidden from Bot schemas at Stage-1"
    );
    let (forget_is_err, forget_msg) =
        find_cap_result(&bot_events, "bot_forget_denied").ok_or("missing bot_forget_denied")?;
    assert!(
        forget_is_err,
        "Bot must not be allowed to call memory__forget"
    );
    assert!(
        forget_msg.contains("[unauthorized]") && forget_msg.contains("Foreground"),
        "expected Stage-1 [unauthorized] rejection for Bot forget call, got: {forget_msg}"
    );

    // Invalid and inverted ISO date filters on `memory__recall` fail fast with [invalid_argument],
    // while Foreground `memory__forget` succeeds with a compact JSON receipt.
    let temp_mem = h
        .admin
        .memory_remember(&MemoryRememberRequest {
            content: "Temporary tea preference for foreground forget check".to_owned(),
            bank: Some("self/prefs".to_owned()),
            kind: MemoryKind::Experience,
            tags: Vec::new(),
            entities: Vec::new(),
            valid_from_ms: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
        })
        .await?;
    h.oracle.push_turn(vec![
        CapabilityCall::new(
            "fg_recall_bad_date",
            h.tool_name(TOOL_RECALL),
            json!({ "query": "espresso", "since": "not-a-date" }),
        ),
        CapabilityCall::new(
            "fg_recall_inverted",
            h.tool_name(TOOL_RECALL),
            json!({ "query": "espresso", "since": "2026-06-10", "until": "2026-06-01" }),
        ),
        CapabilityCall::new(
            "fg_forget_ok",
            h.tool_name(TOOL_FORGET),
            json!({ "memory_id": temp_mem.memory.id.as_str(), "reason": "no longer needed" }),
        ),
    ]);
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("validate dates and forget temp preference")],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("mem_e2e_fg_forget_4".to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    let fg_events = h.wait_foreground_turns(5).await?;
    let (bad_err, bad_msg) =
        find_cap_result(&fg_events, "fg_recall_bad_date").ok_or("missing fg_recall_bad_date")?;
    assert!(bad_err && bad_msg.contains("[invalid_argument]"));
    let (inv_err, inv_msg) =
        find_cap_result(&fg_events, "fg_recall_inverted").ok_or("missing fg_recall_inverted")?;
    assert!(inv_err && inv_msg.contains("[invalid_argument]") && inv_msg.contains("since"));
    let (fg_forget_err, fg_forget_text) =
        find_cap_result(&fg_events, "fg_forget_ok").ok_or("missing fg_forget_ok")?;
    assert!(!fg_forget_err, "Foreground forget failed: {fg_forget_text}");
    let fg_forget_json: serde_json::Value = serde_json::from_str(&fg_forget_text)?;
    assert_eq!(fg_forget_json["memory_id"], temp_mem.memory.id);
    assert_eq!(fg_forget_json["invalidated"], true);
    assert!(
        fg_forget_json["valid_to_utc"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')),
        "expected valid_to_utc receipt field: {fg_forget_json}"
    );

    let forgot = h
        .admin
        .memory_forget(&MemoryForgetRequest {
            memory_id: Some(mem_id.to_owned()),
            query: None,
            bank: None,
            reason: Some("switched to tea".to_owned()),
        })
        .await?;
    assert!(forgot.invalidated);

    assert_eq!(
        h.admin
            .memory_list(&MemoryListRequest::default())
            .await?
            .total,
        0
    );
    assert_eq!(
        h.admin
            .memory_list(&MemoryListRequest {
                include_historical: true,
                ..MemoryListRequest::default()
            })
            .await?
            .total,
        2
    );
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_default_deny_bot_acl_and_hot_config_reload() -> TestResult {
    let dir = tempdir()?;
    let h = MemoryE2eHarness::start(dir.path()).await?;

    seed_multi_bank_memories(&h).await?;
    verify_internal_bot_acl(&h).await?;
    verify_extension_bot_default_deny_and_dynamic_grant(&h).await?;
    verify_hot_config_reload(&h).await?;

    h.shutdown().await;
    Ok(())
}

async fn seed_multi_bank_memories(h: &MemoryE2eHarness) -> TestResult {
    for (bank, content) in [
        (
            "self/private",
            "Private diary: Helios launch budget is confidential",
        ),
        (
            "self/prefs",
            "Preference: concise bullet responses about Helios",
        ),
        ("work/helios", "Helios roadmap targets Q4 milestone"),
        (
            "share/public",
            "Public bio: Alice enjoys botanical garden tea",
        ),
        ("peer/alice", "Alice shared her garden oolong tea recipe"),
    ] {
        h.admin
            .memory_remember(&MemoryRememberRequest {
                content: content.to_owned(),
                bank: Some(bank.to_owned()),
                kind: MemoryKind::World,
                tags: Vec::new(),
                entities: Vec::new(),
                valid_from_ms: None,
                stream_key: None,
                start_event_id: None,
                end_event_id: None,
            })
            .await?;
    }
    Ok(())
}

async fn verify_internal_bot_acl(h: &MemoryE2eHarness) -> TestResult {
    let internal_bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("helios-engineer", "Maintains Helios roadmap"),
        )
        .await?;
    let int_acl = h
        .admin
        .memory_acl_get(&MemoryAclGetRequest {
            bot_id: internal_bot.id,
        })
        .await?;
    assert!(!int_acl.default_deny);
    assert!(
        int_acl
            .effective_read_patterns
            .contains(&"self/prefs".to_owned())
    );
    assert!(
        int_acl
            .effective_read_patterns
            .contains(&"work/helios".to_owned())
    );
    assert!(
        !int_acl
            .effective_read_patterns
            .contains(&"self/private".to_owned())
    );
    Ok(())
}

async fn verify_extension_bot_default_deny_and_dynamic_grant(h: &MemoryE2eHarness) -> TestResult {
    let peer_bot_id = verify_extension_bot_default_deny(h).await?;
    verify_extension_bot_after_acl_grant(h, &peer_bot_id).await
}

async fn verify_extension_bot_default_deny(h: &MemoryE2eHarness) -> Result<BotId, Box<dyn Error>> {
    let social_source = Source::new(SourceId::new("ext:social")?, "extension");
    let peer_bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Extension(social_source),
            proto::control::BotSpawnRequest::new(
                "peer-alice-host",
                "Hosts peer Alice chat about Helios",
            ),
        )
        .await?;
    let peer_acl0 = h
        .admin
        .memory_acl_get(&MemoryAclGetRequest {
            bot_id: peer_bot.id.clone(),
        })
        .await?;
    assert!(peer_acl0.default_deny);
    assert_eq!(peer_acl0.bot_owner, Some(SourceId::new("ext:social")?));
    assert_eq!(
        peer_acl0.effective_read_patterns,
        vec![format!("bot/{}", peer_bot.id)]
    );

    h.oracle.push_turn(vec![
        CapabilityCall::new(
            "peer_recall_blocked",
            h.tool_name(TOOL_RECALL),
            json!({ "query": "Alice garden tea", "bank": "share/public" }),
        ),
        CapabilityCall::new(
            "peer_write_blocked",
            h.tool_name(TOOL_REMEMBER),
            json!({ "content": "Alice prefers jasmine tea", "bank": "peer/alice" }),
        ),
    ]);
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &peer_bot.id,
            vec![Part::text("Ask about Alice tea")],
            Priority::Normal,
            None,
        )
        .await?;
    let ev_before = h.wait_bot_idle(&peer_bot.id, 2).await?;
    let (recall_err, recall_body) =
        find_cap_result(&ev_before, "peer_recall_blocked").ok_or("missing peer_recall_blocked")?;
    assert!(!recall_err);
    assert!(
        recall_body.starts_with("No matching memories found"),
        "expected compact empty recall text, got: {recall_body}"
    );

    let (write_err, _) =
        find_cap_result(&ev_before, "peer_write_blocked").ok_or("missing peer_write_blocked")?;
    assert!(
        write_err,
        "Default-Deny Bot must not write peer/alice before grant"
    );
    Ok(peer_bot.id)
}

async fn verify_extension_bot_after_acl_grant(
    h: &MemoryE2eHarness,
    peer_bot_id: &BotId,
) -> TestResult {
    let set_resp = h
        .admin
        .memory_acl_set(&MemoryAclSetRequest {
            bot_id: peer_bot_id.clone(),
            grant: vec![
                BankAclGrantInput {
                    bank_pattern: "share/public".to_owned(),
                    permission: BankPermission::Read,
                },
                BankAclGrantInput {
                    bank_pattern: "peer/alice".to_owned(),
                    permission: BankPermission::ReadWrite,
                },
            ],
            revoke: Vec::new(),
            replace_all: false,
            source: Some("ext:social".to_owned()),
        })
        .await?;
    assert_eq!(set_resp.explicit_rules.len(), 2);

    let public_fg_mem = h
        .admin
        .memory_remember(&MemoryRememberRequest {
            content: "Public shared summary derived from Foreground tea chat".to_owned(),
            bank: Some("share/public".to_owned()),
            kind: MemoryKind::World,
            tags: Vec::new(),
            entities: Vec::new(),
            valid_from_ms: None,
            stream_key: Some("foreground".to_owned()),
            start_event_id: Some(1),
            end_event_id: Some(1),
        })
        .await?;

    h.oracle.push_turn(vec![
        CapabilityCall::new(
            "peer_recall_public_ok",
            h.tool_name(TOOL_RECALL),
            json!({
                "query": "Alice garden tea",
                "bank": "share/public",
                "since": "2020-01-01",
                "until": "2099-12-31"
            }),
        ),
        CapabilityCall::new(
            "peer_write_public_denied",
            h.tool_name(TOOL_REMEMBER),
            json!({ "content": "Attempted poisoning", "bank": "share/public" }),
        ),
        CapabilityCall::new(
            "peer_forged_stream_denied",
            h.tool_name(TOOL_REMEMBER),
            json!({
                "content": "Forged foreground pointer",
                "bank": "peer/alice",
                "stream_key": "foreground",
                "start_event_id": 1,
                "end_event_id": 5
            }),
        ),
        CapabilityCall::new(
            "peer_drill_down_fg_denied",
            h.tool_name(TOOL_DRILL_DOWN),
            json!({ "memory_id": public_fg_mem.memory.id }),
        ),
        CapabilityCall::new(
            "peer_write_alice_ok",
            h.tool_name(TOOL_REMEMBER),
            json!({
                "content": "Alice likes jasmine tea in summer",
                "bank": "peer/alice",
                "valid_from": "2026-06-15"
            }),
        ),
    ]);
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            peer_bot_id,
            vec![Part::text("Retry Alice tea operations")],
            Priority::Normal,
            None,
        )
        .await?;
    let ev_after = h.wait_bot_idle(peer_bot_id, 4).await?;
    assert_peer_bot_granted_results(&ev_after)
}

fn assert_peer_bot_granted_results(ev_after: &[Event]) -> TestResult {
    let (pub_ok_err, pub_ok_body) = find_cap_result(ev_after, "peer_recall_public_ok")
        .ok_or("missing peer_recall_public_ok")?;
    assert!(!pub_ok_err);
    assert!(
        pub_ok_body.starts_with("Found ")
            && pub_ok_body.contains("botanical garden tea")
            && !pub_ok_body.contains("has_embedding")
            && !pub_ok_body.contains("candidates_evaluated"),
        "expected compact markdown recall output without DTO noise: {pub_ok_body}"
    );

    let (pub_write_err, _) = find_cap_result(ev_after, "peer_write_public_denied")
        .ok_or("missing peer_write_public_denied")?;
    assert!(
        pub_write_err,
        "read-only grant on share/public must still block writes"
    );

    let (forged_err, forged_body) = find_cap_result(ev_after, "peer_forged_stream_denied")
        .ok_or("missing peer_forged_stream_denied")?;
    assert!(
        forged_err,
        "capability memory__remember must reject forged stream_key/event_id fields: {forged_body}"
    );

    let (drill_fg_err, drill_fg_body) = find_cap_result(ev_after, "peer_drill_down_fg_denied")
        .ok_or("missing peer_drill_down_fg_denied")?;
    assert!(
        drill_fg_err,
        "bot must never drill down into foreground timeline even via a readable shared bank: {drill_fg_body}"
    );

    let (alice_write_err, alice_write_body) =
        find_cap_result(ev_after, "peer_write_alice_ok").ok_or("missing peer_write_alice_ok")?;
    assert!(
        !alice_write_err
            && (alice_write_body.contains("\"action\":\"created\"")
                || alice_write_body.contains("\"action\":\"reinforced\""))
            && !alice_write_body.contains("has_embedding"),
        "read_write grant on peer/alice should succeed with compact receipt: {alice_write_body}"
    );
    Ok(())
}

async fn verify_hot_config_reload(h: &MemoryE2eHarness) -> TestResult {
    // PendingDownload keeps `test_config` healthy (`ok = true`); Unavailable surfaces `ok = false`.
    h.embedder
        .set_status_override(Some(ProviderStatus::PendingDownload));
    let pending_probe = h.admin.memory_test_config().await?;
    assert!(pending_probe.ok);
    assert_eq!(
        pending_probe.embedder_status,
        ProviderStatus::PendingDownload
    );

    h.embedder
        .set_status_override(Some(ProviderStatus::Unavailable {
            reason: "SHA-256 checksum mismatch".to_owned(),
        }));
    let failing_probe = h.admin.memory_test_config().await?;
    assert!(!failing_probe.ok);
    assert!(failing_probe.message.contains("SHA-256 checksum mismatch"));
    h.embedder.set_status_override(None);

    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "memory".to_owned(),
            schema_version: 1,
            revision: 2,
            values: BTreeMap::from([
                ("mode".to_owned(), json!("explicit_only")),
                ("embedder".to_owned(), json!("disabled")),
                ("max_inject_bytes".to_owned(), json!(1024)),
                ("recency_alpha".to_owned(), json!(0.25)),
            ]),
            secrets: BTreeMap::new(),
        }))
        .await;

    let status_hot = h.admin.memory_status().await?;
    assert_eq!(status_hot.config_revision, 2);
    assert_eq!(status_hot.config.max_inject_bytes, 1024);
    assert_eq!(status_hot.config.embedder, EmbedderMode::Disabled);
    assert_eq!(status_hot.embedder_status, ProviderStatus::Disabled);

    let probe_hot = h.admin.memory_test_config().await?;
    assert!(probe_hot.ok);
    assert_eq!(probe_hot.config_revision, 2);
    Ok(())
}

#[tokio::test]
#[ignore = "downloads ~258 MiB INT8 ONNX weights from Hugging Face to verify real local CPU inference"]
async fn real_onnx_multilingual_e5_and_mmarco_smoke() -> TestResult {
    let models_dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("onnx-smoke-cache");
    let cancel = CancelToken::new();

    let probe_start = std::time::Instant::now();
    let hf_endpoint = resolve_hf_endpoint(None).await;
    eprintln!(
        "[onnx-smoke] resolved HF endpoint: {hf_endpoint} ({} ms)",
        probe_start.elapsed().as_millis()
    );

    let e5_paths =
        ensure_model_bundle(&models_dir, &E5_SMALL_INT8_BUNDLE, &hf_endpoint, &cancel).await?;
    let mmarco_paths = ensure_model_bundle(
        &models_dir,
        &MMARCO_MINILM_INT8_BUNDLE,
        &hf_endpoint,
        &cancel,
    )
    .await?;

    let embedder = Arc::new(LocalOnnxEmbedder::new(EmbedderMode::LocalOnnx));
    embedder.load_from_paths(e5_paths).await?;
    assert_eq!(embedder.status(), ProviderStatus::Ready);

    let reranker = Arc::new(LocalOnnxReranker::new(RerankerMode::LocalOnnx));
    reranker.load_from_paths(mmarco_paths).await?;
    assert_eq!(reranker.status(), ProviderStatus::Ready);

    let (passage, p_vec, paraphrase_q, unrelated_q) =
        verify_real_onnx_scores(&embedder, &reranker).await?;
    verify_real_onnx_recall_engine(
        embedder,
        reranker,
        passage,
        &p_vec,
        paraphrase_q,
        unrelated_q,
    )
    .await
}

async fn verify_real_onnx_scores(
    embedder: &LocalOnnxEmbedder,
    reranker: &LocalOnnxReranker,
) -> Result<(&'static str, Vec<f32>, &'static str, &'static str), Box<dyn Error>> {
    let passage = "Morning ritual: double-shot espresso";
    let rust_passage = "The Rust workspace uses SQLite WAL with bundled FTS5 for local storage";
    let paraphrase_q = "我早上习惯喝双份浓缩咖啡";
    let rust_q = "这个 Rust 项目本地持久化用了什么数据库引擎";
    let unrelated_q = "明天上海会下雨吗";

    let t_pass = std::time::Instant::now();
    let passage_vecs = embedder
        .embed_passages(&[
            passage.to_owned(),
            rust_passage.to_owned(),
            "Daily morning habit: drinking two shots of espresso coffee".to_owned(),
        ])
        .await?;
    let passage_ms = t_pass.elapsed().as_millis();
    let p_vec = passage_vecs[0]
        .clone()
        .ok_or("missing real E5 passage embedding")?;
    let p_rust_vec = passage_vecs[1]
        .as_ref()
        .ok_or("missing real E5 rust passage embedding")?;
    let p_dup_vec = passage_vecs[2]
        .as_ref()
        .ok_or("missing real E5 dup passage embedding")?;
    assert_eq!(p_vec.len(), 384);

    let t_q = std::time::Instant::now();
    let q_para = embedder
        .embed_query(paraphrase_q)
        .await?
        .ok_or("missing paraphrase embedding")?;
    let q_ms = t_q.elapsed().as_millis();
    let q_rust = embedder
        .embed_query(rust_q)
        .await?
        .ok_or("missing rust query embedding")?;
    let q_unrel = embedder
        .embed_query(unrelated_q)
        .await?
        .ok_or("missing unrelated embedding")?;

    let sim_para = dot_product(&q_para, &p_vec);
    let sim_rust = dot_product(&q_rust, p_rust_vec);
    let sim_unrel_coffee = dot_product(&q_unrel, &p_vec);
    let sim_unrel_rust = dot_product(&q_unrel, p_rust_vec);
    let sim_pp_dup = dot_product(&p_vec, p_dup_vec);
    let sim_pp_unrel = dot_product(&p_vec, p_rust_vec);

    let t_rerank = std::time::Instant::now();
    let para_scores = reranker
        .score_pairs(paraphrase_q, &[passage, rust_passage])
        .await?
        .ok_or("missing rerank scores for paraphrase")?;
    let rust_scores = reranker
        .score_pairs(rust_q, &[rust_passage, passage])
        .await?
        .ok_or("missing rerank scores for rust")?;
    let unrel_scores = reranker
        .score_pairs(unrelated_q, &[passage, rust_passage])
        .await?
        .ok_or("missing rerank scores for unrelated")?;
    let rerank_ms = t_rerank.elapsed().as_millis();

    eprintln!(
        "[onnx-smoke] E5 cosine: coffee_para={sim_para:.4}, rust_para={sim_rust:.4}, \
         unrel_coffee={sim_unrel_coffee:.4}, unrel_rust={sim_unrel_rust:.4}, \
         pp_dup={sim_pp_dup:.4}, pp_unrel={sim_pp_unrel:.4}\n\
         [onnx-smoke] mmarco prob: coffee_para={:.4} (vs rust={:.4}), rust_para={:.4} (vs coffee={:.4}), \
         unrel_coffee={:.4}, unrel_rust={:.4}\n\
         [onnx-smoke] latency: embed_query={q_ms}ms, embed_3_passages={passage_ms}ms, rerank_6_pairs={rerank_ms}ms",
        para_scores[0],
        para_scores[1],
        rust_scores[0],
        rust_scores[1],
        unrel_scores[0],
        unrel_scores[1],
    );

    assert!(sim_para >= 0.84 && sim_rust >= 0.84);
    assert!(sim_unrel_coffee < 0.82 && sim_unrel_rust < 0.82);
    assert!(sim_pp_dup >= 0.94 && sim_pp_unrel < 0.84);
    assert!(para_scores[0] >= 0.80 && rust_scores[0] >= 0.30);
    assert!(unrel_scores[0] < 0.05 && unrel_scores[1] < 0.05);
    Ok((passage, p_vec, paraphrase_q, unrelated_q))
}

async fn verify_real_onnx_recall_engine(
    embedder: Arc<LocalOnnxEmbedder>,
    reranker: Arc<LocalOnnxReranker>,
    passage: &str,
    p_vec: &[f32],
    paraphrase_q: &str,
    unrelated_q: &str,
) -> TestResult {
    let db_dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(db_dir.path().join("real_onnx.db")).await?);
    let now_ms = 1_733_529_600_000_i64;
    backend
        .remember(WriteMemoryInput {
            bank: "self/prefs".to_owned(),
            kind: MemoryKind::World,
            content: passage.to_owned(),
            tags: vec!["preference".to_owned()],
            entities: vec!["Espresso".to_owned()],
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: Some(p_vec.to_vec()),
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let engine = RecallEngine::new(backend, embedder, reranker);
    let base_opts = CandidateQueryOpts {
        allowed_bank_patterns: vec!["self/*".to_owned()],
        requested_bank_pattern: None,
        kind: None,
        tags: Vec::new(),
        since_ms: None,
        until_ms: None,
        include_historical: false,
        limit: 5,
    };

    let hit_resp = engine
        .search(&RecallQuery {
            query: paraphrase_q.to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: base_opts.clone(),
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(!hit_resp.abstained);
    assert_eq!(hit_resp.hits.len(), 1);

    let miss_resp = engine
        .search(&RecallQuery {
            query: unrelated_q.to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: base_opts,
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(miss_resp.abstained);
    assert_eq!(miss_resp.hits, Vec::new());
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_visualization_rpcs_and_control_introspection() -> TestResult {
    let dir = tempdir()?;
    let h = MemoryE2eHarness::start(dir.path()).await?;

    // 1. Live `control.list` exposes self-described `memory.*` visualization actions.
    let services = h.admin.runtime().controls().await?;
    let mem_svc = services
        .iter()
        .find(|svc| svc.namespace == "memory")
        .ok_or("missing memory control service in control.list")?;
    for expected in ["graph", "entity.list", "episode.list"] {
        assert!(
            mem_svc.actions.iter().any(|a| a.name == expected),
            "expected action '{expected}' in memory control service"
        );
    }

    // 2. Seed two linked memories + causal edge + episode, then call the 3 visualization RPCs.
    let m1 = h
        .admin
        .memory_remember(&MemoryRememberRequest {
            content: "O-Machine uses SQLite WAL mode for concurrent reads".to_owned(),
            bank: Some("work/o-machine".to_owned()),
            kind: MemoryKind::World,
            tags: vec!["architecture".to_owned()],
            entities: vec!["O-Machine".to_owned(), "SQLite".to_owned()],
            valid_from_ms: None,
            stream_key: Some("foreground".to_owned()),
            start_event_id: Some(1),
            end_event_id: Some(2),
        })
        .await?
        .memory;
    let m2 = h
        .admin
        .memory_remember(&MemoryRememberRequest {
            content: "WAL mode eliminated read-write stalls in O-Machine".to_owned(),
            bank: Some("work/o-machine".to_owned()),
            kind: MemoryKind::Experience,
            tags: vec!["performance".to_owned()],
            entities: vec!["O-Machine".to_owned()],
            valid_from_ms: None,
            stream_key: Some("foreground".to_owned()),
            start_event_id: Some(3),
            end_event_id: Some(4),
        })
        .await?
        .memory;
    assert!(
        h.backend
            .add_memory_edge(&m2.id, &m1.id, EdgeKind::Causal, 0.85, 1_733_529_700_000)
            .await?
    );
    h.backend
        .upsert_episode(&EpisodeRecord {
            id: "ep_e2e_viz_1".to_owned(),
            stream_key: "foreground".to_owned(),
            bot_id: None,
            channel_id: None,
            start_event_id: 1,
            end_event_id: 4,
            started_at_ms: 1_733_529_600_000,
            ended_at_ms: 1_733_529_650_000,
            summary: "Discussed SQLite WAL concurrency architecture".to_owned(),
            tags: vec!["sqlite".to_owned()],
            status: "active".to_owned(),
        })
        .await?;

    let graph = h
        .admin
        .memory_graph(&MemoryGraphRequest {
            bank: Some("work/*".to_owned()),
            ..MemoryGraphRequest::default()
        })
        .await?;
    assert_eq!(graph.total_nodes, 2);
    assert!(!graph.truncated);
    assert_eq!(graph.nodes.len(), 2);
    assert!(graph.edges.iter().any(|e| e.edge_kind == EdgeKind::Causal));
    assert_eq!(graph.entities.len(), 2);
    assert_ne!(graph.memory_entities, Vec::new());

    let entities = h
        .admin
        .memory_entity_list(&MemoryEntityListRequest {
            bank: Some("work/*".to_owned()),
            query: Some("sqlite".to_owned()),
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert_eq!(entities.total, 1);
    assert_eq!(entities.entities[0].canonical_name, "SQLite");

    let episodes = h
        .admin
        .memory_episode_list(&MemoryEpisodeListRequest {
            stream_key: Some("foreground".to_owned()),
            ..MemoryEpisodeListRequest::default()
        })
        .await?;
    assert_eq!(episodes.total, 1);
    assert_eq!(episodes.episodes[0].id, "ep_e2e_viz_1");

    // Explicit graph edges may cross banks. A preview must not.
    let private_record = h
        .admin
        .memory_remember(&MemoryRememberRequest {
            content: "Private test note in a different bank".to_owned(),
            bank: Some("self/private".to_owned()),
            kind: MemoryKind::World,
            tags: vec![],
            entities: vec![],
            valid_from_ms: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
        })
        .await?
        .memory;
    assert!(
        h.backend
            .add_memory_edge(
                &m1.id,
                &private_record.id,
                EdgeKind::Causal,
                0.8,
                1_733_529_700_000
            )
            .await?
    );

    // Inspect both edge directions, including a linked record that becomes historical.
    let inspect_first = MemoryInspectRequest {
        memory_id: m1.id.clone(),
    };
    let inspect_second = MemoryInspectRequest {
        memory_id: m2.id.clone(),
    };
    let first = h.admin.memory_inspect(&inspect_first).await?;
    assert_eq!(first.peer_previews.get(&m2.id), Some(&m2.content));
    assert!(!first.peer_previews.contains_key(&private_record.id));
    let second = h.admin.memory_inspect(&inspect_second).await?;
    assert_eq!(second.peer_previews.get(&m1.id), Some(&m1.content));
    h.admin
        .memory_forget(&MemoryForgetRequest {
            memory_id: Some(m2.id),
            query: None,
            bank: None,
            reason: None,
        })
        .await?;
    let after_forget = h.admin.memory_inspect(&inspect_first).await?;
    assert!(after_forget.peer_previews.is_empty());

    h.shutdown().await;
    Ok(())
}

async fn wait_for_extension_registration(kernel: &Kernel, ext_source: &SourceId) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if kernel
            .gateway()
            .extension_session_epoch(ext_source)
            .is_some()
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("memory extension failed to register on WS /v1/extension".into())
}
