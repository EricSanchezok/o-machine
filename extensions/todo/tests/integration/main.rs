// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests over loopback `GatewayServer`, `WS /v1/extension`
//! (`TokenPolicy::extension(manifest.to_permissions())` with `syscalls = []`), and WAL
//! `SqliteTodoStore`, verifying all acceptance scenarios in Spec 0026
//! (`docs/specs/0026-todo-extension.md`).

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_todo::{
    ArchiveReason, ExportFormat, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED, SqliteTodoStore,
    TODO_CONTROL_INTERFACE, TODO_CONTROL_NAMESPACE, TODO_GROUP, TOOL_SET, TOOL_UPDATE,
    TodoChangeKind, TodoClearRequest, TodoControlClient as _, TodoExportRequest, TodoGetRequest,
    TodoHistoryGetRequest, TodoHistoryListRequest, TodoItemDraft, TodoItemPatch, TodoItemStatus,
    TodoListArchivedSignal, TodoListChangedSignal, TodoListRequest, TodoListState, TodoManager,
    TodoRuntimeConfig, TodoSetRequest, TodoStore, TodoUpdateRequest,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::{BotSpawnRequest, BotTalkRequest, TimelineSubmitRequest};
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use proto::{BotId, ExtensionConfigSnapshot, ExtensionManifest, Map, SourceId};
use sdk::{CancelToken, ClientConfig, ExtensionClient, ExtensionHandler as _, OMachineClient};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn Error>>;

struct ScriptedStep {
    calls: Vec<CapabilityCall>,
    input_tokens: u64,
}

impl ScriptedStep {
    fn calls(calls: Vec<CapabilityCall>) -> Self {
        Self {
            calls,
            input_tokens: 50,
        }
    }

    fn calls_with_tokens(calls: Vec<CapabilityCall>, input_tokens: u64) -> Self {
        Self {
            calls,
            input_tokens,
        }
    }

    fn finish() -> Self {
        Self {
            calls: Vec::new(),
            input_tokens: 50,
        }
    }
}

struct RecordedInfer {
    system: String,
    user_texts: Vec<String>,
    tool_names: Vec<String>,
    tool_descriptions: Vec<String>,
}

struct RecordingOracle {
    steps: RwLock<VecDeque<ScriptedStep>>,
    recorded: RwLock<Vec<RecordedInfer>>,
    max_context_tokens: usize,
}

impl RecordingOracle {
    fn new(max_context_tokens: usize) -> Self {
        Self {
            steps: RwLock::new(VecDeque::new()),
            recorded: RwLock::new(Vec::new()),
            max_context_tokens,
        }
    }

    fn push_step(&self, step: ScriptedStep) {
        self.steps
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(step);
    }

    fn take_recorded(&self) -> Vec<RecordedInfer> {
        std::mem::take(
            &mut *self
                .recorded
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn recorded_len(&self) -> usize {
        self.recorded
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[async_trait]
impl Oracle for RecordingOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        let mut spec = ModelSpec::fallback(name);
        spec.max_context_tokens = self.max_context_tokens;
        Some(spec)
    }

    fn models(&self) -> Vec<ModelSpec> {
        let mut spec = ModelSpec::fallback("mock/default");
        spec.max_context_tokens = self.max_context_tokens;
        vec![spec]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        // Compaction `generate_text` calls pass zero capabilities; return a brief summary without
        // disturbing the scripted agent steps or recorded turns.
        if req.capabilities.is_empty() {
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text(
                        "Compacted earlier tool steps into brief prose summary.",
                    )],
                    calls: Vec::new(),
                    reasoning: Vec::new(),
                },
                usage: Usage {
                    model: "mock/default".to_owned(),
                    vendor: "mock".to_owned(),
                    input_tokens: 20,
                    cached_read_tokens: 0,
                    cached_write_tokens: 0,
                    output_tokens: 8,
                    reasoning_tokens: 0,
                    cost_usd: None,
                    ttft_ms: None,
                    latency_ms: 1,
                },
                finish_reason: FinishReason::Stop,
            });
        }

        let mut system = String::new();
        for p in &req.context.system {
            if let Part::Text { text } = p {
                system.push_str(text);
                system.push('\n');
            }
        }
        let mut user_texts = Vec::new();
        for item in &req.context.items {
            if let EventKind::User { parts } = item {
                let mut combined = String::new();
                for p in parts {
                    if let Part::Text { text } = p {
                        combined.push_str(text);
                        combined.push('\n');
                    }
                }
                user_texts.push(combined);
            }
        }
        let tool_names = req.capabilities.iter().map(|c| c.name.clone()).collect();
        let tool_descriptions = req
            .capabilities
            .iter()
            .map(|c| c.description.clone())
            .collect();

        self.recorded
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedInfer {
                system,
                user_texts,
                tool_names,
                tool_descriptions,
            });

        let step = self
            .steps
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(ScriptedStep::finish);
        let finish_reason = if step.calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        let parts = if step.calls.is_empty() {
            vec![Part::text("done")]
        } else {
            Vec::new()
        };
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts,
                calls: step.calls,
                reasoning: Vec::new(),
            },
            usage: Usage {
                model: "mock/default".to_owned(),
                vendor: "mock".to_owned(),
                input_tokens: step.input_tokens,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 10,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason,
        })
    }
}

struct TodoHarness {
    kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    oracle: Arc<RecordingOracle>,
    admin: OMachineClient,
    ext_source: SourceId,
    manager: Arc<TodoManager>,
    store: Arc<SqliteTodoStore>,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl TodoHarness {
    async fn start(
        root: &std::path::Path,
        max_context_tokens: usize,
    ) -> Result<Self, Box<dyn Error>> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_perms = manifest.to_permissions();
        assert!(
            ext_perms.syscalls.is_empty(),
            "todo extension must operate with zero kernel syscalls"
        );
        let ext_source = ext_perms.extension_id.source_id();

        let bundle = StorageBundle::in_memory();
        let oracle = Arc::new(RecordingOracle::new(max_context_tokens));
        let mut kcfg = KernelConfig::default();
        kcfg.bot.compaction_watermark_pct = 75;
        kcfg.bot.min_recent_steps = 1;
        kcfg.bot.max_status_note_bytes = 0;

        let kernel = Arc::new(Kernel::with_clock(
            kcfg,
            SystemClock::shared(),
            bundle
                .clone()
                .into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>),
        ));

        let admin_token = "tok_admin_todo_e2e";
        kernel
            .gateway()
            .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:admin")?))?;

        let ext_token = "tok_ext_todo_e2e";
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

        let store = Arc::new(SqliteTodoStore::open(root.join("todo.db")).await?);
        let manager = Arc::new(
            TodoManager::spawn(
                Arc::clone(&store) as Arc<dyn TodoStore>,
                ext_omachine.clone(),
                ext_source.clone(),
                TodoRuntimeConfig::default(),
            )
            .await?,
        );

        let registration = TodoManager::registration(Source::new(ext_source.clone(), "extension"));
        let ext_client = ExtensionClient::connect(ext_omachine, registration);
        let ext_shutdown = CancelToken::new();
        let mgr_clone = Arc::clone(&manager);
        let shutdown_clone = ext_shutdown.clone();
        let ext_task = tokio::spawn(async move {
            ext_client.run(mgr_clone, shutdown_clone).await;
        });

        wait_until(Duration::from_secs(5), || async {
            manager.registered_epoch() > 0
        })
        .await?;

        Ok(Self {
            kernel,
            kernel_task,
            oracle,
            admin,
            ext_source,
            manager,
            store,
            ext_shutdown,
            ext_task,
            server,
            server_task,
        })
    }

    fn wire_tool(&self, raw: &str) -> String {
        encode_remote_capability_name(&self.ext_source, TODO_GROUP, raw)
    }

    async fn wait_bot_idle(&self, bot_id: &BotId) -> TestResult {
        wait_until(Duration::from_secs(5), || async {
            self.admin
                .bots()
                .get(bot_id)
                .await
                .ok()
                .flatten()
                .is_some_and(|rec| rec.status == BotStatus::Idle)
        })
        .await
    }

    async fn shutdown(self) -> TestResult {
        self.ext_shutdown.cancel();
        let _ = self.ext_task.await;
        self.manager.shutdown().await;
        drop(self.manager);
        if let Ok(store) = Arc::try_unwrap(self.store) {
            store.close().await?;
        }
        self.server.shutdown();
        let _ = self.server_task.await;
        self.kernel.shutdown();
        let _ = self.kernel_task.await;
        Ok(())
    }
}

async fn wait_until<F, Fut>(timeout: Duration, mut pred: F) -> TestResult
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("timed out waiting for condition".into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_sees_zero_tools_and_zero_injection_while_bots_receive_linked_set_and_update()
-> TestResult {
    let dir = tempdir()?;
    let h = TodoHarness::start(dir.path(), 100_000).await?;

    let wire_set = h.wire_tool(TOOL_SET);
    let wire_update = h.wire_tool(TOOL_UPDATE);

    // 1. Trigger Foreground turn -> zero todo tools, zero <todo_list>, concise claim present.
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("hello foreground")],
            priority: Priority::High,
            source_id: Some(SourceId::new("cli:user")?),
            source_kind: Some("cli".to_owned()),
            idempotency_key: Some("fg-check-1".to_owned()),
            meta: Map::new(),
        })
        .await?;
    wait_until(Duration::from_secs(5), || async {
        h.oracle.recorded_len() >= 1
    })
    .await?;

    let fg_rec = h.oracle.take_recorded();
    assert_eq!(fg_rec.len(), 1);
    assert!(
        !fg_rec[0].tool_names.iter().any(|n| n.contains("todo")),
        "Foreground must see zero todo tools, got {:?}",
        fg_rec[0].tool_names
    );
    assert!(
        !fg_rec[0]
            .user_texts
            .iter()
            .any(|t| t.contains("<todo_list")),
        "Foreground must receive 0 bytes from todo_awareness"
    );
    assert!(
        fg_rec[0].system.contains("ext_todo_todo"),
        "Foreground should see delegatable Bot group claim in system prompt"
    );

    // 2. Spawn Bot -> sees linked set & update with zero unresolved {{...}} tokens.
    h.oracle.push_step(ScriptedStep::finish());
    let bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "researcher".to_owned(),
            role: "Long-horizon research specialist".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("say hi")]),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let bot_rec = h.oracle.take_recorded();
    assert_eq!(bot_rec.len(), 1);
    assert!(bot_rec[0].tool_names.contains(&wire_set));
    assert!(bot_rec[0].tool_names.contains(&wire_update));
    assert!(bot_rec[0].system.contains(&wire_set));
    assert!(bot_rec[0].system.contains(&wire_update));
    assert!(!bot_rec[0].system.contains("{{tool:"));
    assert!(!bot_rec[0].system.contains("{{builtin:"));
    for desc in &bot_rec[0].tool_descriptions {
        assert!(!desc.contains("{{tool:"));
    }

    h.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn end_to_end_compaction_survival_paused_idle_auto_archive_signals_and_control_rpcs()
-> TestResult {
    let dir = tempdir()?;
    // 1_000 context tokens with 75% watermark -> 800 input_tokens triggers real mid-turn compaction!
    let h = TodoHarness::start(dir.path(), 1_000).await?;

    let wire_set = h.wire_tool(TOOL_SET);
    let wire_update = h.wire_tool(TOOL_UPDATE);

    // Subscribe to custom todo.* signals to verify real-time SignalBus emissions.
    let mut sig_conn = h
        .admin
        .connect_signals(
            SignalFilter::topics([SignalTopic::Custom]).with_custom_patterns(["todo.*"]),
        )
        .await?;

    // Turn 1 (3 steps inside one turn):
    // - Step 1: set(2 items)
    // - Step 2: update(#1 done with note+refs, #2 in_progress) + 800 input_tokens -> triggers mid-turn compaction!
    // - Step 3: post-compaction inference MUST see <todo_list rev="2" ...> re-injected via BeforeInfer, then ends turn unfinished -> Paused!
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "c1".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Analyze competitor pricing",
            "items": [
                { "title": "Fetch pricing pages", "status": "in_progress" },
                { "title": "Write comparison summary", "status": "pending" }
            ]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::calls_with_tokens(
        vec![CapabilityCall {
            call_id: "c2".to_owned(),
            name: wire_update.clone(),
            args: json!({
                "updates": [
                    {
                        "id": 1,
                        "status": "done",
                        "note": "Vendor A is $20/seat; Vendor B is usage-based",
                        "refs": ["/workspace/pricing.csv", "blob:b_price_1"]
                    },
                    {
                        "id": 2,
                        "status": "in_progress"
                    }
                ]
            }),
            args_parse_error: None,
        }],
        800,
    ));
    h.oracle.push_step(ScriptedStep::finish());

    let bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "analyst".to_owned(),
            role: "Pricing analyst".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("Analyze competitor pricing")]),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let turn1_recs = h.oracle.take_recorded();
    assert_eq!(turn1_recs.len(), 3);
    // Step 3 ran right after mid-turn compaction: verify live <todo_list rev="2"> survived compaction!
    let step3_joined = turn1_recs[2].user_texts.join("\n");
    assert!(
        step3_joined.contains("<todo_list rev=\"2\" state=\"active\" progress=\"1/2\">"),
        "expected post-compaction <todo_list rev=2>, got:\n{step3_joined}"
    );
    assert!(step3_joined.contains("Vendor A is $20/seat; Vendor B is usage-based"));
    assert!(step3_joined.contains("blob:b_price_1"));

    // Wait for TurnFinished / Idle signal to transition list to Paused.
    wait_until(Duration::from_secs(5), || async {
        h.admin
            .todo_get(&TodoGetRequest::new(bot.id.clone()))
            .await
            .ok()
            .and_then(|r| r.list)
            .is_some_and(|l| l.state == TodoListState::Paused)
    })
    .await?;

    let paused_list = h
        .admin
        .todo_get(&TodoGetRequest::new(bot.id.clone()))
        .await?
        .list
        .ok_or("expected paused list")?;
    assert_eq!(paused_list.state, TodoListState::Paused);
    assert_eq!(paused_list.items[1].status, TodoItemStatus::InProgress);

    // Control Plane reflection: interface == "todo" with all 10 symmetrical RPCs.
    let services = h.admin.runtime().controls().await?;
    let todo_svc = services
        .iter()
        .find(|s| s.namespace == TODO_CONTROL_NAMESPACE)
        .ok_or("todo control service not registered")?;
    assert_eq!(todo_svc.interface.as_deref(), Some(TODO_CONTROL_INTERFACE));
    assert_eq!(todo_svc.actions.len(), 10);

    let status_report = h.admin.todo_status().await?;
    assert_eq!(status_report.counts.paused, 1);
    let test_report = h.admin.todo_test_config().await?;
    assert!(test_report.ok);

    // Turn 2: Bot wakes up -> sees <todo_list rev="2" state="paused"> with guidance -> finishes #2 -> TurnFinished auto-archives!
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "c3".to_owned(),
        name: wire_update.clone(),
        args: json!({
            "updates": [
                {
                    "id": 2,
                    "status": "done",
                    "note": "Summary written to /workspace/summary.md",
                    "refs": ["/workspace/summary.md"]
                }
            ]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());

    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Please finish step 2")],
            priority: Priority::Normal,
            idempotency_key: Some("resume-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let turn2_recs = h.oracle.take_recorded();
    assert_eq!(turn2_recs.len(), 2);
    let wake_joined = turn2_recs[0].user_texts.join("\n");
    assert!(wake_joined.contains("state=\"paused\""));
    assert!(wake_joined.contains(&wire_update));

    // Wait for TurnFinished to auto-archive the completed list.
    wait_until(Duration::from_secs(5), || async {
        h.admin
            .todo_get(&TodoGetRequest::new(bot.id.clone()))
            .await
            .is_ok_and(|r| r.list.is_none() && r.last_archive.is_some())
    })
    .await?;

    // `todo.get` seamlessly surfaces `last_archive` for UIs even after live completion archival.
    let post_complete = h
        .admin
        .todo_get(&TodoGetRequest::new(bot.id.clone()))
        .await?;
    assert!(post_complete.list.is_none());
    let last_archive = post_complete
        .last_archive
        .ok_or("expected last_archive on todo.get")?;
    assert_eq!(last_archive.reason, ArchiveReason::Completed);
    assert_eq!(last_archive.items.len(), 2);

    // Point lookup via `todo.history.get(archive_id)` returns the exact archived snapshot.
    let by_id = h
        .admin
        .todo_history_get(&TodoHistoryGetRequest {
            archive_id: last_archive.archive_id.clone(),
        })
        .await?;
    assert_eq!(by_id.archive, Some(last_archive));

    let history = h
        .admin
        .todo_history_list(&TodoHistoryListRequest {
            bot_id: Some(bot.id.clone()),
            reason: Some(ArchiveReason::Completed),
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(history.archives.len(), 1);
    assert_eq!(history.archives[0].items.len(), 2);
    assert_eq!(
        history.archives[0].items[0].note.as_deref(),
        Some("Vendor A is $20/seat; Vendor B is usage-based")
    );

    // Turn 3: Bot starts fresh -> receives 0 <todo_list> bytes!
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("quick follow-up")],
            priority: Priority::Normal,
            idempotency_key: Some("clean-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let turn3_recs = h.oracle.take_recorded();
    assert_eq!(turn3_recs.len(), 1);
    assert!(
        !turn3_recs[0]
            .user_texts
            .iter()
            .any(|t| t.contains("<todo_list")),
        "completed list must not leak into subsequent turns"
    );

    // Verify both todo.list.changed and todo.list.archived decode into typed SignalBus DTOs.
    let mut saw_changed_with_list = false;
    let mut saw_archived = false;
    let sig_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < sig_deadline && !(saw_changed_with_list && saw_archived) {
        if let Ok(Some(Ok(SignalServerFrame::Signal {
            signal: Signal::Custom(custom),
            ..
        }))) = tokio::time::timeout(Duration::from_millis(200), sig_conn.recv()).await
        {
            if custom.name == SIGNAL_LIST_CHANGED {
                let parsed: TodoListChangedSignal = serde_json::from_value(custom.payload)?;
                if parsed.bot_id == bot.id && parsed.list.is_some() {
                    saw_changed_with_list = true;
                }
            } else if custom.name == SIGNAL_LIST_ARCHIVED {
                let parsed: TodoListArchivedSignal = serde_json::from_value(custom.payload)?;
                if parsed.bot_id == bot.id && parsed.reason == ArchiveReason::Completed {
                    saw_archived = true;
                }
            }
        }
    }
    assert!(
        saw_changed_with_list,
        "expected typed todo.list.changed signal with embedded list"
    );
    assert!(saw_archived, "expected typed todo.list.archived signal");

    // Verify export (JSON & Markdown) + BotStatus::Closed reaping + hot config reload.
    let export_md = h
        .admin
        .todo_export(&TodoExportRequest {
            bot_id: Some(bot.id.clone()),
            include_history: true,
            format: ExportFormat::Markdown,
        })
        .await?;
    assert_eq!(export_md.live_count, 0);
    assert_eq!(export_md.history_count, 1);
    assert!(!export_md.truncated);
    assert!(export_md.content.contains("Analyze competitor pricing"));

    // Create a list and close the Bot -> reaped as BotClosed.
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "c4".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Before close",
            "items": [{ "title": "In flight", "status": "in_progress" }]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("start second task")],
            priority: Priority::Normal,
            idempotency_key: Some("second-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let live_before_close = h.admin.todo_list(&TodoListRequest::default()).await?;
    assert_eq!(live_before_close.lists.len(), 1);

    h.admin.bots().close(&bot.id).await?;
    wait_until(Duration::from_secs(5), || async {
        h.admin
            .todo_get(&TodoGetRequest::new(bot.id.clone()))
            .await
            .is_ok_and(|r| r.list.is_none())
    })
    .await?;

    let closed_history = h
        .admin
        .todo_history_list(&TodoHistoryListRequest {
            bot_id: Some(bot.id.clone()),
            reason: Some(ArchiveReason::BotClosed),
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(closed_history.archives.len(), 1);

    // Hot config reload via on_config_changed updates reported config_revision & max_items.
    let mut vals = std::collections::BTreeMap::new();
    vals.insert("max_items".to_owned(), json!(7));
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "todo".to_owned(),
            schema_version: 1,
            revision: 9,
            values: vals,
            secrets: std::collections::BTreeMap::new(),
        }))
        .await;
    let reloaded_status = h.admin.todo_status().await?;
    assert_eq!(reloaded_status.config_revision, 9);
    assert_eq!(reloaded_status.max_items, 7);

    // Operator clear on empty bot returns cleared = false cleanly.
    let clear_noop = h
        .admin
        .todo_clear(&TodoClearRequest {
            bot_id: bot.id.clone(),
            expected_revision: None,
        })
        .await?;
    assert!(!clear_noop.cleared);

    h.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn multi_bot_isolation_clear_archival_and_actionable_errors() -> TestResult {
    let dir = tempdir()?;
    let h = TodoHarness::start(dir.path(), 100_000).await?;

    let wire_set = h.wire_tool(TOOL_SET);
    let wire_update = h.wire_tool(TOOL_UPDATE);

    // Bot A creates a private list and goes idle (Paused).
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "a1".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Bot A secret goal",
            "items": [{ "title": "Private A step", "status": "in_progress" }]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());

    let bot_a = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "bot-a".to_owned(),
            role: "Specialist A".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("start A")]),
        })
        .await?;
    h.wait_bot_idle(&bot_a.id).await?;
    let _ = h.oracle.take_recorded();

    // Bot B starts without a list, calls `update` (receives actionable error), then clears after creating.
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "b1".to_owned(),
        name: wire_update.clone(),
        args: json!({ "goal": "premature update" }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "b2".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Bot B goal",
            "items": [{ "title": "Private B step", "status": "pending" }]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "b3".to_owned(),
        name: wire_set.clone(),
        args: json!({ "items": [] }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());

    let bot_b = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "bot-b".to_owned(),
            role: "Specialist B".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("start B")]),
        })
        .await?;
    h.wait_bot_idle(&bot_b.id).await?;

    let b_recs = h.oracle.take_recorded();
    assert_eq!(b_recs.len(), 4);
    // Bot B must never see Bot A's private todo list in its context.
    for rec in &b_recs {
        assert!(
            !rec.user_texts
                .iter()
                .any(|t| t.contains("Bot A secret goal"))
        );
    }

    // Bot B's cleared list is archived with ArchiveReason::Cleared while Bot A's list stays intact.
    let a_live = h
        .admin
        .todo_get(&TodoGetRequest::new(bot_a.id.clone()))
        .await?;
    assert!(a_live.list.is_some());

    let b_live = h
        .admin
        .todo_get(&TodoGetRequest::new(bot_b.id.clone()))
        .await?;
    assert!(b_live.list.is_none());

    let b_hist = h
        .admin
        .todo_history_list(&TodoHistoryListRequest {
            bot_id: Some(bot_b.id.clone()),
            reason: Some(ArchiveReason::Cleared),
            limit: Some(5),
            cursor: None,
        })
        .await?;
    assert_eq!(b_hist.archives.len(), 1);

    h.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn control_plane_writes_cas_batch_list_and_typed_blocked_signal() -> TestResult {
    let dir = tempdir()?;
    let h = TodoHarness::start(dir.path(), 100_000).await?;

    let mut sig_conn = h
        .admin
        .connect_signals(
            SignalFilter::topics([SignalTopic::Custom]).with_custom_patterns(["todo.*"]),
        )
        .await?;

    // Spawn two idle Bots so we can exercise Control Plane seeding, CAS, and batch queries.
    h.oracle.push_step(ScriptedStep::finish());
    let bot_one = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "ops-one".to_owned(),
            role: "Ops specialist one".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("ready")]),
        })
        .await?;
    h.wait_bot_idle(&bot_one.id).await?;

    h.oracle.push_step(ScriptedStep::finish());
    let bot_two = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "ops-two".to_owned(),
            role: "Ops specialist two".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("ready")]),
        })
        .await?;
    h.wait_bot_idle(&bot_two.id).await?;
    let _ = h.oracle.take_recorded();

    // 1. Operator seeds Bot One via `todo.set` with CAS expected_revision = 0.
    let seeded = h
        .admin
        .todo_set(&TodoSetRequest {
            bot_id: bot_one.id.clone(),
            expected_revision: Some(0),
            goal: Some("Deploy release v2".to_owned()),
            items: vec![
                TodoItemDraft {
                    title: "Run smoke checks".to_owned(),
                    status: TodoItemStatus::InProgress,
                    note: None,
                    refs: Vec::new(),
                },
                TodoItemDraft {
                    title: "Promote traffic".to_owned(),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                },
            ],
        })
        .await?;
    let list_one = seeded.list.ok_or("expected seeded list")?;
    assert_eq!(list_one.revision, 1);
    assert_eq!(list_one.updated_by, "control:cli:admin");

    // Also seed Bot Two (non-blocked) to test `has_blocked` + batch `bot_ids`.
    h.admin
        .todo_set(&TodoSetRequest {
            bot_id: bot_two.id.clone(),
            expected_revision: Some(0),
            goal: Some("Monitor metrics".to_owned()),
            items: vec![TodoItemDraft {
                title: "Check p99 latency".to_owned(),
                status: TodoItemStatus::Pending,
                note: None,
                refs: Vec::new(),
            }],
        })
        .await?;

    // 2. Operator updates Bot One item #1 to `blocked` with valid CAS -> rev=2.
    let updated = h
        .admin
        .todo_update(&TodoUpdateRequest {
            bot_id: bot_one.id.clone(),
            expected_revision: Some(1),
            goal: None,
            updates: vec![TodoItemPatch {
                id: 1,
                status: Some(TodoItemStatus::Blocked),
                title: None,
                note: Some("Awaiting human MFA approval".to_owned()),
                refs: Some(vec!["ticket:OPS-42".to_owned()]),
            }],
            add: Vec::new(),
        })
        .await?;
    assert_eq!(updated.list.revision, 2);
    assert_eq!(updated.list.updated_by, "control:cli:admin");

    // 3. Stale CAS on `todo.update` fails cleanly with conflict.
    let stale_err = h
        .admin
        .todo_update(&TodoUpdateRequest {
            bot_id: bot_one.id.clone(),
            expected_revision: Some(1),
            goal: Some("Stale write".to_owned()),
            updates: Vec::new(),
            add: Vec::new(),
        })
        .await
        .err()
        .ok_or("expected conflict on stale expected_revision")?;
    assert!(
        stale_err
            .to_string()
            .to_ascii_lowercase()
            .contains("conflict")
            || stale_err.to_string().contains("revision"),
        "expected conflict diagnostic, got: {stale_err}"
    );

    // 4. Batch `todo.list` with `bot_ids`, `has_blocked = true`, `include_items = true`.
    let blocked_dashboard = h
        .admin
        .todo_list(&TodoListRequest {
            bot_ids: vec![bot_one.id.clone(), bot_two.id.clone()],
            has_blocked: Some(true),
            include_items: true,
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(blocked_dashboard.lists.len(), 1);
    assert_eq!(blocked_dashboard.lists[0].bot_id, bot_one.id);
    assert_eq!(
        blocked_dashboard.lists[0].items.as_ref().map(Vec::len),
        Some(2)
    );

    // 5. Typed `TodoListChangedSignal` reflects `has_blocked == true`, `changed_item_ids == [1]`,
    //    `updated_by == "control:cli:admin"`, and embedded `list`.
    let mut saw_blocked_signal = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !saw_blocked_signal {
        if let Ok(Some(Ok(SignalServerFrame::Signal {
            signal: Signal::Custom(custom),
            ..
        }))) = tokio::time::timeout(Duration::from_millis(200), sig_conn.recv()).await
            && custom.name == SIGNAL_LIST_CHANGED
        {
            let parsed: TodoListChangedSignal = serde_json::from_value(custom.payload)?;
            if parsed.bot_id == bot_one.id
                && parsed.revision == 2
                && parsed.has_blocked
                && parsed.change_kind == TodoChangeKind::Updated
                && parsed.updated_by == "control:cli:admin"
                && parsed.changed_item_ids == vec![1]
                && parsed.list.is_some()
            {
                saw_blocked_signal = true;
            }
        }
    }
    assert!(
        saw_blocked_signal,
        "expected typed TodoListChangedSignal with has_blocked=true and embedded list"
    );

    // 6. When Bot One wakes up, it sees the operator-seeded & updated <todo_list rev="2"> via BeforeInfer!
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot_one.id.clone(),
            parts: vec![Part::text("check your seeded checklist")],
            priority: Priority::Normal,
            idempotency_key: Some("check-seeded-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot_one.id).await?;

    let recs = h.oracle.take_recorded();
    assert_eq!(recs.len(), 1);
    let injected = recs[0].user_texts.join("\n");
    assert!(injected.contains("<todo_list rev=\"2\" state=\"active\" progress=\"0/2\">"));
    assert!(injected.contains("Deploy release v2"));
    assert!(injected.contains("Awaiting human MFA approval"));

    h.shutdown().await
}
