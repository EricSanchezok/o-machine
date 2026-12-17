// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::VecDeque;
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
use om_ext_todo::{SqliteTodoStore, TODO_GROUP, TodoManager, TodoRuntimeConfig, TodoStore};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::event::{AssistantTurn, EventKind, Part, Source};
use proto::{BotId, ExtensionManifest, SourceId};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use storage::StorageBundle;
use tokio::net::TcpListener;

use crate::TestResult;

pub(crate) struct ScriptedStep {
    calls: Vec<CapabilityCall>,
    input_tokens: u64,
}

impl ScriptedStep {
    pub(crate) fn calls(calls: Vec<CapabilityCall>) -> Self {
        Self {
            calls,
            input_tokens: 50,
        }
    }

    pub(crate) fn calls_with_tokens(calls: Vec<CapabilityCall>, input_tokens: u64) -> Self {
        Self {
            calls,
            input_tokens,
        }
    }

    pub(crate) fn finish() -> Self {
        Self {
            calls: Vec::new(),
            input_tokens: 50,
        }
    }
}

pub(crate) struct RecordedInfer {
    pub(crate) system: String,
    pub(crate) user_texts: Vec<String>,
    pub(crate) tool_names: Vec<String>,
    pub(crate) tool_descriptions: Vec<String>,
}

pub(crate) struct RecordingOracle {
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

    pub(crate) fn push_step(&self, step: ScriptedStep) {
        self.steps
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(step);
    }

    pub(crate) fn take_recorded(&self) -> Vec<RecordedInfer> {
        std::mem::take(
            &mut *self
                .recorded
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(crate) fn recorded_len(&self) -> usize {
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

pub(crate) struct TodoHarness {
    kernel: Arc<Kernel>,
    kernel_task: tokio::task::JoinHandle<()>,
    pub(crate) oracle: Arc<RecordingOracle>,
    pub(crate) admin: OMachineClient,
    ext_source: SourceId,
    pub(crate) manager: Arc<TodoManager>,
    store: Arc<SqliteTodoStore>,
    ext_shutdown: CancelToken,
    ext_task: tokio::task::JoinHandle<()>,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

impl TodoHarness {
    pub(crate) async fn start(
        root: &std::path::Path,
        max_context_tokens: usize,
    ) -> Result<Self, Box<dyn Error>> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let ext_id = manifest.default_extension_id()?;
        let ext_perms = manifest.bind_permissions(&ext_id)?;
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
            kernel
                .gateway()
                .extension_session_epoch(&ext_source)
                .is_some()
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

    pub(crate) fn wire_tool(&self, raw: &str) -> String {
        encode_remote_capability_name(&self.ext_source, TODO_GROUP, raw)
    }

    pub(crate) async fn wait_bot_idle(&self, bot_id: &BotId) -> TestResult {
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

    pub(crate) async fn shutdown(self) -> TestResult {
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

pub(crate) async fn wait_until<F, Fut>(timeout: Duration, mut pred: F) -> TestResult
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
