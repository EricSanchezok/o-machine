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

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::bot::BotSender;
use kernel::capability::Caller;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_memory::{
    BankAclGrantInput, BankPermission, Embedder, EmbedderMode, FallbackReranker,
    GatewayBotMetaProvider, MEMORY_CAPABILITY_GROUP, MemoryAclGetRequest, MemoryAclSetRequest,
    MemoryControlClient as _, MemoryForgetRequest, MemoryInspectRequest, MemoryKind,
    MemoryListRequest, MemoryManager, MemoryManagerInit, MemoryRememberRequest,
    MemoryRuntimeConfig, MemorySearchRequest, ProviderStatus, RerankerMode, Result as MemoryResult,
    SqliteBackend, TOOL_DRILL_DOWN, TOOL_FORGET, TOOL_RECALL, TOOL_REMEMBER,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::TimelineSubmitRequest;
use proto::event::{AssistantTurn, Event, EventKind, Part, Priority, Source};
use proto::{BotId, ExtensionConfigSnapshot, ExtensionManifest, PlaneAccess, SourceId};
use sdk::{CancelToken, ClientConfig, ExtensionClient, ExtensionHandler as _, OMachineClient};
use serde_json::{Value, json};
use storage::StorageBundle;
use tempfile::tempdir;
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn Error>>;

/// Deterministic counting embedder proving per-turn memoization across sibling `BeforeInfer` hooks.
struct CountingTestEmbedder {
    mode: RwLock<EmbedderMode>,
    query_calls: AtomicUsize,
}

impl CountingTestEmbedder {
    fn new() -> Self {
        Self {
            mode: RwLock::new(EmbedderMode::LocalOnnx),
            query_calls: AtomicUsize::new(0),
        }
    }

    fn query_calls(&self) -> usize {
        self.query_calls.load(Ordering::SeqCst)
    }

    fn vec_for(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        if lower.contains("espresso") || lower.contains("咖啡") || lower.contains("coffee") {
            vec![0.85, 0.5268, 0.0, 0.0]
        } else if lower.contains("helios") || lower.contains("roadmap") {
            vec![0.85, 0.0, 0.5268, 0.0]
        } else if lower.contains("alice") || lower.contains("garden") || lower.contains("tea") {
            vec![0.85, 0.0, 0.0, 0.5268]
        } else {
            vec![0.85, -0.3, -0.3, -0.3]
        }
    }
}

#[async_trait]
impl Embedder for CountingTestEmbedder {
    fn model_id(&self) -> &'static str {
        "test-e5-small"
    }

    fn dim(&self) -> usize {
        4
    }

    fn status(&self) -> ProviderStatus {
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
    }

    async fn embed_query(&self, text: &str) -> MemoryResult<Option<Vec<f32>>> {
        if *self
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == EmbedderMode::Disabled
        {
            return Ok(None);
        }
        self.query_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Self::vec_for(text)))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        if *self
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == EmbedderMode::Disabled
        {
            return Ok(vec![None; texts.len()]);
        }
        Ok(texts.iter().map(|t| Some(Self::vec_for(t))).collect())
    }
}

struct ScriptedOracle {
    turns: RwLock<VecDeque<Vec<CapabilityCall>>>,
    seen_contexts: RwLock<Vec<String>>,
}

impl ScriptedOracle {
    fn new(turns: Vec<Vec<CapabilityCall>>) -> Self {
        Self {
            turns: RwLock::new(turns.into()),
            seen_contexts: RwLock::new(Vec::new()),
        }
    }

    fn push_turn(&self, calls: Vec<CapabilityCall>) {
        self.turns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(calls);
    }

    fn take_seen_contexts(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .seen_contexts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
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
        let mut rendered = String::new();
        for part in &req.context.system {
            if let Part::Text { text } = part {
                rendered.push_str(text);
                rendered.push('\n');
            }
        }
        for item in &req.context.items {
            if let EventKind::User { parts } = item {
                for part in parts {
                    if let Part::Text { text } = part {
                        rendered.push_str(text);
                        rendered.push('\n');
                    }
                }
            }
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
            usage: Usage {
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
            },
            finish_reason,
        })
    }
}

struct MemoryE2eHarness {
    kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    bundle: StorageBundle,
    oracle: Arc<ScriptedOracle>,
    admin: OMachineClient,
    embedder: Arc<CountingTestEmbedder>,
    manager: Arc<MemoryManager>,
    ext_source: SourceId,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl MemoryE2eHarness {
    async fn start(root: &std::path::Path) -> Result<Self, Box<dyn Error>> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_perms = manifest.to_permissions();
        let ext_source = manifest.extension.id.source_id();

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
        let reranker = Arc::new(FallbackReranker::new(RerankerMode::Disabled));
        let bot_meta_provider = Arc::new(GatewayBotMetaProvider::new(ext_omachine.clone()));
        let manager = Arc::new(MemoryManager::new(MemoryManagerInit {
            db_path,
            backend,
            embedder: Arc::clone(&embedder) as Arc<dyn Embedder>,
            reranker,
            bot_meta_provider,
            fallback_config: MemoryRuntimeConfig {
                reranker: RerankerMode::Disabled,
                ..MemoryRuntimeConfig::default()
            },
        }));

        let registration =
            MemoryManager::registration(Source::new(ext_source.clone(), "extension"));
        let ext_client = ExtensionClient::connect(ext_omachine, registration);
        let ext_shutdown = CancelToken::new();
        let shutdown_bg = ext_shutdown.clone();
        let mgr_bg = Arc::clone(&manager);
        let ext_task = tokio::spawn(async move {
            ext_client.run(mgr_bg, shutdown_bg).await;
        });

        for _ in 0..400 {
            if kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some(),
            "memory extension failed to register on WS /v1/extension"
        );

        Ok(Self {
            kernel,
            kernel_task,
            bundle,
            oracle,
            admin,
            embedder,
            manager,
            ext_source,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    fn tool_name(&self, tool: &str) -> String {
        encode_remote_capability_name(&self.ext_source, MEMORY_CAPABILITY_GROUP, tool)
    }

    async fn wait_bot_idle(
        &self,
        bot_id: &BotId,
        min_assistant_turns: usize,
    ) -> Result<Vec<Event>, Box<dyn Error>> {
        for _ in 0..600 {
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
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err("bot did not finish turn in time".into())
    }

    async fn wait_foreground_turns(
        &self,
        min_assistant_turns: usize,
    ) -> Result<Vec<Event>, Box<dyn Error>> {
        for _ in 0..600 {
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
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err("foreground turn did not finish in time".into())
    }

    async fn shutdown(self) {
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
    assert_eq!(probe.schema_version, 1);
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
    h.oracle.push_turn(vec![CapabilityCall {
        call_id: "fg_drill_1".to_owned(),
        name: h.tool_name(TOOL_DRILL_DOWN),
        args: json!({ "memory_id": mem_id }),
    }]);
    h.oracle.push_turn(Vec::new());

    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("给我推荐一杯早上提神的咖啡")],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("mem_e2e_recall_2".to_owned()),
            meta: serde_json::Map::new(),
        })
        .await?;
    let fg_after = h.wait_foreground_turns(3).await?;
    let seen = h.oracle.take_seen_contexts();

    assert!(
        seen.iter()
            .any(|ctx| ctx.contains("<recalled_memory>") && ctx.contains("double shot espresso")),
        "expected BeforeInfer to inject recalled espresso memory into Zone 3A; saw: {seen:?}"
    );
    assert_eq!(h.embedder.query_calls(), calls_before + 1);

    let (drill_err, drill_text) =
        find_cap_result(&fg_after, "fg_drill_1").ok_or("missing fg_drill_1 result")?;
    assert!(!drill_err, "drill_down failed: {drill_text}");
    let drill_json: Value = serde_json::from_str(&drill_text)?;
    assert_eq!(drill_json["count"].as_u64(), Some(1));
    assert!(drill_text.contains("Morning coffee note: I always drink double shot espresso."));
    Ok(())
}

async fn verify_bot_forget_denied_and_operator_forget(
    h: &MemoryE2eHarness,
    mem_id: &str,
) -> TestResult {
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            "helper-bot".to_owned(),
            "Tests forget guard".to_owned(),
            None,
            None,
            None,
        )
        .await?;
    h.oracle.push_turn(vec![CapabilityCall {
        call_id: "bot_forget_denied".to_owned(),
        name: h.tool_name(TOOL_FORGET),
        args: json!({ "memory_id": mem_id }),
    }]);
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
    let (forget_is_err, forget_msg) =
        find_cap_result(&bot_events, "bot_forget_denied").ok_or("missing bot_forget_denied")?;
    assert!(
        forget_is_err,
        "Bot must not be allowed to call memory__forget"
    );
    assert!(forget_msg.contains("Foreground"));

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
        1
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
            "helios-engineer".to_owned(),
            "Maintains Helios roadmap".to_owned(),
            None,
            None,
            None,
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
            "peer-alice-host".to_owned(),
            "Hosts peer Alice chat about Helios".to_owned(),
            None,
            None,
            None,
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
        CapabilityCall {
            call_id: "peer_recall_blocked".to_owned(),
            name: h.tool_name(TOOL_RECALL),
            args: json!({ "query": "Alice garden tea", "bank": "share/public" }),
        },
        CapabilityCall {
            call_id: "peer_write_blocked".to_owned(),
            name: h.tool_name(TOOL_REMEMBER),
            args: json!({ "content": "Alice prefers jasmine tea", "bank": "peer/alice" }),
        },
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
    let recall_json: Value = serde_json::from_str(&recall_body)?;
    assert_eq!(recall_json["hits"].as_array().map(Vec::len), Some(0));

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

    h.oracle.push_turn(vec![
        CapabilityCall {
            call_id: "peer_recall_public_ok".to_owned(),
            name: h.tool_name(TOOL_RECALL),
            args: json!({ "query": "Alice garden tea", "bank": "share/public" }),
        },
        CapabilityCall {
            call_id: "peer_write_public_denied".to_owned(),
            name: h.tool_name(TOOL_REMEMBER),
            args: json!({ "content": "Attempted poisoning", "bank": "share/public" }),
        },
        CapabilityCall {
            call_id: "peer_write_alice_ok".to_owned(),
            name: h.tool_name(TOOL_REMEMBER),
            args: json!({ "content": "Alice likes jasmine tea in summer", "bank": "peer/alice" }),
        },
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

    let (pub_ok_err, pub_ok_body) = find_cap_result(&ev_after, "peer_recall_public_ok")
        .ok_or("missing peer_recall_public_ok")?;
    assert!(!pub_ok_err);
    assert!(pub_ok_body.contains("botanical garden tea"));

    let (pub_write_err, _) = find_cap_result(&ev_after, "peer_write_public_denied")
        .ok_or("missing peer_write_public_denied")?;
    assert!(
        pub_write_err,
        "read-only grant on share/public must still block writes"
    );

    let (alice_write_err, alice_write_body) =
        find_cap_result(&ev_after, "peer_write_alice_ok").ok_or("missing peer_write_alice_ok")?;
    assert!(
        !alice_write_err,
        "read_write grant on peer/alice should succeed: {alice_write_body}"
    );
    Ok(())
}

async fn verify_hot_config_reload(h: &MemoryE2eHarness) -> TestResult {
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
