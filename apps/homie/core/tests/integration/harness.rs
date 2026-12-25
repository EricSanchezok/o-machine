// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real loopback in-process `Kernel` + `GatewayServer` integration test harness for
//! `o-machine-homie-core`.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    extract::Request,
    middleware::{self, Next},
};
use gateway::{ClientConfig, CreatePairingRequest, GatewayServer, OMachineClient, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, Kernel, KernelConfig};
use o_machine_homie_core::contract::{ConnectionState, HomieEvent, PairMachineInput};
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Part};
use proto::{SourceId, Value};
use storage::StorageBundle;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

use crate::TestResult;

pub(crate) const TOKEN_ADMIN: &str = "tok-homie-test-admin";

pub(crate) enum ScriptedStep {
    Immediate {
        reasoning: Vec<String>,
        chunks: Vec<String>,
        turn: AssistantTurn,
        gate: Option<Arc<Notify>>,
    },
    WaitUntilCancelled {
        started: Arc<Notify>,
    },
}

impl ScriptedStep {
    pub(crate) fn turn(turn: AssistantTurn) -> Self {
        Self::Immediate {
            reasoning: Vec::new(),
            chunks: Vec::new(),
            turn,
            gate: None,
        }
    }

    pub(crate) fn streaming(reasoning: Vec<&str>, chunks: Vec<&str>, turn: AssistantTurn) -> Self {
        Self::Immediate {
            reasoning: reasoning.into_iter().map(str::to_owned).collect(),
            chunks: chunks.into_iter().map(str::to_owned).collect(),
            turn,
            gate: None,
        }
    }

    pub(crate) fn streaming_gated(
        reasoning: Vec<&str>,
        chunks: Vec<&str>,
        turn: AssistantTurn,
        gate: Arc<Notify>,
    ) -> Self {
        Self::Immediate {
            reasoning: reasoning.into_iter().map(str::to_owned).collect(),
            chunks: chunks.into_iter().map(str::to_owned).collect(),
            turn,
            gate: Some(gate),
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
        let lookup = match id {
            "default" => "foreground",
            other => other.split_once('/').map_or(other, |(_, m)| m),
        };
        self.models().into_iter().find(|m| m.id == lookup)
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![
            ModelSpec {
                id: "foreground".to_owned(),
                vendor: "test-vendor".to_owned(),
                supported_mimes: vec!["text/*".to_owned(), "image/*".to_owned()],
                max_context_tokens: 128_000,
                max_output_tokens: 4_096,
                supports_reasoning: Some(true),
            },
            ModelSpec {
                id: "fast".to_owned(),
                vendor: "test-vendor".to_owned(),
                supported_mimes: vec!["text/*".to_owned()],
                max_context_tokens: 64_000,
                max_output_tokens: 4_096,
                supports_reasoning: Some(false),
            },
        ]
    }

    fn route_aliases(&self) -> Vec<String> {
        vec!["default".to_owned()]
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
            ScriptedStep::Immediate {
                reasoning,
                chunks,
                turn,
                gate,
            } => {
                if let Some(gate) = gate {
                    tokio::select! {
                        () = gate.notified() => {}
                        () = cancel.cancelled() => {
                            return Ok(InferOutcome {
                                turn: text_turn("cancelled"),
                                usage: sample_usage(req.model),
                                finish_reason: FinishReason::Cancelled,
                            });
                        }
                    }
                }
                for r in &reasoning {
                    on_delta(InferDelta::Reasoning(r));
                }
                for c in &chunks {
                    on_delta(InferDelta::Text(c));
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
                on_delta(InferDelta::Reasoning("working steadily..."));
                started.notify_one();
                cancel.cancelled().await;
                Ok(InferOutcome {
                    turn: text_turn("cancelled"),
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
        reasoning_tokens: 4,
        cost_usd: Some(0.001),
        ttft_ms: Some(1),
        latency_ms: 5,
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

pub(crate) struct HomieTestRig {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) oracle: Arc<ScriptedOracle>,
    pub(crate) base_url: String,
    server: Option<GatewayServer>,
    server_task: Option<JoinHandle<gateway::Result<()>>>,
    kernel_task: Option<JoinHandle<()>>,
}

impl HomieTestRig {
    pub(crate) async fn start() -> TestResult<Self> {
        Self::with_additional_endpoints(Vec::new()).await
    }

    pub(crate) async fn with_additional_endpoints(additional: Vec<String>) -> TestResult<Self> {
        Self::start_server(additional, None).await
    }

    pub(crate) async fn counting_blob_reads(requests: Arc<AtomicUsize>) -> TestResult<Self> {
        Self::start_server(Vec::new(), Some(requests)).await
    }

    async fn start_server(
        additional: Vec<String>,
        reads: Option<Arc<AtomicUsize>>,
    ) -> TestResult<Self> {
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
        gw.set_memory_token(TOKEN_ADMIN, TokenPolicy::full(SourceId::new("ops:admin")?))?;

        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move {
            let _ = kernel_runner.run().await;
        });

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        gw.init_ephemeral_identity(
            Some("Homie Test Server".to_owned()),
            Some("homie-test.local".to_owned()),
            std::iter::once(base_url.clone())
                .chain(additional)
                .collect(),
        )
        .await?;

        let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
        let serve_handle = server.clone();
        let server_task = tokio::spawn(async move {
            let Some(counter) = reads else {
                return serve_handle.serve_listener(listener).await;
            };
            let router = serve_handle.router().layer(middleware::from_fn(
                move |req: Request, next: Next| {
                    if matches!(req.method().as_str(), "HEAD" | "GET")
                        && req.uri().path().starts_with("/v1/blobs/")
                    {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                    async move { next.run(req).await }
                },
            ));
            axum::serve(listener, router).await?;
            Ok(())
        });

        Ok(Self {
            kernel,
            oracle,
            base_url,
            server: Some(server),
            server_task: Some(server_task),
            kernel_task: Some(kernel_task),
        })
    }

    pub(crate) fn admin_client(&self) -> TestResult<OMachineClient> {
        Ok(OMachineClient::new(ClientConfig::new(
            &self.base_url,
            TOKEN_ADMIN,
        ))?)
    }

    pub(crate) async fn mint_pairing_uri(&self) -> TestResult<String> {
        let admin = self.admin_client()?;
        let mut req = CreatePairingRequest::full_peer();
        req.label = Some("Homie Test Peer".to_owned());
        let created = admin.pairing().create(&req).await?;
        Ok(created.uri)
    }

    /// Pairs a fresh [`HomieRuntime`] rooted in a new [`TempDir`] and waits until connected.
    pub(crate) async fn pair_fresh_homie(
        &self,
        machine_name: &str,
    ) -> TestResult<(TempDir, HomieRuntime, broadcast::Receiver<HomieEvent>)> {
        let dir = TempDir::new()?;
        let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
        let mut rx = runtime.subscribe();
        let uri = self.mint_pairing_uri().await?;
        let _ = runtime
            .pair_machine(&PairMachineInput {
                pairing_uri: uri,
                machine_name: Some(machine_name.to_owned()),
                label: None,
                device_label: Some("Homie Integration".to_owned()),
                allow_insecure_http: false,
            })
            .await?;
        wait_for_connected(&runtime, &mut rx).await?;
        Ok((dir, runtime, rx))
    }
}

impl Drop for HomieTestRig {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.shutdown();
        }
        self.kernel.shutdown();
        if let Some(t) = self.server_task.take() {
            t.abort();
        }
        if let Some(t) = self.kernel_task.take() {
            t.abort();
        }
    }
}

pub(crate) async fn timeout_op<T>(label: &str, fut: impl Future<Output = T>) -> TestResult<T> {
    tokio::time::timeout(Duration::from_secs(10), fut)
        .await
        .map_err(|_| format!("timed out waiting for {label}").into())
}

pub(crate) async fn wait_for_connected(
    runtime: &HomieRuntime,
    rx: &mut broadcast::Receiver<HomieEvent>,
) -> TestResult {
    if runtime.machine_snapshot().connection == ConnectionState::Connected {
        return Ok(());
    }
    wait_for_event(rx, "MachineChanged(Connected)", |ev| {
        matches!(
            ev,
            HomieEvent::MachineChanged(snap) if snap.connection == ConnectionState::Connected
        )
    })
    .await?;
    Ok(())
}

pub(crate) async fn wait_for_event(
    rx: &mut broadcast::Receiver<HomieEvent>,
    label: &str,
    mut predicate: impl FnMut(&HomieEvent) -> bool,
) -> TestResult<HomieEvent> {
    timeout_op(label, async {
        loop {
            match rx.recv().await {
                Ok(ev) if predicate(&ev) => return Ok(ev),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(
                        format!("broadcast channel closed while waiting for {label}").into(),
                    );
                }
            }
        }
    })
    .await?
}

pub(crate) async fn stage_and_wait_ready(
    runtime: &HomieRuntime,
    rx: &mut broadcast::Receiver<HomieEvent>,
    paths: Vec<String>,
) -> TestResult<Vec<String>> {
    use o_machine_homie_core::contract::{BlobStageUploadsInput, BlobUploadStage};

    let staged = runtime
        .stage_blob_uploads(&BlobStageUploadsInput {
            session: None,
            paths,
        })
        .await?;
    let ids: Vec<String> = staged.iter().map(|item| item.upload_id.clone()).collect();
    if !runtime
        .blob_upload_snapshot()
        .iter()
        .all(|item| !ids.contains(&item.upload_id) || item.stage == BlobUploadStage::Ready)
    {
        wait_for_event(rx, "staged uploads ready", |ev| {
            matches!(
                ev,
                HomieEvent::BlobUploadsChanged(items)
                    if ids.iter().all(|id| {
                        items
                            .iter()
                            .any(|it| it.upload_id == *id && it.stage == BlobUploadStage::Ready)
                    })
            )
        })
        .await?;
    }
    Ok(ids)
}
