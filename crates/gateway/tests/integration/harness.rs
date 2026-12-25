// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real loopback TCP/HTTP/WS harness wiring [`GatewayServer`], [`Kernel`], [`InMemoryStorage`],
//! and a deterministic scripted [`Oracle`].

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{ClientConfig, GatewayServer, OMachineClient, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, Kernel, KernelConfig};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Part};
use proto::{SourceId, Value};
use storage::StorageBundle;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::TestResult;

pub(crate) const TOKEN_DATA: &str = "tok-data-alice";
pub(crate) const TOKEN_CONTROL: &str = "tok-control-admin";
pub(crate) const TOKEN_EXTENSION: &str = "tok-ext-macbook";
pub(crate) const TOKEN_FULL: &str = "tok-full-ops";

pub(crate) enum ScriptedStep {
    Immediate {
        chunks: Vec<String>,
        turn: AssistantTurn,
    },
    WaitUntilCancelled {
        started: Arc<Notify>,
    },
}

impl ScriptedStep {
    pub(crate) fn turn(turn: AssistantTurn) -> Self {
        Self::Immediate {
            chunks: Vec::new(),
            turn,
        }
    }

    pub(crate) fn streaming(chunks: Vec<&str>, turn: AssistantTurn) -> Self {
        Self::Immediate {
            chunks: chunks.into_iter().map(str::to_owned).collect(),
            turn,
        }
    }
}

#[derive(Default)]
pub(crate) struct ScriptedOracle {
    steps: Mutex<VecDeque<ScriptedStep>>,
    pub(crate) cancelled: Notify,
}

impl ScriptedOracle {
    pub(crate) fn push(&self, step: ScriptedStep) {
        if let Ok(mut guard) = self.steps.lock() {
            guard.push_back(step);
        }
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, id: &str) -> Option<ModelSpec> {
        self.models().into_iter().find(|m| m.id == id)
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec {
            id: "foreground".to_owned(),
            vendor: "test-vendor".to_owned(),
            supported_mimes: vec!["text/*".to_owned()],
            max_context_tokens: 128_000,
            max_output_tokens: 4_096,
            supports_reasoning: None,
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
            .steps
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front())
            .unwrap_or_else(|| ScriptedStep::turn(text_turn("default-ok")));

        match next {
            ScriptedStep::Immediate { chunks, turn } => {
                for chunk in &chunks {
                    on_delta(InferDelta::Text(chunk));
                }
                let finish_reason = if turn.calls.is_empty() {
                    FinishReason::Stop
                } else {
                    FinishReason::ToolCalls
                };
                Ok(InferOutcome {
                    turn,
                    usage: sample_usage(req.model),
                    finish_reason,
                })
            }
            ScriptedStep::WaitUntilCancelled { started } => {
                struct CancelDropGuard<'a>(&'a Notify);
                impl Drop for CancelDropGuard<'_> {
                    fn drop(&mut self) {
                        self.0.notify_one();
                    }
                }
                let _guard = CancelDropGuard(&self.cancelled);
                on_delta(InferDelta::Text("thinking..."));
                started.notify_one();
                cancel.cancelled().await;
                Ok(InferOutcome {
                    turn: text_turn("thinking..."),
                    usage: sample_usage(req.model),
                    finish_reason: FinishReason::Cancelled,
                })
            }
        }
    }
}

fn sample_usage(model: &str) -> Usage {
    Usage {
        model: model.to_owned(),
        vendor: "test-vendor".to_owned(),
        input_tokens: 64,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 16,
        reasoning_tokens: 0,
        cost_usd: Some(0.001),
        ttft_ms: Some(2),
        latency_ms: 8,
    }
}

pub(crate) fn text_turn(text: &str) -> AssistantTurn {
    AssistantTurn {
        parts: vec![Part::text(text)],
        reasoning: Vec::new(),
        calls: Vec::new(),
    }
}

pub(crate) fn call_turn(call_id: &str, name: &str, args: Value) -> AssistantTurn {
    AssistantTurn {
        parts: Vec::new(),
        reasoning: Vec::new(),
        calls: vec![CapabilityCall::new(call_id, name, args)],
    }
}

pub(crate) struct GatewayTestRig {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) oracle: Arc<ScriptedOracle>,
    pub(crate) addr: SocketAddr,
    pub(crate) base_url: String,
    server_config: ServerConfig,
    backend_addr: Arc<Mutex<Option<SocketAddr>>>,
    proxy_task: Option<JoinHandle<()>>,
    server: Option<GatewayServer>,
    task: Option<JoinHandle<gateway::Result<()>>>,
    kernel_task: Option<JoinHandle<()>>,
}

impl GatewayTestRig {
    pub(crate) async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with_config(ServerConfig::default()).await
    }

    pub(crate) async fn start_with_config(
        server_config: ServerConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with_storage(server_config, StorageBundle::in_memory()).await
    }

    pub(crate) async fn start_with_storage(
        server_config: ServerConfig,
        storage: StorageBundle,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let oracle = Arc::new(ScriptedOracle::default());
        let deps = storage.into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>);
        let kcfg = KernelConfig {
            default_model: "foreground".to_owned(),
            bot_model: Some("foreground".to_owned()),
            utility_model: Some("foreground".to_owned()),
            metrics_sample_interval: Duration::ZERO,
            blob_sweep_interval: Duration::ZERO,
            ..KernelConfig::default()
        };
        let kernel = Arc::new(Kernel::new(kcfg, deps));

        let gw = kernel.gateway();
        gw.set_memory_token(
            TOKEN_DATA,
            TokenPolicy::data_only(SourceId::new("cli:alice")?).with_label("Alice's MacBook"),
        )?;
        gw.set_memory_token(
            TOKEN_CONTROL,
            TokenPolicy::control_only(SourceId::new("admin:ctrl")?),
        )?;
        let mut mac_perms =
            proto::ExtensionPermissions::minimal(proto::ExtensionId::new("macbook")?);
        mac_perms.upcalls.insert(proto::UpcallKind::Capability);
        gw.set_memory_token(TOKEN_EXTENSION, TokenPolicy::extension(mac_perms))?;
        gw.set_memory_token(TOKEN_FULL, TokenPolicy::full(SourceId::new("ops:root")?))?;

        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move {
            let _ = kernel_runner.run().await;
        });

        let front_listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = front_listener.local_addr()?;
        let base_url = format!("http://{addr}");

        gw.init_ephemeral_identity(
            Some("Test O-Machine".to_owned()),
            Some("test.local".to_owned()),
            vec![base_url.clone()],
        )
        .await?;

        let backend_listener = TcpListener::bind("127.0.0.1:0").await?;
        let initial_backend = backend_listener.local_addr()?;
        let backend_addr = Arc::new(Mutex::new(Some(initial_backend)));
        let proxy_backend = Arc::clone(&backend_addr);
        let proxy_task = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = front_listener.accept().await {
                let target = *proxy_backend
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(target) = target else {
                    drop(inbound);
                    continue;
                };
                tokio::spawn(async move {
                    let _ = inbound.set_nodelay(true);
                    if let Ok(mut outbound) = TcpStream::connect(target).await {
                        let _ = outbound.set_nodelay(true);
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
            }
        });

        let server = GatewayServer::new(Arc::clone(&kernel), server_config.clone());
        let serve_handle = server.clone();
        let task = tokio::spawn(async move { serve_handle.serve_listener(backend_listener).await });

        Ok(Self {
            kernel,
            oracle,
            addr,
            base_url,
            server_config,
            backend_addr,
            proxy_task: Some(proxy_task),
            server: Some(server),
            task: Some(task),
            kernel_task: Some(kernel_task),
        })
    }

    pub(crate) fn client(&self, token: &str) -> Result<OMachineClient, Box<dyn std::error::Error>> {
        let cfg = ClientConfig::new(&self.base_url, token);
        Ok(OMachineClient::new(cfg)?)
    }

    pub(crate) fn client_with(
        &self,
        token: &str,
        configure: impl FnOnce(&mut ClientConfig),
    ) -> Result<OMachineClient, Box<dyn std::error::Error>> {
        let mut cfg = ClientConfig::new(&self.base_url, token);
        configure(&mut cfg);
        Ok(OMachineClient::new(cfg)?)
    }

    /// Gracefully stops the running HTTP/WS server without stopping the underlying `Kernel`.
    pub(crate) async fn stop_server(&mut self) -> TestResult {
        *self
            .backend_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if let Some(server) = self.server.take() {
            server.shutdown();
        }
        if let Some(task) = self.task.take() {
            let join = tokio::time::timeout(Duration::from_secs(15), task).await?;
            join??;
        }
        Ok(())
    }

    /// Starts a fresh `GatewayServer` on a new backend port behind the stable harness listener.
    pub(crate) async fn restart_server(&mut self) -> TestResult {
        self.stop_server().await?;
        let backend_listener = TcpListener::bind("127.0.0.1:0").await?;
        let new_backend = backend_listener.local_addr()?;
        let server = GatewayServer::new(Arc::clone(&self.kernel), self.server_config.clone());
        let serve_handle = server.clone();
        let task = tokio::spawn(async move { serve_handle.serve_listener(backend_listener).await });
        *self
            .backend_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(new_backend);
        self.server = Some(server);
        self.task = Some(task);
        Ok(())
    }
}

impl Drop for GatewayTestRig {
    fn drop(&mut self) {
        if let Some(proxy_task) = self.proxy_task.take() {
            proxy_task.abort();
        }
        if let Some(server) = self.server.take() {
            server.shutdown();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.kernel.shutdown();
        if let Some(kernel_task) = self.kernel_task.take() {
            kernel_task.abort();
        }
    }
}

pub(crate) async fn timeout_op<T>(
    label: &str,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, Box<dyn std::error::Error>> {
    tokio::time::timeout(Duration::from_secs(15), fut)
        .await
        .map_err(|_| format!("timed out waiting for {label}").into())
}
