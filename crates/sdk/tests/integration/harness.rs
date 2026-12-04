// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Self-contained loopback TCP/HTTP/WS test harness for verifying [`sdk::ExtensionClient`]
//! against a live [`gateway::GatewayServer`] + [`kernel::Kernel`] + [`storage::StorageBundle`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, Kernel, KernelConfig};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Part};
use proto::{SourceId, Value};
use sdk::{ClientConfig, OMachineClient};
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub(crate) const TOKEN_DATA: &str = "tok-data-alice";
pub(crate) const TOKEN_CONTROL: &str = "tok-control-admin";

pub(crate) struct ScriptedStep {
    turn: AssistantTurn,
}

impl ScriptedStep {
    pub(crate) fn turn(turn: AssistantTurn) -> Self {
        Self { turn }
    }
}

#[derive(Default)]
pub(crate) struct ScriptedOracle {
    steps: Mutex<VecDeque<ScriptedStep>>,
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
        }]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let next = self
            .steps
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front())
            .unwrap_or_else(|| ScriptedStep::turn(text_turn("default-ok")));

        let finish_reason = if next.turn.calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        Ok(InferOutcome {
            turn: next.turn,
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "test-vendor".to_owned(),
                input_tokens: 64,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 16,
                reasoning_tokens: 0,
                cost_usd: Some(0.001),
                ttft_ms: Some(2),
                latency_ms: 8,
            },
            finish_reason,
        })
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
        calls: vec![CapabilityCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            args,
        }],
    }
}

pub(crate) struct SdkTestRig {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) oracle: Arc<ScriptedOracle>,
    pub(crate) base_url: String,
    server: Option<GatewayServer>,
    task: Option<JoinHandle<gateway::Result<()>>>,
    kernel_task: Option<JoinHandle<()>>,
}

impl SdkTestRig {
    pub(crate) async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let oracle = Arc::new(ScriptedOracle::default());
        let deps =
            StorageBundle::in_memory().into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>);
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

        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move {
            let _ = kernel_runner.run().await;
        });

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);

        gw.init_ephemeral_identity(
            Some("Test O-Machine".to_owned()),
            Some("test.local".to_owned()),
            vec![base_url.clone()],
        )
        .await?;

        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let serve_handle = server.clone();
        let task = tokio::spawn(async move { serve_handle.serve_listener(listener).await });

        Ok(Self {
            kernel,
            oracle,
            base_url,
            server: Some(server),
            task: Some(task),
            kernel_task: Some(kernel_task),
        })
    }

    pub(crate) fn client(&self, token: &str) -> Result<OMachineClient, Box<dyn std::error::Error>> {
        Ok(OMachineClient::new(ClientConfig::new(
            &self.base_url,
            token,
        ))?)
    }
}

impl Drop for SdkTestRig {
    fn drop(&mut self) {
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
    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .map_err(|_| format!("timed out waiting for {label}").into())
}
