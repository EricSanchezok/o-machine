// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise the real gateway, extension registration, hook and tool dispatch.
//! The test oracle chooses a phone only from what appears in its context.
use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::{
    Kernel, KernelConfig, SystemClock,
    oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle},
    store::BlobStore,
    telemetry::Usage,
};
use om_ext_location::host::LocationService;
use proto::{
    ExtensionManifest, PlaneAccess, SourceId, TokenPolicy,
    capability::{CapabilityCall, encode_remote_capability_name},
    control::TimelineSubmitRequest,
    event::{AssistantTurn, EventKind, Part, Priority, Source},
};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use storage::StorageBundle;
use tokio::{
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct SelectPhone {
    tool: String,
    observations: mpsc::UnboundedSender<Value>,
}

#[async_trait]
impl Oracle for SelectPhone {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }
    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("mock/default")]
    }
    async fn infer(
        &self,
        req: InferRequest<'_>,
        _: &dyn BlobStore,
        _: &CancelToken,
        _: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let mut calls = vec![];
        if let Some(EventKind::CapabilityResult {
            is_error, parts, ..
        }) = req.context.items.last()
        {
            let _ = self
                .observations
                .send(json!({"error":is_error,"parts":parts}));
        } else {
            let phones = req
                .context
                .items
                .iter()
                .rev()
                .find_map(|item| {
                    let EventKind::User { parts } = item else {
                        return None;
                    };
                    parts.iter().find_map(|part| {
                        let Part::Text { text } = part else {
                            return None;
                        };
                        if let Some(marker) =
                            text.split_once("<device_locations status=\"budget_exceeded\" count=\"")
                            && let Some((count, _)) = marker.1.split_once("\" />")
                        {
                            return Some(json!({
                                "status": "budget_exceeded",
                                "count": count.parse::<usize>().ok()?
                            }));
                        }
                        let list = text.split_once("<device_locations count=\"")?.1;
                        let (count, body) = list.split_once("\">")?;
                        let raw = body.split_once("</device_locations>")?.0;
                        let rows = serde_json::from_str::<Vec<Value>>(raw).ok()?;
                        (count.parse::<usize>().ok()? == rows.len()).then_some(json!(rows))
                    })
                })
                .ok_or_else(|| {
                    kernel::KernelError::InvalidArgument(
                        "Missing or inconsistent current phone list".into(),
                    )
                })?;
            if let Some(rows) = phones.as_array()
                && rows.len() == 2
                && let Some(target) = rows.iter().find(|phone| phone["platform"] == "ios")
            {
                calls.push(CapabilityCall::new(
                    "target",
                    self.tool.clone(),
                    json!({"device":target["device"]}),
                ));
            }
            let _ = self.observations.send(phones);
        }
        let finish_reason = if calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![],
                calls,
                reasoning: vec![],
            },
            usage: Usage {
                model: "mock/default".into(),
                vendor: "mock".into(),
                input_tokens: 1,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason,
        })
    }
}

pub(super) struct Harness {
    pub phone: OMachineClient,
    pub sibling: OMachineClient,
    pub other: OMachineClient,
    observations: mpsc::UnboundedReceiver<Value>,
    pub kernel: Arc<Kernel>,
    server: GatewayServer,
    stop: CancelToken,
    tasks: Vec<JoinHandle<()>>,
}

impl Harness {
    pub(super) async fn start() -> TestResult<Self> {
        Self::with_source("mobile:one").await
    }

    pub(super) async fn with_source(phone: &str) -> TestResult<Self> {
        Self::with_options(phone, KernelConfig::default()).await
    }

    pub(super) async fn with_hook_budget(max_dynamic_hook_bytes: usize) -> TestResult<Self> {
        let config = KernelConfig {
            max_dynamic_hook_bytes,
            ..KernelConfig::default()
        };
        Self::with_options("mobile:one", config).await
    }

    async fn with_options(phone: &str, config: KernelConfig) -> TestResult<Self> {
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        manifest.validate()?;
        let id = manifest.default_extension_id()?;
        let (tx, observations) = mpsc::unbounded_channel();
        let tool = encode_remote_capability_name(&id.source_id(), "location", "locate");
        let oracle = SelectPhone {
            tool: tool.clone(),
            observations: tx,
        };
        let kernel = Arc::new(Kernel::with_clock(
            config,
            SystemClock::shared(),
            StorageBundle::in_memory().into_kernel_deps(Arc::new(oracle)),
        ));
        let gateway = kernel.gateway();
        gateway.init_ephemeral_identity(None, None, vec![]).await?;
        for (token, source) in [
            ("phone", phone),
            ("sibling", phone),
            ("other", "desktop:other"),
        ] {
            gateway.set_memory_token(token, TokenPolicy::full(SourceId::new(source)?))?;
        }
        gateway.set_memory_token(
            "broker",
            TokenPolicy {
                source_id: id.source_id(),
                label: None,
                planes: PlaneAccess {
                    control: true,
                    extension: true,
                    data: false,
                },
                extension: Some(manifest.bind_permissions(&id)?),
            },
        )?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(kernel.clone(), ServerConfig::default());
        let runner = server.clone();
        let core = kernel.clone();
        let server_task = tokio::spawn(async move {
            let _ = runner.serve_listener(listener).await;
        });
        let kernel_task = tokio::spawn(async move {
            let _ = core.run().await;
        });
        let client = |token: &str| OMachineClient::new(ClientConfig::new(&endpoint, token));
        let service = Arc::new(LocationService::new(Source::new(
            id.source_id(),
            "extension",
        ))?);
        let ext = ExtensionClient::connect(client("broker")?, service.registration()?);
        let stop = CancelToken::new();
        let cancel = stop.clone();
        let extension_task = tokio::spawn(async move {
            ext.run(service, cancel).await;
        });
        let app = Self {
            phone: client("phone")?,
            sibling: client("sibling")?,
            other: client("other")?,
            observations,
            kernel,
            server,
            stop,
            tasks: vec![extension_task, kernel_task, server_task],
        };
        timeout(Duration::from_secs(10), async {
            while !app
                .kernel
                .capabilities()
                .foreground_capabilities()
                .iter()
                .any(|c| c.name == tool)
            {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        assert!(
            !app.kernel
                .capabilities()
                .bot_capabilities()
                .iter()
                .any(|c| c.name == tool)
        );
        Ok(app)
    }

    pub(super) async fn ask(&mut self) -> TestResult<Value> {
        self.other
            .timeline()
            .submit(&TimelineSubmitRequest {
                parts: vec![Part::text("Where is the iPhone?")],
                priority: Priority::Normal,
                source_kind: None,
                source_id: None,
                idempotency_key: None,
                reply_to: None,
                meta: serde_json::Map::new(),
            })
            .await?;
        self.next().await
    }

    pub(super) async fn next(&mut self) -> TestResult<Value> {
        timeout(Duration::from_secs(10), self.observations.recv())
            .await?
            .ok_or_else(|| "missing inference".into())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stop.cancel();
        self.server.shutdown();
        self.kernel.shutdown();
        for task in &self.tasks {
            task.abort();
        }
    }
}
