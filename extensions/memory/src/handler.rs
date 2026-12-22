// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`MemoryManager`] implementing [`sdk::ExtensionHandler`] across:
//! - Upcall #1 (`Capability`): `memory__recall`, `memory__drill_down`, `memory__remember`, `memory__forget`
//! - Upcall #3 (`Hook`): `BeforeInfer` named hooks `recall_self`, `recall_shared`, `recall_bot`
//! - Upcall #4 (`Signal`): `Events` (coreference + debounce extension), `Turns` (Foreground Warm
//!   Path debounce), & `Bots` (`BotMetaCache` invalidation + milestone ingestion)
//! - Upcall #5 (`Control`): 18 live `memory.*` RPCs including `test_config`, `search(explain)`, `acl.*`, `dream`, `models`, `model.{set,delete}`, `export`, `graph`, `entity.list`, and `episode.list`
//! - Live hot configuration reconciliation via `on_config_changed`.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec, InterruptPolicy,
    encode_remote_capability_name,
};
use proto::event::{Event, EventKind, EventStream, Part, Source};
use proto::hook::{
    BeforeInferOutput, BeforeInferPayload, HookFailurePolicy, HookInput, HookMeta, HookOutput,
    HookPoint,
};
use proto::runtime::{MAX_SLOT_BYTES_PER_EXTENSION, MAX_SLOTS_PER_EXTENSION, StaticSlot};
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalSpec, SignalTopic};
use proto::time::{format_utc_date, format_utc_rfc3339, parse_utc_date_or_rfc3339_ms};
use proto::wire::ExtensionRegistration;
use proto::{
    Actor, CapabilityOutput, ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot,
    SourceId, Value,
};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tracing::{debug, info, warn};

use crate::acl::{BankAclResolver, GatewayBotMetaProvider};
use crate::backend::{CandidateQueryOpts, ForgetMemoryInput, MemoryBackend, WriteMemoryInput};
use crate::bank::{bot_private_bank, validate_bank_pattern};
use crate::config::MemoryRuntimeConfig;
use crate::contract::{
    BANK_SELF_PRIVATE, CONTROL_ACL_GET, CONTROL_ACL_SET, CONTROL_BANK_LIST, CONTROL_DREAM,
    CONTROL_ENTITY_LIST, CONTROL_EPISODE_LIST, CONTROL_EXPORT, CONTROL_FORGET, CONTROL_GRAPH,
    CONTROL_INSPECT, CONTROL_LIST, CONTROL_MODEL_DELETE, CONTROL_MODEL_SET, CONTROL_MODELS,
    CONTROL_REMEMBER, CONTROL_SEARCH, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    DEFAULT_MENTAL_MODEL_SLOT_BYTES, EmbedderMode, HOOK_RECALL_BOT, HOOK_RECALL_SELF,
    HOOK_RECALL_SHARED, MAX_MENTAL_MODEL_PROMPT_BYTES, MEMORY_CAPABILITY_GROUP,
    MEMORY_CONTROL_NAMESPACE, MIN_MENTAL_MODEL_SLOT_BYTES, MemoryAclGetRequest,
    MemoryAclGetResponse, MemoryAclSetRequest, MemoryAclSetResponse, MemoryBankListResponse,
    MemoryConfigTestReport, MemoryDreamRequest, MemoryEntityListRequest, MemoryEpisodeListRequest,
    MemoryError, MemoryExportRequest, MemoryForgetRequest, MemoryForgetResponse,
    MemoryGraphRequest, MemoryInspectRequest, MemoryInspectResponse, MemoryKind, MemoryListRequest,
    MemoryModelDeleteRequest, MemoryModelDeleteResponse, MemoryModelSetRequest,
    MemoryModelSetResponse, MemoryModelsResponse, MemoryOrigin, MemoryRememberRequest,
    MemoryRememberResponse, MemorySearchRequest, MemoryStatusReport, MentalModelRecord,
    ProviderStatus, RerankerMode, Result, SIGNAL_DREAM_COMPLETED, SIGNAL_FORGOTTEN,
    SIGNAL_INGESTED, SIGNAL_UPDATED, TOOL_DRILL_DOWN, TOOL_FORGET, TOOL_RECALL, TOOL_REMEMBER,
    validate_mental_model_slug,
};
use crate::dream::{
    Dreamer, DreamerInit, GatewaySlotPublisher, SlotPublisher, clamp_markdown_bytes,
};
use crate::embed::{Embedder, Reranker};
use crate::export::export_memory_markdown;
use crate::model::{LocalOnnxEmbedder, LocalOnnxReranker, ModelRuntimeCoordinator};
use crate::observer::{GatewayTextGenerator, TextGenerator, WarmObserver, WarmObserverInit};
use crate::recall::{RecallEngine, RecallQuery, pack_recalled_memory_xml};
use crate::util::{current_unix_ms, format_utc_datetime, sha256_hex};

const BEFORE_INFER_HOOK_TIMEOUT_MS: u64 = 2_000;
const BEFORE_INFER_EMBED_TIMEOUT: Duration = Duration::from_millis(800);
const ACCESS_TOUCH_QUEUE_CAPACITY: usize = 64;
const DEFAULT_DRILL_DOWN_MAX_EVENTS: usize = 20;
const MAX_DRILL_DOWN_EVENTS: usize = 100;

/// Construction parameters for [`MemoryManager`].
pub struct MemoryManagerInit {
    /// Path to `memory.db` surfaced in `memory.status`.
    pub db_path: PathBuf,
    /// Authoritative Extension Plane `SourceId` (e.g. `ext:memory`) when known, used to render
    /// exact wire capability names in runtime error diagnostics.
    pub own_source_id: Option<SourceId>,
    /// Persistence and search backend (`SqliteBackend` by default).
    pub backend: Arc<dyn MemoryBackend>,
    /// Dense embedding provider (`LocalOnnxEmbedder` in production, deterministic mocks in tests).
    pub embedder: Arc<dyn Embedder>,
    /// Cross-encoder reranker (`LocalOnnxReranker` in production, deterministic mocks in tests).
    pub reranker: Arc<dyn Reranker>,
    /// Optional non-blocking ONNX download & async backfill coordinator (`Some` in production).
    pub coordinator: Option<Arc<ModelRuntimeCoordinator>>,
    /// Shared hierarchical bank ACL resolver (shared between hot hooks/capabilities and Warm Path).
    pub acl: Arc<BankAclResolver>,
    /// Optional non-blocking Warm Path `SignalBus` observer (`Some` in production).
    pub observer: Option<Arc<WarmObserver>>,
    /// Optional non-blocking Cold Path sleep-time `Dreamer` (`Some` in production).
    pub dreamer: Option<Arc<Dreamer>>,
    /// Optional kernel `StaticSlot` publisher used by `memory.model.{set,delete}` for synchronous
    /// slot updates and deletion (`Some` in production).
    pub slots: Option<Arc<dyn SlotPublisher>>,
    /// Optional shared lock serializing `memory.model.{set,delete}` against `Dreamer` Stage 3
    /// commits (defaults to a fresh lock when `None`).
    pub model_sync_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    /// Standalone fallback configuration used only when host declarative config is unavailable.
    pub fallback_config: MemoryRuntimeConfig,
}

struct AccessTouchWorker {
    tx: tokio::sync::mpsc::Sender<(Vec<String>, i64)>,
    cancel: sdk::CancelToken,
    handle: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl AccessTouchWorker {
    fn spawn(backend: Arc<dyn MemoryBackend>) -> Self {
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<(Vec<String>, i64)>(ACCESS_TOUCH_QUEUE_CAPACITY);
        let cancel = sdk::CancelToken::new();
        let worker_cancel = cancel.clone();
        let handle = tokio::runtime::Handle::try_current().ok().map(|rt| {
            rt.spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        () = worker_cancel.cancelled() => break,
                        maybe_batch = rx.recv() => {
                            let Some((hit_ids, accessed_ms)) = maybe_batch else {
                                break;
                            };
                            if let Err(err) = backend.touch_accessed(&hit_ids, accessed_ms).await {
                                debug!(error = %err, "non-fatal: failed to record BeforeInfer touch_accessed");
                            }
                        }
                    }
                }
            })
        });
        Self {
            tx,
            cancel,
            handle: tokio::sync::Mutex::new(handle),
        }
    }

    fn enqueue(&self, hit_ids: Vec<String>, accessed_ms: i64) {
        if let Err(err) = self.tx.try_send((hit_ids, accessed_ms)) {
            debug!(
                error = %err,
                "dropping best-effort BeforeInfer touch_accessed under queue saturation"
            );
        }
    }

    async fn shutdown(&self) {
        self.cancel.cancel();
        if let Some(task) = self.handle.lock().await.take() {
            let _ = task.await;
        }
    }
}

/// Top-level cognitive memory extension runtime implementing [`sdk::ExtensionHandler`].
pub struct MemoryManager {
    db_path: PathBuf,
    own_source_id: Option<SourceId>,
    backend: Arc<dyn MemoryBackend>,
    embedder: Arc<dyn Embedder>,
    reranker: Arc<dyn Reranker>,
    coordinator: Option<Arc<ModelRuntimeCoordinator>>,
    observer: Option<Arc<WarmObserver>>,
    dreamer: Option<Arc<Dreamer>>,
    slots: Option<Arc<dyn SlotPublisher>>,
    model_sync_lock: Arc<tokio::sync::Mutex<()>>,
    touch_worker: AccessTouchWorker,
    acl: Arc<BankAclResolver>,
    recall: Arc<RecallEngine>,
    fallback_config: MemoryRuntimeConfig,
    live_config: RwLock<MemoryRuntimeConfig>,
    config_revision: AtomicU64,
}

impl std::fmt::Debug for MemoryManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryManager")
            .field("db_path", &self.db_path)
            .field(
                "config_revision",
                &self.config_revision.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl MemoryManager {
    /// Constructs a [`MemoryManager`] with explicit backend, embedder, reranker, and Bot metadata
    /// providers (ideal for both production startup and deterministic tests).
    #[must_use]
    pub fn new(init: MemoryManagerInit) -> Self {
        let recall = Arc::new(RecallEngine::new(
            Arc::clone(&init.backend),
            Arc::clone(&init.embedder),
            Arc::clone(&init.reranker),
        ));
        let touch_worker = AccessTouchWorker::spawn(Arc::clone(&init.backend));
        let live_config = init.fallback_config.clone();
        Self {
            db_path: init.db_path,
            own_source_id: init.own_source_id,
            backend: init.backend,
            embedder: init.embedder,
            reranker: init.reranker,
            coordinator: init.coordinator,
            observer: init.observer,
            dreamer: init.dreamer,
            slots: init.slots,
            model_sync_lock: init
                .model_sync_lock
                .unwrap_or_else(|| Arc::new(tokio::sync::Mutex::new(()))),
            touch_worker,
            acl: init.acl,
            recall,
            fallback_config: init.fallback_config,
            live_config: RwLock::new(live_config),
            config_revision: AtomicU64::new(0),
        }
    }

    /// Production constructor wiring [`LocalOnnxEmbedder`], [`LocalOnnxReranker`],
    /// non-blocking [`ModelRuntimeCoordinator`], [`WarmObserver`], and [`GatewayBotMetaProvider`].
    #[must_use]
    pub fn with_local_onnx(
        db_path: PathBuf,
        models_dir: PathBuf,
        own_source_id: SourceId,
        backend: Arc<dyn MemoryBackend>,
        omachine: sdk::OMachineClient,
        fallback_config: MemoryRuntimeConfig,
        await_initial_config: bool,
    ) -> Self {
        let embedder = Arc::new(LocalOnnxEmbedder::new(fallback_config.embedder));
        let reranker = Arc::new(LocalOnnxReranker::new(fallback_config.reranker));
        let coordinator = Arc::new(ModelRuntimeCoordinator::spawn(
            models_dir,
            Arc::clone(&backend),
            Arc::clone(&embedder),
            Arc::clone(&reranker),
            fallback_config.clone(),
            await_initial_config,
        ));
        let acl = Arc::new(BankAclResolver::new(
            Arc::clone(&backend),
            Arc::new(GatewayBotMetaProvider::new(omachine.clone())),
        ));
        let generator: Arc<dyn TextGenerator> =
            Arc::new(GatewayTextGenerator::new(omachine.clone()));
        let slots: Arc<dyn SlotPublisher> = Arc::new(GatewaySlotPublisher::new(omachine.clone()));
        let model_sync_lock = Arc::new(tokio::sync::Mutex::new(()));
        let observer = Arc::new(WarmObserver::spawn(WarmObserverInit {
            omachine: omachine.clone(),
            own_source_id: own_source_id.clone(),
            backend: Arc::clone(&backend),
            acl: Arc::clone(&acl),
            embedder: Arc::clone(&embedder) as Arc<dyn Embedder>,
            generator: Arc::clone(&generator),
            coordinator: Some(Arc::clone(&coordinator)),
            initial_config: fallback_config.clone(),
            debounce_override: None,
        }));
        let dreamer = Arc::new(Dreamer::spawn(DreamerInit {
            omachine: Some(omachine),
            backend: Arc::clone(&backend),
            embedder: Arc::clone(&embedder) as Arc<dyn Embedder>,
            generator,
            slots: Arc::clone(&slots),
            observer: Some(Arc::clone(&observer)),
            coordinator: Some(Arc::clone(&coordinator)),
            model_sync_lock: Some(Arc::clone(&model_sync_lock)),
            initial_config: fallback_config.clone(),
        }));
        Self::new(MemoryManagerInit {
            db_path,
            own_source_id: Some(own_source_id),
            backend,
            embedder,
            reranker,
            coordinator: Some(coordinator),
            acl,
            observer: Some(observer),
            dreamer: Some(dreamer),
            slots: Some(slots),
            model_sync_lock: Some(model_sync_lock),
            fallback_config,
        })
    }

    /// Returns the attached [`WarmObserver`] handle when enabled.
    #[must_use]
    pub const fn observer(&self) -> Option<&Arc<WarmObserver>> {
        self.observer.as_ref()
    }

    /// Returns the attached [`Dreamer`] handle when enabled.
    #[must_use]
    pub const fn dreamer(&self) -> Option<&Arc<Dreamer>> {
        self.dreamer.as_ref()
    }

    /// Returns the currently active validated [`MemoryRuntimeConfig`].
    #[must_use]
    pub fn current_config(&self) -> MemoryRuntimeConfig {
        self.live_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the latest applied host declarative configuration revision (`0` if unmanaged).
    #[inline]
    #[must_use]
    pub fn config_revision(&self) -> u64 {
        self.config_revision.load(Ordering::Relaxed)
    }

    /// Gracefully stops any background runtime workers before closing [`SqliteBackend`].
    pub async fn shutdown(&self) {
        self.touch_worker.shutdown().await;
        if let Some(ref dreamer) = self.dreamer {
            dreamer.shutdown().await;
        }
        if let Some(ref observer) = self.observer {
            observer.shutdown().await;
        }
        if let Some(ref coordinator) = self.coordinator {
            coordinator.shutdown().await;
        }
    }

    /// Builds the complete [`ExtensionRegistration`] handshake for `WS /v1/extension`.
    #[must_use]
    pub fn registration(source: Source) -> ExtensionRegistration {
        ExtensionRegistration::new(source)
            .with_name("Cognitive Memory")
            .with_description(env!("CARGO_PKG_DESCRIPTION"))
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_capability_groups(Self::capability_groups())
            .with_hooks(Self::hooks())
            .with_signal_filter(SignalFilter::topics([
                SignalTopic::Events,
                SignalTopic::Turns,
                SignalTopic::Bots,
            ]))
            .with_signal_specs(Self::signal_specs())
            .with_control_services(Self::control_services())
    }

    /// Declares the single symmetric `memory` capability group (`AgentExposure::Both`, with
    /// `forget` narrowed to `AgentExposure::Foreground` at Stage-1 via `CapabilitySpec::exposure`
    /// and additionally defense-in-depth guarded in `handle_cap_forget`).
    #[must_use]
    pub fn capability_groups() -> Vec<CapabilityGroup> {
        vec![CapabilityGroup {
            name: MEMORY_CAPABILITY_GROUP.to_owned(),
            exposure: AgentExposure::Both,
            interface: proto::InterfaceContract::parse("memory@1.0").ok(),
            claim: Some(
                "Long-term cognitive memory: recall facts/decisions/preferences, drill down into original conversation transcripts, and record durable memories."
                    .to_owned(),
            ),
            instructions: Some(format!(
                "Use `{{{{tool:{TOOL_RECALL}}}}}` for deeper search beyond automatic `<recalled_memory>` snippets, `{{{{tool:{TOOL_DRILL_DOWN}}}}}` (`memory_id` or `episode_id`) to read the original conversation messages backing a memory, and `{{{{tool:{TOOL_REMEMBER}}}}}` to save durable facts, preferences, or decisions into a permitted bank."
            )),
            entries: vec![
                CapabilitySpec {
                    name: TOOL_RECALL.to_owned(),
                    description: "Search long-term memory across your permitted banks using hybrid semantic, keyword, graph, and temporal recall. Returns compact dated bullets with memory IDs for optional drill-down.".to_owned(),
                    params_schema: json!({
                        "type": "object",
                        "properties": {
                            "query": { "type": "string", "description": "Natural-language search query" },
                            "bank": { "type": "string", "description": "Optional exact bank path or '<prefix>/*' pattern (e.g. 'self/*', 'work/backend', 'share/*')" },
                            "kind": { "type": "string", "enum": ["world", "experience", "observation"], "description": "Optional memory kind filter: 'world' (objective facts/state), 'experience' (preferences/decisions/outcomes), or 'observation' (consolidated patterns)" },
                            "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional tag filter (matches memories containing any listed tag)" },
                            "since": { "type": "string", "description": "Optional inclusive lower UTC date ('YYYY-MM-DD') or RFC 3339 timestamp" },
                            "until": { "type": "string", "description": "Optional inclusive upper UTC date ('YYYY-MM-DD') or RFC 3339 timestamp" },
                            "include_historical": { "type": "boolean", "default": false, "description": "Set true to include superseded or forgotten historical memories (default false)" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 8, "description": "Maximum memories to return (default 8, max 50)" }
                        },
                        "required": ["query"],
                        "additionalProperties": false
                    }),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: CapabilityEffect::read_only(vec!["bank:{bank}".to_owned()]),
surface: proto::InvocationSurface::Direct,
                },
                CapabilitySpec {
                    name: TOOL_DRILL_DOWN.to_owned(),
                    description: "Read the original conversation messages backing a recalled `memory_id` or `episode_id` (specialist Bots may only drill down into their own session history).".to_owned(),
                    params_schema: json!({
                        "type": "object",
                        "properties": {
                            "memory_id": { "type": "string", "description": "Target memory ID from recall results (e.g. 'mem_...')" },
                            "episode_id": { "type": "string", "description": "Target episode ID (e.g. 'ep_...')" },
                            "max_events": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20, "description": "Maximum transcript events to return (default 20, max 100)" }
                        },
                        "additionalProperties": false
                    }),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: CapabilityEffect::read_only(vec![
                        "memory:{memory_id}".to_owned(),
                        "episode:{episode_id}".to_owned(),
                    ]),
surface: proto::InvocationSurface::Direct,
                },
                CapabilitySpec {
                    name: TOOL_REMEMBER.to_owned(),
                    description: "Explicitly save a durable, self-contained fact, preference, or decision into a permitted memory bank (Foreground defaults to 'self/private'; specialist Bots default to 'bot/<self>').".to_owned(),
                    params_schema: json!({
                        "type": "object",
                        "properties": {
                            "content": { "type": "string", "description": "Self-contained narrative statement with resolved names and dates" },
                            "bank": { "type": "string", "description": "Optional target hierarchical bank path (e.g. 'self/private', 'self/prefs', 'peer/<name>', 'self/projects/<name>', 'work/<team>', 'share/<topic>')" },
                            "kind": { "type": "string", "enum": ["world", "experience", "observation"], "default": "world", "description": "'world' for objective facts/state, 'experience' for preferences/decisions/outcomes, 'observation' for synthesized patterns" },
                            "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional concise lowercase tags for filtering" },
                            "entities": { "type": "array", "items": { "type": "string" }, "description": "Optional canonical entity names (people, projects, services) linked in memory" },
                            "valid_from": { "type": "string", "description": "Optional UTC date ('YYYY-MM-DD') or RFC 3339 timestamp when this fact became true" }
                        },
                        "required": ["content"],
                        "additionalProperties": false
                    }),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Atomic,
                    effect: CapabilityEffect::deferrable(Vec::new(), vec!["bank:{bank}".to_owned()]),
surface: proto::InvocationSurface::Direct,
                },
                CapabilitySpec {
                    name: TOOL_FORGET.to_owned(),
                    description: "Soft-invalidate a stale or corrected memory by exact `memory_id` (preferred) or search `query` (invalidates the single highest-ranked match—run `{{tool:recall}}` first when unsure).".to_owned(),
                    params_schema: json!({
                        "type": "object",
                        "properties": {
                            "memory_id": { "type": "string", "description": "Exact memory ID to invalidate (preferred to avoid deleting the wrong match)" },
                            "query": { "type": "string", "description": "Search query identifying the single top-ranked active memory to invalidate when memory_id is omitted" },
                            "bank": { "type": "string", "description": "Optional bank scope when locating by query" },
                            "reason": { "type": "string", "description": "Optional short note explaining why this memory was invalidated" }
                        },
                        "additionalProperties": false
                    }),
                    exposure: Some(AgentExposure::Foreground),
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Atomic,
                    effect: CapabilityEffect::deferrable(
                        vec!["bank:{bank}".to_owned(), "memory:{memory_id}".to_owned()],
                        vec!["bank:{bank}".to_owned(), "memory:{memory_id}".to_owned()],
                    ),
surface: proto::InvocationSurface::Direct,
                },
            ],
requires: Vec::new(),
        }]
    }

    /// Declares the 3 named `BotPolicy`-filterable `BeforeInfer` hooks (`FailOpen`).
    #[must_use]
    pub fn hooks() -> Vec<HookMeta> {
        vec![
            HookMeta::new(HOOK_RECALL_SELF, HookPoint::BeforeInfer)
                .with_priority(10)
                .with_timeout_ms(BEFORE_INFER_HOOK_TIMEOUT_MS)
                .with_on_error(HookFailurePolicy::FailOpen),
            HookMeta::new(HOOK_RECALL_SHARED, HookPoint::BeforeInfer)
                .with_priority(20)
                .with_timeout_ms(BEFORE_INFER_HOOK_TIMEOUT_MS)
                .with_on_error(HookFailurePolicy::FailOpen),
            HookMeta::new(HOOK_RECALL_BOT, HookPoint::BeforeInfer)
                .with_priority(30)
                .with_timeout_ms(BEFORE_INFER_HOOK_TIMEOUT_MS)
                .with_on_error(HookFailurePolicy::FailOpen),
        ]
    }

    /// Declares the live custom `SignalSpec` catalog (`memory.ingested`, `memory.updated`,
    /// `memory.forgotten`, `memory.dream.completed`).
    #[must_use]
    pub fn signal_specs() -> Vec<SignalSpec> {
        let contract =
            proto::SignalContract::new(MEMORY_CONTROL_NAMESPACE, proto::ContractVersion::new(1, 0))
                .ok();
        let attach = |mut spec: SignalSpec| {
            spec.contract.clone_from(&contract);
            spec
        };
        vec![
            attach(SignalSpec::new(SIGNAL_INGESTED).with_description(
                "Emitted when the Warm Path Observer ingests new or reinforced memories from a tape span",
            )),
            attach(SignalSpec::new(SIGNAL_UPDATED)
                .with_description("Emitted when an explicit memory is created or reinforced")),
            attach(SignalSpec::new(SIGNAL_FORGOTTEN)
                .with_description("Emitted when an active memory is bi-temporally invalidated")),
            attach(SignalSpec::new(SIGNAL_DREAM_COMPLETED).with_description(
                "Emitted when Cold Path Dreamer finishes conflict resolution, consolidation, and StaticSlot compilation",
            )),
        ]
    }

    /// Declares the self-described `memory.*` Control Plane service (`18` live actions).
    #[must_use]
    pub fn control_services() -> Vec<ControlServiceSpec> {
        let mut spec = ControlServiceSpec::new(MEMORY_CONTROL_NAMESPACE)
            .with_description(
                "Cognitive long-term memory inspection, graph/entity/episode visualization, search/explain diagnostics, explicit writes, and semantic-free Bot bank ACL management",
            )
            .with_actions(vec![
                    ControlActionSpec::new(
                        CONTROL_STATUS,
                        "Return live SQLite counts, cache readiness, provider status, and active config",
                    ),
                    ControlActionSpec::new(
                        CONTROL_TEST_CONFIG,
                        "Health probe backing ext.config.test (SQLite integrity + provider readiness)",
                    ),
                    ControlActionSpec::new(
                        CONTROL_SEARCH,
                        "Run hybrid cognitive recall with optional per-channel explain diagnostics",
                    ),
                    ControlActionSpec::new(
                        CONTROL_LIST,
                        "List stored memories filtered by bank, kind, tag, and active/historical status",
                    ),
                    ControlActionSpec::new(
                        CONTROL_INSPECT,
                        "Inspect one memory record with linked entities, graph edges, and episode evidence",
                    ),
                    ControlActionSpec::new(
                        CONTROL_REMEMBER,
                        "Write an explicit operator memory with write-time deduplication",
                    ),
                    ControlActionSpec::new(
                        CONTROL_FORGET,
                        "Bi-temporally soft-invalidate a memory by ID or query",
                    ),
                    ControlActionSpec::new(
                        CONTROL_ACL_GET,
                        "Read explicit bot_bank_acl rules and resolved effective read/write banks for a Bot",
                    ),
                    ControlActionSpec::new(
                        CONTROL_ACL_SET,
                        "Atomically grant, revoke, or replace bank ACL patterns for a specialist Bot",
                    ),
                    ControlActionSpec::new(
                        CONTROL_BANK_LIST,
                        "List all distinct hierarchical memory banks with active and historical counts",
                    ),
                    ControlActionSpec::new(
                        CONTROL_DREAM,
                        "Run immediate Cold Path sleep-time consolidation and diff-gated StaticSlot compilation",
                    ),
                    ControlActionSpec::new(
                        CONTROL_MODELS,
                        "List standing compiled mental models, dirty flags, and StaticSlot byte utilization",
                    ),
                    ControlActionSpec::new(
                        CONTROL_MODEL_SET,
                        "Create or update a standing mental model definition and per-model StaticSlot byte budget",
                    ),
                    ControlActionSpec::new(
                        CONTROL_MODEL_DELETE,
                        "Delete a standing mental model and remove its projected kernel StaticSlot",
                    ),
                    ControlActionSpec::new(
                        CONTROL_EXPORT,
                        "Export standing mental models and memories into deterministic Markdown",
                    ),
                    ControlActionSpec::new(
                        CONTROL_GRAPH,
                        "Query a self-contained associative memory graph snapshot with nodes, edges, and linked entities",
                    ),
                    ControlActionSpec::new(
                        CONTROL_ENTITY_LIST,
                        "List canonical entities with aliases filtered by bank, kind, query, and active status",
                    ),
                    ControlActionSpec::new(
                        CONTROL_EPISODE_LIST,
                        "List tape-anchored L2 episodes filtered by stream, Bot, status, and time window",
                    ),
                ]);
        spec.interface = proto::InterfaceContract::new(
            MEMORY_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )
        .ok();
        vec![spec]
    }

    async fn handle_before_infer(
        &self,
        hook_id: &str,
        payload: BeforeInferPayload,
    ) -> Result<HookOutput> {
        let query_text = extract_parts_text(&payload.trigger_parts);
        if query_text.trim().is_empty() || payload.remaining_bytes == 0 {
            return Ok(HookOutput::BeforeInfer(BeforeInferOutput::default()));
        }

        let access = self.acl.resolve_actor(&payload.actor).await?;
        let known_banks = if hook_id == HOOK_RECALL_SHARED {
            self.backend.list_bank_names().await?
        } else {
            Vec::new()
        };
        let allowed_patterns = access.hook_read_patterns(hook_id, &payload.actor, &known_banks);
        if allowed_patterns.is_empty() {
            return Ok(HookOutput::BeforeInfer(BeforeInferOutput::default()));
        }

        let cfg = self.current_config();
        let budget = payload.remaining_bytes.min(cfg.max_inject_bytes);
        let resp = self
            .recall
            .search(&RecallQuery {
                query: query_text,
                actor_key: Some(actor_key(&payload.actor)),
                opts: CandidateQueryOpts {
                    allowed_bank_patterns: allowed_patterns,
                    requested_bank_pattern: None,
                    kind: None,
                    tags: Vec::new(),
                    since_ms: None,
                    until_ms: None,
                    include_historical: false,
                    limit: 6,
                },
                now_ms: payload.now_ms,
                recency_alpha: cfg.recency_alpha,
                allow_fast_skip: true,
                use_coreference: true,
                explain: false,
                embed_timeout: Some(BEFORE_INFER_EMBED_TIMEOUT),
                limit: 6,
            })
            .await?;

        let scope = match hook_id {
            HOOK_RECALL_SELF => "self",
            HOOK_RECALL_SHARED => "shared",
            HOOK_RECALL_BOT => "bot",
            _ => "memory",
        };
        let inject_texts = if resp.abstained || resp.hits.is_empty() {
            Vec::new()
        } else {
            pack_recalled_memory_xml(&resp.hits, scope, budget)
                .into_iter()
                .collect()
        };

        if !inject_texts.is_empty() {
            let hit_ids: Vec<String> = resp.hits.iter().map(|h| h.memory.id.clone()).collect();
            self.touch_worker.enqueue(hit_ids, payload.now_ms);
        }

        Ok(HookOutput::BeforeInfer(BeforeInferOutput { inject_texts }))
    }

    async fn handle_cap_recall(
        &self,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> Result<Vec<Part>> {
        let req: CapRecallArgs = decode_args(TOOL_RECALL, args)?;
        let actor = require_actor(ctx)?;
        if let Some(ref bank_pat) = req.bank {
            validate_bank_pattern(bank_pat)?;
        }

        let since_ms = req
            .since
            .as_deref()
            .map(|raw| {
                parse_utc_date_or_rfc3339_ms(raw, false)
                    .map_err(|msg| MemoryError::InvalidArgument(format!("invalid 'since': {msg}")))
            })
            .transpose()?;
        let until_ms = req
            .until
            .as_deref()
            .map(|raw| {
                parse_utc_date_or_rfc3339_ms(raw, true)
                    .map_err(|msg| MemoryError::InvalidArgument(format!("invalid 'until': {msg}")))
            })
            .transpose()?;
        if let (Some(s), Some(u)) = (since_ms, until_ms)
            && s > u
        {
            return Err(MemoryError::InvalidArgument(
                "invalid time range: 'since' must be on or before 'until'".to_owned(),
            ));
        }

        let access = self.acl.resolve_actor(actor).await?;
        let cfg = self.current_config();
        let now_ms = current_unix_ms();
        let limit = req.limit.unwrap_or(8).clamp(1, 50);

        let resp = self
            .recall
            .search(&RecallQuery {
                query: req.query,
                actor_key: Some(actor_key(actor)),
                opts: CandidateQueryOpts {
                    allowed_bank_patterns: access.read_patterns,
                    requested_bank_pattern: req.bank,
                    kind: req.kind,
                    tags: req.tags,
                    since_ms,
                    until_ms,
                    include_historical: req.include_historical,
                    limit,
                },
                now_ms,
                recency_alpha: cfg.recency_alpha,
                allow_fast_skip: false,
                use_coreference: false,
                explain: false,
                embed_timeout: None,
                limit,
            })
            .await?;

        if !resp.hits.is_empty() {
            let hit_ids: Vec<String> = resp.hits.iter().map(|h| h.memory.id.clone()).collect();
            let _ = self.backend.touch_accessed(&hit_ids, now_ms).await;
        }

        Ok(vec![Part::text(format_cap_recall_output(&resp))])
    }

    async fn handle_cap_drill_down(
        &self,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> Result<Vec<Part>> {
        let req: CapDrillDownArgs = decode_args(TOOL_DRILL_DOWN, args)?;
        let actor = require_actor(ctx)?;
        let max_events = req
            .max_events
            .unwrap_or(DEFAULT_DRILL_DOWN_MAX_EVENTS)
            .clamp(1, MAX_DRILL_DOWN_EVENTS);

        let (stream_key, start_event_id, end_event_id, bank_for_acl) =
            if let Some(ref memory_id) = req.memory_id {
                let detail = self.backend.get_memory(memory_id).await?.ok_or_else(|| {
                    MemoryError::NotFound(format!("memory '{memory_id}' not found"))
                })?;
                let stream = detail.memory.stream_key.clone().ok_or_else(|| {
                    MemoryError::NotFound(format!("memory '{memory_id}' has no tape event pointer"))
                })?;
                let start = detail.memory.start_event_id.ok_or_else(|| {
                    MemoryError::NotFound(format!(
                        "memory '{memory_id}' has no start_event_id pointer"
                    ))
                })?;
                let end = detail.memory.end_event_id.unwrap_or(start);
                (stream, start, end, Some(detail.memory.bank))
            } else if let Some(ref episode_id) = req.episode_id {
                let ep = self.backend.get_episode(episode_id).await?.ok_or_else(|| {
                    MemoryError::NotFound(format!("episode '{episode_id}' not found"))
                })?;
                // Episodes without a specific memory bank require Foreground or matching Bot stream.
                let bank_hint = ep
                    .bot_id
                    .as_ref()
                    .map_or_else(|| BANK_SELF_PRIVATE.to_owned(), bot_private_bank);
                (
                    ep.stream_key,
                    ep.start_event_id,
                    ep.end_event_id,
                    Some(bank_hint),
                )
            } else {
                return Err(MemoryError::InvalidArgument(
                    "drill_down requires either 'memory_id' or 'episode_id'".to_owned(),
                ));
            };

        if let Some(ref bank) = bank_for_acl {
            self.acl.require_read(actor, bank).await?;
        }
        // Hard Confused-Deputy defense: specialist Bots may NEVER read raw EventStore transcripts
        // from `foreground`, `channel:*`, or another Bot's timeline, even when reading a shared
        // memory bank whose summary originated in Foreground.
        if let Actor::Bot { id, .. } = actor {
            let own_stream = format!("bot:{id}");
            if stream_key != own_stream {
                return Err(MemoryError::Unauthorized(format!(
                    "bot '{id}' is not permitted to drill down into timeline '{stream_key}'"
                )));
            }
        }

        let since_id = start_event_id.saturating_sub(1);
        let page = ctx
            .omachine()
            .timeline()
            .events_since(&stream_key, since_id, Some(max_events))
            .await
            .map_err(|err| MemoryError::Transport(format!("event.list '{stream_key}': {err}")))?;

        let slice: Vec<&Event> = page
            .events
            .iter()
            .filter(|ev| ev.id >= start_event_id && ev.id <= end_event_id)
            .collect();

        Ok(vec![Part::text(render_drill_down_transcript(
            &stream_key,
            start_event_id,
            end_event_id,
            &slice,
        ))])
    }

    async fn handle_cap_remember(
        &self,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> Result<Vec<Part>> {
        let cap_req: CapRememberArgs = decode_args(TOOL_REMEMBER, args)?;
        let actor = require_actor(ctx)?;
        let valid_from_ms = cap_req
            .valid_from
            .as_deref()
            .map(|raw| {
                parse_utc_date_or_rfc3339_ms(raw, false).map_err(|msg| {
                    MemoryError::InvalidArgument(format!("invalid 'valid_from': {msg}"))
                })
            })
            .transpose()?;
        let target_bank = cap_req.bank.clone().unwrap_or_else(|| match actor {
            Actor::Bot { id, .. } => bot_private_bank(id),
            Actor::Foreground | Actor::Control { .. } | Actor::Extension { .. } => {
                BANK_SELF_PRIVATE.to_owned()
            }
        });
        self.acl.require_write(actor, &target_bank).await?;

        let req = MemoryRememberRequest {
            content: cap_req.content,
            bank: cap_req.bank,
            kind: cap_req.kind,
            tags: cap_req.tags,
            entities: cap_req.entities,
            valid_from_ms,
            // Capability callers may never forge tape stream pointers.
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
        };
        let response = self
            .write_explicit_memory(req, target_bank, actor_key(actor), Some(ctx))
            .await?;
        let action = if response.created {
            "created"
        } else {
            "reinforced"
        };
        let receipt = json!({
            "memory_id": response.memory.id,
            "bank": response.memory.bank,
            "kind": response.memory.kind,
            "action": action,
        });
        Ok(vec![Part::text(receipt.to_string())])
    }

    async fn handle_cap_forget(
        &self,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> Result<Vec<Part>> {
        let actor = require_actor(ctx)?;
        if !matches!(actor, Actor::Foreground) {
            let cap_name = self.own_source_id.as_ref().map_or_else(
                || TOOL_FORGET.to_owned(),
                |src| encode_remote_capability_name(src, MEMORY_CAPABILITY_GROUP, TOOL_FORGET),
            );
            return Err(MemoryError::Unauthorized(format!(
                "{cap_name} is restricted strictly to Foreground"
            )));
        }
        let req: MemoryForgetRequest = decode_args(TOOL_FORGET, args)?;
        let response = self.execute_forget(req, Some(ctx)).await?;
        let receipt = json!({
            "memory_id": response.memory_id,
            "bank": response.bank,
            "invalidated": response.invalidated,
            "valid_to_utc": format_utc_rfc3339(response.valid_to_ms),
        });
        Ok(vec![Part::text(receipt.to_string())])
    }

    async fn write_explicit_memory(
        &self,
        req: MemoryRememberRequest,
        bank: String,
        source_actor: String,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<MemoryRememberResponse> {
        let now_ms = current_unix_ms();
        let is_bot_actor = source_actor.starts_with("bot:");
        let passages = [req.content.clone()];
        let embeddings = self.embedder.embed_passages(&passages).await?;
        let embedding = embeddings.into_iter().next().flatten();

        let outcome = self
            .backend
            .remember(WriteMemoryInput {
                bank,
                kind: req.kind,
                content: req.content,
                tags: req.tags,
                entities: req.entities,
                origin: MemoryOrigin::Explicit,
                source_actor,
                confidence: 1.0,
                valid_from_ms: req.valid_from_ms.or(Some(now_ms)),
                ingested_at_ms: now_ms,
                episode_id: None,
                stream_key: req.stream_key,
                start_event_id: req.start_event_id,
                end_event_id: req.end_event_id,
                embedding,
                calibration: self.embedder.calibration(),
            })
            .await?;

        if !outcome.memory.has_embedding
            && let Some(ref coordinator) = self.coordinator
        {
            coordinator.notify_backfill();
        }
        if let Some(ref dreamer) = self.dreamer {
            if is_bot_actor {
                dreamer.record_bot_activity();
            } else {
                dreamer.record_activity();
            }
        }

        if let Some(call_ctx) = ctx {
            let signal_payload = json!({
                "memory_id": outcome.memory.id,
                "bank": outcome.memory.bank,
                "kind": outcome.memory.kind,
                "created": outcome.created,
            });
            if let Err(err) = call_ctx.emit_signal(SIGNAL_UPDATED, signal_payload).await {
                debug!(error = %err, "non-fatal: failed to emit memory.updated signal");
            }
        }

        Ok(MemoryRememberResponse {
            memory: outcome.memory,
            created: outcome.created,
            edges_created: outcome.edges_created,
        })
    }

    async fn execute_forget(
        &self,
        req: MemoryForgetRequest,
        ctx: Option<&ExtensionCallContext>,
    ) -> Result<MemoryForgetResponse> {
        let now_ms = current_unix_ms();
        let target_id = if let Some(id) = req.memory_id {
            id
        } else if let Some(query) = req.query {
            if let Some(ref bank_pat) = req.bank {
                validate_bank_pattern(bank_pat)?;
            }
            let cfg = self.current_config();
            let search = self
                .recall
                .search(&RecallQuery {
                    query,
                    actor_key: None,
                    opts: CandidateQueryOpts {
                        allowed_bank_patterns: vec!["*".to_owned()],
                        requested_bank_pattern: req.bank,
                        kind: None,
                        tags: Vec::new(),
                        since_ms: None,
                        until_ms: None,
                        include_historical: false,
                        limit: 1,
                    },
                    now_ms,
                    recency_alpha: cfg.recency_alpha,
                    allow_fast_skip: false,
                    use_coreference: false,
                    explain: false,
                    embed_timeout: None,
                    limit: 1,
                })
                .await?;
            search
                .hits
                .into_iter()
                .next()
                .map(|h| h.memory.id)
                .ok_or_else(|| {
                    MemoryError::NotFound("no active memory matched forget query".to_owned())
                })?
        } else {
            return Err(MemoryError::InvalidArgument(
                "forget requires either 'memory_id' or 'query'".to_owned(),
            ));
        };

        let outcome = self
            .backend
            .forget(ForgetMemoryInput {
                memory_id: target_id,
                now_ms,
                superseded_by: None,
            })
            .await?;

        if outcome.invalidated {
            if let Some(ref dreamer) = self.dreamer {
                dreamer.record_activity();
            }
            if let Some(call_ctx) = ctx {
                let payload = json!({
                    "memory_id": outcome.memory_id,
                    "bank": outcome.bank,
                    "valid_to_ms": outcome.valid_to_ms,
                    "reason": req.reason,
                });
                if let Err(err) = call_ctx.emit_signal(SIGNAL_FORGOTTEN, payload).await {
                    debug!(error = %err, "non-fatal: failed to emit memory.forgotten signal");
                }
            }
        }

        Ok(MemoryForgetResponse {
            memory_id: outcome.memory_id,
            bank: outcome.bank,
            valid_to_ms: outcome.valid_to_ms,
            invalidated: outcome.invalidated,
        })
    }

    async fn handle_control_status(&self) -> Result<Value> {
        let stats = self.backend.stats().await?;
        let cfg = self.current_config();
        let report = MemoryStatusReport {
            backend: stats.backend,
            db_path: self.db_path.display().to_string(),
            db_bytes: stats.db_bytes,
            schema_version: stats.schema_version,
            active_memories: stats.active_memories,
            historical_memories: stats.historical_memories,
            entities: stats.entities,
            edges: stats.edges,
            banks: stats.banks,
            episodes: stats.episodes,
            cursors_tracked: stats.cursors_tracked,
            mental_models: stats.mental_models,
            mental_models_dirty: stats.mental_models_dirty,
            last_dream_ms: stats.last_dream_ms,
            embeddings_ready: stats.embeddings_ready,
            embeddings_pending: stats.embeddings_pending,
            embedder_model: self.embedder.model_id().to_owned(),
            embedder_status: self.embedder.status(),
            reranker_model: self.reranker.model_id().to_owned(),
            reranker_status: self.reranker.status(),
            hf_endpoint_resolved: self
                .coordinator
                .as_ref()
                .and_then(|c| c.resolved_hf_endpoint())
                .or_else(|| cfg.hf_endpoint.clone()),
            config_revision: self.config_revision(),
            config: cfg,
        };
        encode_json(&report)
    }

    async fn handle_control_test_config(&self) -> Result<Value> {
        let health = self.backend.health_check().await?;
        let cfg = self.current_config();
        cfg.validate()?;

        let emb_model = self.embedder.model_id().to_owned();
        let emb_status = self.embedder.status();
        let rerank_model = self.reranker.model_id().to_owned();
        let rerank_status = self.reranker.status();

        let mut failures: Vec<String> = Vec::new();
        if cfg.embedder == EmbedderMode::LocalOnnx {
            match &emb_status {
                ProviderStatus::Ready => match self.embedder.embed_query("healthcheck").await {
                    Ok(Some(vec)) if !vec.is_empty() => {}
                    Ok(_) => failures.push("embedder returned empty healthcheck vector".to_owned()),
                    Err(err) => failures.push(format!("embedder healthcheck failed: {err}")),
                },
                ProviderStatus::Unavailable { reason } => {
                    failures.push(format!("embedder unavailable: {reason}"));
                }
                ProviderStatus::PendingDownload
                | ProviderStatus::Loading
                | ProviderStatus::Disabled => {}
            }
        }
        if cfg.embedder == EmbedderMode::LocalOnnx && cfg.reranker == RerankerMode::LocalOnnx {
            match &rerank_status {
                ProviderStatus::Ready => {
                    match self
                        .reranker
                        .score_pairs("healthcheck", &["healthcheck"])
                        .await
                    {
                        Ok(Some(scores))
                            if scores.len() == 1
                                && scores[0].is_finite()
                                && (0.0..=1.0).contains(&scores[0]) => {}
                        Ok(_) => {
                            failures.push("reranker returned invalid healthcheck score".to_owned());
                        }
                        Err(err) => failures.push(format!("reranker healthcheck failed: {err}")),
                    }
                }
                ProviderStatus::Unavailable { reason } => {
                    failures.push(format!("reranker unavailable: {reason}"));
                }
                ProviderStatus::PendingDownload
                | ProviderStatus::Loading
                | ProviderStatus::Disabled => {}
            }
        }

        let ok = failures.is_empty();
        let message = if ok {
            format!(
                "sqlite v{} healthy ({} active memories; embedder={} [{}], reranker={} [{}])",
                health.schema_version,
                health.active_memories,
                emb_status.label(),
                emb_model,
                rerank_status.label(),
                rerank_model,
            )
        } else {
            format!(
                "sqlite v{} healthy, provider check failed: {}",
                health.schema_version,
                failures.join("; "),
            )
        };

        let report = MemoryConfigTestReport {
            ok,
            message,
            config_revision: self.config_revision(),
            backend: health.backend,
            schema_version: health.schema_version,
            active_memories: health.active_memories,
            embedder_model: emb_model,
            embedder_status: emb_status,
            reranker_model: rerank_model,
            reranker_status: rerank_status,
        };
        encode_json(&report)
    }

    async fn handle_control_search(&self, payload: Value) -> Result<Value> {
        let req: MemorySearchRequest = decode_args(CONTROL_SEARCH, payload)?;
        if let Some(ref bank_pat) = req.bank {
            validate_bank_pattern(bank_pat)?;
        }
        let allowed_patterns = if let Some(ref bot_id) = req.as_bot {
            self.acl.resolve_bot(bot_id).await?.read_patterns
        } else {
            vec!["*".to_owned()]
        };
        let cfg = self.current_config();
        let limit = req.limit.unwrap_or(8).clamp(1, 50);
        let resp = self
            .recall
            .search(&RecallQuery {
                query: req.query,
                actor_key: req.as_bot.as_ref().map(|id| format!("bot:{id}")),
                opts: CandidateQueryOpts {
                    allowed_bank_patterns: allowed_patterns,
                    requested_bank_pattern: req.bank,
                    kind: req.kind,
                    tags: req.tags,
                    since_ms: req.since_ms,
                    until_ms: req.until_ms,
                    include_historical: req.include_historical,
                    limit,
                },
                now_ms: current_unix_ms(),
                recency_alpha: cfg.recency_alpha,
                allow_fast_skip: false,
                use_coreference: false,
                explain: req.explain,
                embed_timeout: None,
                limit,
            })
            .await?;
        encode_json(&resp)
    }

    async fn handle_control_acl_get(&self, payload: Value) -> Result<Value> {
        let req: MemoryAclGetRequest = decode_args(CONTROL_ACL_GET, payload)?;
        let access = self.acl.resolve_bot(&req.bot_id).await?;
        let resp = MemoryAclGetResponse {
            bot_id: req.bot_id,
            bot_owner: access.bot_owner,
            default_deny: access.default_deny,
            explicit_rules: access.explicit_rules,
            effective_read_patterns: access.read_patterns,
            effective_write_patterns: access.write_patterns,
        };
        encode_json(&resp)
    }

    async fn handle_control_acl_set(
        &self,
        payload: Value,
        ctx: &ExtensionCallContext,
    ) -> Result<Value> {
        let req: MemoryAclSetRequest = decode_args(CONTROL_ACL_SET, payload)?;
        let default_source = ctx.actor().map_or_else(|| "operator".to_owned(), actor_key);
        let rules = self
            .backend
            .set_bot_acl(&req, &default_source, current_unix_ms())
            .await?;
        encode_json(&MemoryAclSetResponse {
            bot_id: req.bot_id,
            explicit_rules: rules,
        })
    }

    async fn handle_control_dream(&self, payload: Value) -> Result<Value> {
        let req: MemoryDreamRequest = decode_args(CONTROL_DREAM, payload)?;
        let dreamer = self.dreamer.as_ref().ok_or_else(|| {
            MemoryError::InvalidArgument("cold path dreamer is not enabled".to_owned())
        })?;
        let report = dreamer.dream_now(req).await?;
        encode_json(&report)
    }

    async fn handle_control_models(&self) -> Result<Value> {
        let models = self.backend.list_mental_models().await?;
        let total_slot_bytes: usize = models.iter().map(|m| m.compiled_md.len()).sum();
        let reserved_slot_bytes: usize = models.iter().map(|m| m.max_bytes).sum();
        encode_json(&MemoryModelsResponse {
            models,
            total_slot_bytes,
            reserved_slot_bytes,
            max_slot_bytes: MAX_SLOT_BYTES_PER_EXTENSION,
        })
    }

    async fn handle_control_model_set(&self, payload: Value) -> Result<Value> {
        let req: MemoryModelSetRequest = decode_args(CONTROL_MODEL_SET, payload)?;
        let slug = req.slug.trim().to_owned();
        validate_mental_model_slug(&slug)?;

        let _guard = self.model_sync_lock.lock().await;
        let existing_models = self.backend.list_mental_models().await?;
        let existing = existing_models.iter().find(|m| m.slug == slug);

        let bank_pattern = match req.bank_pattern.as_deref() {
            Some(pat) => pat.trim().to_owned(),
            None => existing.map(|m| m.bank_pattern.clone()).ok_or_else(|| {
                MemoryError::InvalidArgument(
                    "missing required field 'bank_pattern' when creating a new mental model"
                        .to_owned(),
                )
            })?,
        };
        validate_bank_pattern(&bank_pattern)?;

        let query_prompt = match req.query_prompt.as_deref() {
            Some(prompt) => prompt.trim().to_owned(),
            None => existing.map(|m| m.query_prompt.clone()).ok_or_else(|| {
                MemoryError::InvalidArgument(
                    "missing required field 'query_prompt' when creating a new mental model"
                        .to_owned(),
                )
            })?,
        };
        if query_prompt.is_empty() || query_prompt.len() > MAX_MENTAL_MODEL_PROMPT_BYTES {
            return Err(MemoryError::InvalidArgument(format!(
                "mental model 'query_prompt' must be 1..={MAX_MENTAL_MODEL_PROMPT_BYTES} non-whitespace UTF-8 bytes"
            )));
        }

        let exposure = req
            .exposure
            .or_else(|| existing.map(|m| m.exposure))
            .unwrap_or(AgentExposure::Foreground);
        let max_bytes = req
            .max_bytes
            .or_else(|| existing.map(|m| m.max_bytes))
            .unwrap_or(DEFAULT_MENTAL_MODEL_SLOT_BYTES);
        if !(MIN_MENTAL_MODEL_SLOT_BYTES..=MAX_SLOT_BYTES_PER_EXTENSION).contains(&max_bytes) {
            return Err(MemoryError::InvalidArgument(format!(
                "mental model 'max_bytes' ({max_bytes}) must be within {MIN_MENTAL_MODEL_SLOT_BYTES}..={MAX_SLOT_BYTES_PER_EXTENSION}"
            )));
        }

        let next_count = existing_models
            .len()
            .saturating_add(usize::from(existing.is_none()));
        if next_count > MAX_SLOTS_PER_EXTENSION {
            return Err(MemoryError::InvalidArgument(format!(
                "standing mental models ({next_count}) would exceed kernel quota of {MAX_SLOTS_PER_EXTENSION} slots"
            )));
        }
        let other_bytes: usize = existing_models
            .iter()
            .filter(|m| m.slug != slug)
            .map(|m| m.max_bytes)
            .sum();
        let projected_reserved = other_bytes.saturating_add(max_bytes);
        if projected_reserved > MAX_SLOT_BYTES_PER_EXTENSION {
            return Err(MemoryError::InvalidArgument(format!(
                "total reserved mental model budget ({projected_reserved} bytes) exceeds extension StaticSlot quota of {MAX_SLOT_BYTES_PER_EXTENSION} bytes (other models reserve {other_bytes} bytes; shrink another model's max_bytes or delete an unused model first)"
            )));
        }

        let (candidate, slot_action) = build_model_set_transition(
            slug,
            bank_pattern,
            exposure,
            query_prompt,
            max_bytes,
            existing,
        );

        if let Some(ref slots) = self.slots {
            match slot_action {
                SlotSyncAction::None => {}
                SlotSyncAction::Delete => {
                    let _ = slots.delete_slot(&candidate.slug).await?;
                }
                SlotSyncAction::Put(ref slot) => {
                    slots.put_slot(slot).await?;
                }
            }
        }

        let outcome = self.backend.upsert_mental_model(&candidate).await?;
        encode_json(&MemoryModelSetResponse {
            model: outcome.model,
            created: outcome.created,
            reserved_slot_bytes: outcome.reserved_slot_bytes,
            max_slot_bytes: MAX_SLOT_BYTES_PER_EXTENSION,
        })
    }

    async fn handle_control_model_delete(&self, payload: Value) -> Result<Value> {
        let req: MemoryModelDeleteRequest = decode_args(CONTROL_MODEL_DELETE, payload)?;
        let slug = req.slug.trim().to_owned();
        validate_mental_model_slug(&slug)?;

        let _guard = self.model_sync_lock.lock().await;
        let existing = self.backend.get_mental_model(&slug).await?;
        let (deleted, slot_deleted) = if existing.is_some() {
            let slot_removed = if let Some(ref slots) = self.slots {
                slots.delete_slot(&slug).await?
            } else {
                false
            };
            let row_removed = self.backend.delete_mental_model(&slug).await?;
            (row_removed, slot_removed)
        } else {
            (false, false)
        };
        let reserved_slot_bytes: usize = self
            .backend
            .list_mental_models()
            .await?
            .iter()
            .map(|m| m.max_bytes)
            .sum();
        encode_json(&MemoryModelDeleteResponse {
            slug,
            deleted,
            slot_deleted,
            reserved_slot_bytes,
            max_slot_bytes: MAX_SLOT_BYTES_PER_EXTENSION,
        })
    }

    async fn handle_control_export(&self, payload: Value) -> Result<Value> {
        let req: MemoryExportRequest = decode_args(CONTROL_EXPORT, payload)?;
        let resp = export_memory_markdown(self.backend.as_ref(), &req).await?;
        encode_json(&resp)
    }
}

#[async_trait]
impl ExtensionHandler for MemoryManager {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        debug!(
            epoch,
            reconnected, "memory extension registered on ExtensionPlane"
        );
        if let Some(ref observer) = self.observer {
            observer.notify_registered();
        }
    }

    async fn on_config_changed(&self, snapshot: Arc<ExtensionConfigSnapshot>) {
        let resolved = MemoryRuntimeConfig::resolve(&snapshot, &self.fallback_config);
        self.embedder.apply_config(&resolved);
        self.reranker.apply_config(&resolved);
        if let Some(ref coordinator) = self.coordinator {
            coordinator.notify_config_changed(resolved.clone());
        }
        if let Some(ref observer) = self.observer {
            observer.notify_config_changed(resolved.clone());
        }
        if let Some(ref dreamer) = self.dreamer {
            dreamer.notify_config_changed(resolved.clone());
        }
        {
            let mut guard = self
                .live_config
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = resolved.clone();
        }
        self.config_revision
            .store(snapshot.revision, Ordering::Relaxed);
        info!(
            revision = snapshot.revision,
            mode = %resolved.mode,
            embedder = %resolved.embedder,
            reranker = %resolved.reranker,
            max_inject_bytes = resolved.max_inject_bytes,
            "applied hot memory configuration snapshot"
        );
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        match (hook_id, input) {
            (
                HOOK_RECALL_SELF | HOOK_RECALL_SHARED | HOOK_RECALL_BOT,
                HookInput::BeforeInfer(payload),
            ) => self
                .handle_before_infer(hook_id, payload)
                .await
                .map_err(ExtensionHandlerError::from),
            _ => Err(ExtensionHandlerError::not_found(format!(
                "unhandled memory hook '{hook_id}'"
            ))),
        }
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        if group != MEMORY_CAPABILITY_GROUP {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown memory capability group '{group}'"
            )));
        }
        let res = match name {
            TOOL_RECALL => self.handle_cap_recall(args, &ctx).await,
            TOOL_DRILL_DOWN => self.handle_cap_drill_down(args, &ctx).await,
            TOOL_REMEMBER => self.handle_cap_remember(args, &ctx).await,
            TOOL_FORGET => self.handle_cap_forget(args, &ctx).await,
            _ => {
                return Err(ExtensionHandlerError::not_found(format!(
                    "unknown memory capability '{group}.{name}'"
                )));
            }
        };
        res.map(CapabilityOutput::ok)
            .map_err(ExtensionHandlerError::from)
    }

    async fn on_signal(&self, signal: Signal, _ctx: ExtensionSignalContext) {
        let is_foreground_activity = matches!(
            &signal,
            Signal::EventAppended { event, .. } if matches!(event.stream, EventStream::Foreground)
        ) || matches!(
            &signal,
            Signal::TurnFinished {
                actor: Actor::Foreground,
                ..
            }
        );
        let is_bot_activity = matches!(
            &signal,
            Signal::EventAppended { event, .. } if matches!(event.stream, EventStream::Bot(_))
        ) || matches!(&signal, Signal::BotStatusChanged { .. });
        if let Some(ref dreamer) = self.dreamer {
            if is_foreground_activity {
                dreamer.record_activity();
            } else if is_bot_activity {
                dreamer.record_bot_activity();
            }
        }
        match signal {
            Signal::EventAppended { event, standalone } => {
                if let EventKind::User { parts } = &event.kind {
                    // Channel user messages are mirrored onto `EventStream::Foreground`; record
                    // only `Foreground` and `Bot` streams so Foreground turns are not double-counted.
                    let key = match &event.stream {
                        EventStream::Foreground => Some("foreground".to_owned()),
                        EventStream::Bot(bot_id) => Some(format!("bot:{bot_id}")),
                        EventStream::Channel(_) => None,
                    };
                    if let Some(key) = key {
                        let text = extract_parts_text(parts);
                        if !text.is_empty() {
                            self.recall.coreference_window().record_turn(&key, &text);
                        }
                    }
                }
                if let Some(ref observer) = self.observer {
                    match &event.stream {
                        EventStream::Foreground => {
                            observer.notify_foreground_event(event.id, standalone);
                        }
                        EventStream::Bot(bot_id) => {
                            observer.notify_bot_event(bot_id.clone());
                        }
                        EventStream::Channel(_) => {}
                    }
                }
            }
            Signal::TurnFinished {
                actor: Actor::Foreground,
                aborted: false,
                final_event_id,
                ..
            } => {
                if let Some(ref observer) = self.observer {
                    observer.notify_foreground_turn_finished(final_event_id);
                }
            }
            Signal::BotStatusChanged {
                bot_id,
                status,
                status_note,
                ..
            } => {
                self.acl.invalidate_bot(&bot_id);
                if let Some(ref observer) = self.observer {
                    observer.notify_bot_status_changed(bot_id, status, status_note);
                }
            }
            Signal::BotUpdated { bot } => {
                self.acl.invalidate_bot(&bot.id);
            }
            _ => {}
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        if channel == SignalChannel::Fact {
            warn!(
                skipped,
                "Fact SignalChannel lagged; scheduling WarmObserver backlog reconciliation"
            );
            if let Some(ref observer) = self.observer {
                observer.notify_fact_lagged();
            }
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != MEMORY_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown control namespace '{namespace}'"
            )));
        }
        let res = match action {
            CONTROL_STATUS => self.handle_control_status().await,
            CONTROL_TEST_CONFIG => self.handle_control_test_config().await,
            CONTROL_SEARCH => self.handle_control_search(payload).await,
            CONTROL_LIST => {
                let req: MemoryListRequest = decode_args(CONTROL_LIST, payload)?;
                let resp = self.backend.list_memories(&req).await?;
                encode_json(&resp)
            }
            CONTROL_INSPECT => {
                let req: MemoryInspectRequest = decode_args(CONTROL_INSPECT, payload)?;
                let detail = self
                    .backend
                    .get_memory(&req.memory_id)
                    .await?
                    .ok_or_else(|| {
                        MemoryError::NotFound(format!("memory '{}' not found", req.memory_id))
                    })?;
                encode_json(&MemoryInspectResponse { detail })
            }
            CONTROL_REMEMBER => {
                let req: MemoryRememberRequest = decode_args(CONTROL_REMEMBER, payload)?;
                let bank = req
                    .bank
                    .clone()
                    .unwrap_or_else(|| BANK_SELF_PRIVATE.to_owned());
                let source = ctx
                    .actor()
                    .map_or_else(|| "control:operator".to_owned(), actor_key);
                let resp = self
                    .write_explicit_memory(req, bank, source, Some(&ctx))
                    .await?;
                encode_json(&resp)
            }
            CONTROL_FORGET => {
                let req: MemoryForgetRequest = decode_args(CONTROL_FORGET, payload)?;
                let resp = self.execute_forget(req, Some(&ctx)).await?;
                encode_json(&resp)
            }
            CONTROL_ACL_GET => self.handle_control_acl_get(payload).await,
            CONTROL_ACL_SET => self.handle_control_acl_set(payload, &ctx).await,
            CONTROL_BANK_LIST => {
                let banks = self.backend.list_banks().await?;
                encode_json(&MemoryBankListResponse { banks })
            }
            CONTROL_DREAM => self.handle_control_dream(payload).await,
            CONTROL_MODELS => self.handle_control_models().await,
            CONTROL_MODEL_SET => self.handle_control_model_set(payload).await,
            CONTROL_MODEL_DELETE => self.handle_control_model_delete(payload).await,
            CONTROL_EXPORT => self.handle_control_export(payload).await,
            CONTROL_GRAPH => {
                let req: MemoryGraphRequest = decode_args(CONTROL_GRAPH, payload)?;
                let resp = self.backend.query_graph(&req).await?;
                encode_json(&resp)
            }
            CONTROL_ENTITY_LIST => {
                let req: MemoryEntityListRequest = decode_args(CONTROL_ENTITY_LIST, payload)?;
                let resp = self.backend.list_entities(&req).await?;
                encode_json(&resp)
            }
            CONTROL_EPISODE_LIST => {
                let req: MemoryEpisodeListRequest = decode_args(CONTROL_EPISODE_LIST, payload)?;
                let resp = self.backend.list_episodes(&req).await?;
                encode_json(&resp)
            }
            _ => {
                return Err(ExtensionHandlerError::not_found(format!(
                    "unhandled control action '{namespace}.{action}'"
                )));
            }
        };
        if let Err(ref err) = res {
            warn!(action = action, error = %err, "memory control action failed");
        }
        res.map_err(ExtensionHandlerError::from)
    }
}

enum SlotSyncAction {
    None,
    Delete,
    Put(StaticSlot),
}

fn build_model_set_transition(
    slug: String,
    bank_pattern: String,
    exposure: AgentExposure,
    query_prompt: String,
    max_bytes: usize,
    existing: Option<&MentalModelRecord>,
) -> (MentalModelRecord, SlotSyncAction) {
    let Some(prev) = existing else {
        return (
            MentalModelRecord {
                slug,
                bank_pattern,
                exposure,
                query_prompt,
                max_bytes,
                compiled_md: String::new(),
                content_sha256: String::new(),
                source_ids: Vec::new(),
                dirty: true,
                updated_at_ms: 0,
            },
            SlotSyncAction::None,
        );
    };

    let pattern_changed = prev.bank_pattern != bank_pattern;
    let exposure_changed = prev.exposure != exposure;
    let prompt_changed = prev.query_prompt != query_prompt;
    let budget_changed = prev.max_bytes != max_bytes;

    if pattern_changed {
        let action = if prev.compiled_md.is_empty() && prev.content_sha256.is_empty() {
            SlotSyncAction::None
        } else {
            SlotSyncAction::Delete
        };
        return (
            MentalModelRecord {
                slug,
                bank_pattern,
                exposure,
                query_prompt,
                max_bytes,
                compiled_md: String::new(),
                content_sha256: String::new(),
                source_ids: Vec::new(),
                dirty: true,
                updated_at_ms: 0,
            },
            action,
        );
    }

    if !prev.compiled_md.is_empty() && (exposure_changed || prev.compiled_md.len() > max_bytes) {
        let clamped = clamp_markdown_bytes(&prev.compiled_md, max_bytes);
        let new_sha = if clamped.is_empty() {
            String::new()
        } else {
            sha256_hex(clamped.as_bytes())
        };
        let action = if clamped.is_empty() {
            SlotSyncAction::Delete
        } else {
            SlotSyncAction::Put(StaticSlot::new(&slug, &clamped).with_exposure(exposure))
        };
        let updated_at_ms = if clamped.is_empty() {
            0
        } else {
            prev.updated_at_ms
        };
        return (
            MentalModelRecord {
                slug,
                bank_pattern,
                exposure,
                query_prompt,
                max_bytes,
                compiled_md: clamped,
                content_sha256: new_sha,
                source_ids: prev.source_ids.clone(),
                dirty: prev.dirty || prompt_changed || budget_changed,
                updated_at_ms,
            },
            action,
        );
    }

    (
        MentalModelRecord {
            slug,
            bank_pattern,
            exposure,
            query_prompt,
            max_bytes,
            compiled_md: prev.compiled_md.clone(),
            content_sha256: prev.content_sha256.clone(),
            source_ids: prev.source_ids.clone(),
            dirty: prev.dirty || prompt_changed || budget_changed || exposure_changed,
            updated_at_ms: prev.updated_at_ms,
        },
        SlotSyncAction::None,
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapRecallArgs {
    query: String,
    #[serde(default)]
    bank: Option<String>,
    #[serde(default)]
    kind: Option<MemoryKind>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    include_historical: bool,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapDrillDownArgs {
    #[serde(default)]
    memory_id: Option<String>,
    #[serde(default)]
    episode_id: Option<String>,
    #[serde(default)]
    max_events: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapRememberArgs {
    content: String,
    #[serde(default)]
    bank: Option<String>,
    #[serde(default)]
    kind: MemoryKind,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    entities: Vec<String>,
    #[serde(default)]
    valid_from: Option<String>,
}

fn format_cap_recall_output(resp: &crate::contract::MemorySearchResponse) -> String {
    if resp.hits.is_empty() {
        return match resp.abstain_reason.as_deref() {
            Some("empty query") => "No matching memories found (empty query).".to_owned(),
            Some("no permitted banks") => {
                "No matching memories found (no permitted memory banks for this scope).".to_owned()
            }
            _ => "No matching memories found.".to_owned(),
        };
    }

    let mut out = format!("Found {} memory hit(s):", resp.hits.len());
    for hit in &resp.hits {
        let rec = &hit.memory;
        let date = format_utc_date(rec.valid_from_ms.unwrap_or(rec.ingested_at_ms));
        let historical_tag = if rec.valid_to_ms.is_some() {
            " (historical)"
        } else {
            ""
        };
        let ref_suffix = rec
            .tape_ref()
            .map_or_else(String::new, |r| format!(" ref={r}"));
        let _ = write!(
            out,
            "\n- [{date}] [{}] ({}){historical_tag} {} [id={}{ref_suffix}]",
            rec.bank,
            rec.kind,
            rec.content.trim(),
            rec.id
        );
    }
    out
}

fn render_drill_down_transcript(
    stream_key: &str,
    start_event_id: u64,
    end_event_id: u64,
    events: &[&Event],
) -> String {
    let mut out = format!(
        "[transcript stream={stream_key} events={start_event_id}..{end_event_id} count={}]",
        events.len()
    );
    for ev in events {
        let ts = format_utc_datetime(ev.created_at);
        let interrupted_tag = if ev.interrupted { " interrupted" } else { "" };
        match &ev.kind {
            EventKind::User { parts } => {
                let src = ev
                    .source
                    .as_ref()
                    .map_or_else(String::new, |s| format!(" [{}]", s.id));
                let _ = write!(
                    out,
                    "\n#{} [{ts}] User{src}: {}",
                    ev.id,
                    summarize_transcript_parts(parts)
                );
            }
            EventKind::Assistant(turn) => {
                let text = summarize_transcript_parts(&turn.parts);
                if text.is_empty() {
                    let _ = write!(out, "\n#{} [{ts}] Assistant{interrupted_tag}:", ev.id);
                } else {
                    let _ = write!(
                        out,
                        "\n#{} [{ts}] Assistant{interrupted_tag}: {text}",
                        ev.id
                    );
                }
                for call in &turn.calls {
                    let args_str = serde_json::to_string(&call.args).unwrap_or_default();
                    let _ = write!(
                        out,
                        "\n  -> call({}) {}({args_str})",
                        call.call_id, call.name
                    );
                }
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let err_tag = if *is_error { " error" } else { "" };
                let _ = write!(
                    out,
                    "\n#{} [{ts}] Result(call={call_id}{err_tag}{interrupted_tag}): {}",
                    ev.id,
                    summarize_transcript_parts(parts)
                );
            }
        }
    }
    out
}

fn summarize_transcript_parts(parts: &[Part]) -> String {
    let mut chunks = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            Part::Text { text } => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    chunks.push(trimmed.to_owned());
                }
            }
            Part::Blob { id, mime, name } => {
                let label = name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map_or_else(String::new, |n| format!(" name={n}"));
                chunks.push(format!("[blob id={id} mime={mime}{label}]"));
            }
            Part::Data { kind, payload } => {
                let body = serde_json::to_string(payload).unwrap_or_default();
                chunks.push(format!("[data {kind}: {body}]"));
            }
        }
    }
    chunks.join(" | ")
}

fn decode_args<T: DeserializeOwned>(op: &str, value: Value) -> Result<T> {
    let normalized = if value.is_null() { json!({}) } else { value };
    serde_json::from_value(normalized)
        .map_err(|err| MemoryError::InvalidArgument(format!("invalid '{op}' arguments: {err}")))
}

fn encode_json<T: serde::Serialize>(val: &T) -> Result<Value> {
    serde_json::to_value(val)
        .map_err(|err| MemoryError::Storage(format!("encode response JSON: {err}")))
}

fn require_actor(ctx: &ExtensionCallContext) -> Result<&Actor> {
    ctx.actor().ok_or_else(|| {
        MemoryError::Unauthorized("missing kernel-injected actor identity".to_owned())
    })
}

fn actor_key(actor: &Actor) -> String {
    match actor {
        Actor::Foreground => "foreground".to_owned(),
        Actor::Bot { id, .. } => format!("bot:{id}"),
        Actor::Control { source_id, .. } => format!("control:{source_id}"),
        Actor::Extension { id } => format!("ext:{id}"),
    }
}

fn extract_parts_text(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        if let Part::Text { text } = part {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                let _ = write!(&mut out, "{trimmed}");
            }
        }
    }
    out
}
