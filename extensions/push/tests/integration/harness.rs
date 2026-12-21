// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A loopback OMS on real Control and Extension transports, with a recording relay.
//! No application credentials, live vendor calls or inference are needed.

use async_trait::async_trait;
use axum::{Json, Router, extract::State, routing::post};
use gateway::{GatewayServer, ServerConfig};
use kernel::{
    CancelToken, Kernel, KernelConfig, SystemClock,
    oracle::{InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle},
    store::BlobStore,
};
use om_ext_push::{
    PushService,
    client::PushClient,
    contract::Register,
    relay::{self, Grant, Outcome, Response, SendRequest},
    state::Device,
};
use proto::{
    ExtensionConfigSnapshot, ExtensionManifest, PlaneAccess, SourceId, TokenPolicy, event::Source,
};
use sdk::{ClientConfig, ExtensionClient, OMachineClient};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use storage::StorageBundle;
use tokio::{
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct NoInference;
#[async_trait]
impl Oracle for NoInference {
    fn model(&self, _: &str) -> Option<ModelSpec> {
        None
    }
    fn models(&self) -> Vec<ModelSpec> {
        vec![]
    }
    async fn infer(
        &self,
        _: InferRequest<'_>,
        _: &dyn BlobStore,
        _: &CancelToken,
        _: &(dyn for<'a> Fn(InferDelta<'a>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        panic!("push must not invoke a model")
    }
}

pub(super) struct Harness {
    pub kernel: Arc<Kernel>,
    pub service: Arc<PushService>,
    pub driver: OMachineClient,
    pub phone: OMachineClient,
    pub other: OMachineClient,
    pub sibling: OMachineClient,
    pub source: SourceId,
    pub origin: String,
    pub received: mpsc::Receiver<SendRequest>,
    pub refuse_next: Arc<AtomicBool>,
    stop: CancelToken,
    server: GatewayServer,
    tasks: Vec<JoinHandle<()>>,
}

const SIBLING: &str = "fixture-sibling";

async fn record(
    State((tx, refuse_next)): State<(mpsc::Sender<SendRequest>, Arc<AtomicBool>)>,
    Json(request): Json<SendRequest>,
) -> Json<Response> {
    if tx.send(request).await.is_err() {
        return Json(Response::new(Outcome::Unknown));
    }
    Json(Response::new(
        if refuse_next.swap(false, Ordering::SeqCst) {
            Outcome::Retryable
        } else {
            Outcome::Accepted
        },
    ))
}

async fn start_relay(
    refuse_next: Arc<AtomicBool>,
) -> TestResult<(String, mpsc::Receiver<SendRequest>, JoinHandle<()>)> {
    let (tx, received) = mpsc::channel(16);
    let relay = Router::new()
        .route(
            relay::VERIFY_PATH,
            post(|Json(_): Json<Grant>| async {
                Json(Response::active(
                    jiff::Timestamp::now().as_millisecond() + 300_000,
                ))
            }),
        )
        .route(relay::SEND_PATH, post(record))
        .with_state((tx, refuse_next));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let relay_task = tokio::spawn(async move {
        let _ = axum::serve(listener, relay).await;
    });
    Ok((origin, received, relay_task))
}

impl Harness {
    pub(super) async fn start() -> TestResult<Self> {
        Self::with_storage(StorageBundle::in_memory(), None).await
    }

    pub(super) async fn with_storage(
        storage: StorageBundle,
        old: Option<Register>,
    ) -> TestResult<Self> {
        let refuse_next = Arc::new(AtomicBool::new(false));
        let (origin, received, relay_task) = start_relay(refuse_next.clone()).await?;
        let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
        let id = manifest.default_extension_id()?;
        let kernel = Arc::new(Kernel::with_clock(
            KernelConfig::default(),
            SystemClock::shared(),
            storage.into_kernel_deps(Arc::new(NoInference)),
        ));
        let gateway = kernel.gateway();
        gateway.init_ephemeral_identity(None, None, vec![]).await?;
        let source = SourceId::new("mobile:shared")?;
        gateway.set_memory_token("fixture-phone", TokenPolicy::full(source.clone()))?;
        gateway.set_memory_token(SIBLING, TokenPolicy::full(source.clone()))?;
        gateway.set_memory_token(
            "fixture-other",
            TokenPolicy::full(SourceId::new("mobile:other")?),
        )?;
        gateway.set_memory_token(
            "fixture-broker",
            TokenPolicy {
                source_id: id.source_id(),
                planes: PlaneAccess {
                    data: false,
                    extension: true,
                    control: true,
                },
                extension: Some(manifest.bind_permissions(&id)?),
                label: None,
            },
        )?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = GatewayServer::new(kernel.clone(), ServerConfig::default());
        let runner = server.clone();
        let server_task = tokio::spawn(async move {
            let _ = runner.serve_listener(listener).await;
        });
        let client = |token: &str| OMachineClient::new(ClientConfig::new(&endpoint, token));
        let phone = client("fixture-phone")?;
        let sibling = client(SIBLING)?;
        let other = client("fixture-other")?;
        let driver = client("fixture-broker")?;
        if let Some(old) = old {
            let now = jiff::Timestamp::now().as_millisecond();
            let device = Device::enroll(source.clone(), &old, old.expires_at_ms, now)
                .ok_or("invalid old registration")?;
            let key = format!("devices.v1.{}", old.installation.fingerprint().encoded());
            driver
                .state()
                .set(&key, serde_json::to_value(device)?)
                .await?;
        }
        let service = Arc::new(
            PushService::open(Source::new(id.source_id(), "extension"), driver.clone())
                .await
                .map_err(|e| e.message)?,
        );
        let mut config = ExtensionConfigSnapshot::default();
        config.extension_id = "push".into();
        config.revision = 3;
        config
            .values
            .insert("relay_origin".into(), origin.clone().into());
        let extension = ExtensionClient::connect(driver.clone(), service.registration())
            .with_initial_config(config);
        let stop = CancelToken::new();
        let cancel = stop.clone();
        let runner = service.clone();
        let task = tokio::spawn(async move {
            extension.run(runner, cancel).await;
        });
        let api = PushClient::new(&phone, "push")?;
        timeout(Duration::from_secs(5), async {
            while !api
                .status()
                .await
                .is_ok_and(|status| status.relay_origin.as_ref() == Some(&origin))
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        Ok(Self {
            kernel,
            service,
            driver,
            phone,
            sibling,
            other,
            source,
            origin,
            received,
            refuse_next,
            stop,
            server,
            tasks: vec![relay_task, server_task, task],
        })
    }

    pub(super) fn revoke_sibling(&self) {
        assert!(self.kernel.gateway().revoke_memory_token(SIBLING));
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
