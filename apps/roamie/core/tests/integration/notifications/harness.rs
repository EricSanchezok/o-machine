// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A real push@1.0 extension and Control gateway. The distributor test double
//! exposes only the same challenge and sealed hint that the platform receives.

use crate::{
    harness::{Loopback, TestResult},
    runtime::operator,
};
use async_trait::async_trait;
use axum::{Json, Router, routing::post};
use gateway::{GatewayServer, ServerConfig};
use kernel::{
    CancelToken, Kernel,
    store::{EventStore, NewEvent},
};
use om_ext_push::{
    PushService,
    client::PushClient,
    contract,
    crypto::{Hint, Secret},
    relay::{self, ChallengeRequest, Outcome, Response, SendRequest},
};
use proto::{
    ExtensionConfigSnapshot, ExtensionManifest, PlaneAccess, SourceId, TokenPolicy, Value,
    actor::Actor,
    event::{AssistantTurn, EventKind, Part, Source},
    signal::{Signal, SignalChannel},
};
use sdk::{
    ClientConfig, ExtensionCallContext, ExtensionClient, ExtensionHandler, ExtensionHandlerError,
    ExtensionSignalContext, OMachineClient,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

struct ObservedPush {
    inner: Arc<PushService>,
    presence: watch::Sender<HashMap<SourceId, bool>>,
}

#[async_trait]
impl ExtensionHandler for ObservedPush {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.inner.on_registered(epoch, reconnected).await;
    }

    async fn on_config_changed(&self, config: Arc<ExtensionConfigSnapshot>) {
        self.inner.on_config_changed(config).await;
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        self.inner.on_signal_lagged(channel, skipped).await;
    }

    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        self.inner.on_signal(signal, ctx).await;
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        let observed = matches!(action, contract::PRESENCE | contract::REGISTER)
            .then(|| {
                let foreground = payload.get("foreground").and_then(Value::as_bool)?;
                let Actor::Control { source_id } = ctx.actor()? else {
                    return None;
                };
                Some((source_id.clone(), foreground))
            })
            .flatten();
        let result = self
            .inner
            .invoke_control(namespace, action, payload, ctx)
            .await;
        if result.is_ok()
            && let Some((source_id, foreground)) = observed
        {
            self.presence.send_modify(|states| {
                states.insert(source_id, foreground);
            });
        }
        result
    }
}

pub(super) struct Machine {
    pub admin: OMachineClient,
    pub relay: Relay,
    events: Arc<dyn EventStore>,
    kernel: Arc<Kernel>,
    gateway: GatewayServer,
    driver: OMachineClient,
    service: Arc<ObservedPush>,
    presence: watch::Receiver<HashMap<SourceId, bool>>,
    stop: CancelToken,
    server: JoinHandle<()>,
    extension: JoinHandle<()>,
}

pub(super) struct Relay {
    pub origin: String,
    pub inbound: mpsc::Receiver<String>,
    pub revoked: mpsc::Receiver<()>,
    listener: JoinHandle<()>,
}

fn active() -> Json<Response> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Json(Response::active(
        i64::try_from(now.as_millis()).unwrap_or_default() + 259_200_000,
    ))
}

fn distributor(received: mpsc::Sender<String>, revoked: mpsc::Sender<()>) -> Router {
    let challenges = received.clone();
    Router::new()
        .route(
            relay::CHALLENGE_PATH,
            post(move |Json(request): Json<ChallengeRequest>| async move {
                let hint = Hint::Challenge {
                    registration: request.registration,
                    challenge: Secret::generate(),
                };
                let _ = challenges.send(hint.encoded()).await;
                Json(Response::new(if request.address.token == "lost-reply" {
                    Outcome::Unknown
                } else {
                    Outcome::Accepted
                }))
            }),
        )
        .route(relay::CONFIRM_PATH, post(|| async { active() }))
        .route(relay::VERIFY_PATH, post(|| async { active() }))
        .route(
            relay::REVOKE_PATH,
            post(move || async move {
                let _ = revoked.send(()).await;
                Json(Response::new(Outcome::Accepted))
            }),
        )
        .route(
            relay::SEND_PATH,
            post(move |Json(request): Json<SendRequest>| async move {
                let _ = received.send(request.hint).await;
                Json(Response::new(Outcome::Accepted))
            }),
        )
}

impl Relay {
    pub(super) async fn start() -> TestResult<Self> {
        let (received, inbound) = mpsc::channel(16);
        let (revocations, revoked) = mpsc::channel(16);
        let distributor = distributor(received, revocations);
        let local = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", local.local_addr()?);
        let listener = tokio::spawn(async move {
            let _ = axum::serve(local, distributor).await;
        });
        Ok(Self {
            origin,
            inbound,
            revoked,
            listener,
        })
    }

    pub(super) async fn receive(&mut self) -> TestResult<String> {
        Ok(timeout(Duration::from_secs(8), self.inbound.recv())
            .await?
            .ok_or("distributor stopped")?)
    }
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

fn run_broker(
    driver: OMachineClient,
    service: Arc<ObservedPush>,
    origin: &str,
    stop: CancelToken,
) -> JoinHandle<()> {
    let mut config = ExtensionConfigSnapshot::default();
    config.extension_id = "push".into();
    config.revision = 1;
    config.values.insert("relay_origin".into(), origin.into());
    let extension =
        ExtensionClient::connect(driver, service.inner.registration()).with_initial_config(config);
    tokio::spawn(async move {
        extension.run(service, stop).await;
    })
}

impl Machine {
    pub(super) async fn start() -> TestResult<Self> {
        let relay = Relay::start().await?;
        let Loopback {
            listener,
            events,
            kernel,
            client,
            session,
        } = Loopback::new(None).await?;
        let admin = operator(&client, &session)?;
        let manifest: ExtensionManifest = toml::from_str(include_str!(
            "../../../../../../extensions/push/extension.toml"
        ))?;
        let id = manifest.default_extension_id()?;
        let credential = "test-notification-service";
        kernel.gateway().set_memory_token(
            credential,
            TokenPolicy {
                source_id: id.source_id(),
                label: None,
                planes: PlaneAccess {
                    data: false,
                    control: true,
                    extension: true,
                },
                extension: Some(manifest.bind_permissions(&id)?),
            },
        )?;
        let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());
        let runner = gateway.clone();
        let server = tokio::spawn(async move {
            let _ = runner.serve_listener(listener).await;
        });
        let driver = OMachineClient::new(ClientConfig::new(admin.active_endpoint(), credential))?;
        let inner = Arc::new(
            PushService::open(Source::new(id.source_id(), "extension"), driver.clone())
                .await
                .map_err(|error| error.message)?,
        );
        let (presence_tx, presence) = watch::channel(HashMap::new());
        let service = Arc::new(ObservedPush {
            inner,
            presence: presence_tx,
        });
        let stop = CancelToken::new();
        let extension = run_broker(driver.clone(), service.clone(), &relay.origin, stop.clone());
        let machine = Self {
            admin,
            relay,
            events,
            kernel,
            gateway,
            driver,
            service,
            presence,
            stop,
            server,
            extension,
        };
        machine.wait_for_origin(&machine.relay.origin).await?;
        Ok(machine)
    }

    pub(super) async fn switch_relay(&mut self, origin: &str) -> TestResult<()> {
        self.stop.cancel();
        timeout(Duration::from_secs(5), &mut self.extension).await??;
        self.stop = CancelToken::new();
        self.extension = run_broker(
            self.driver.clone(),
            self.service.clone(),
            origin,
            self.stop.clone(),
        );
        self.wait_for_origin(origin).await
    }

    async fn wait_for_origin(&self, origin: &str) -> TestResult<()> {
        let api = PushClient::new(&self.admin, "push")?;
        timeout(Duration::from_secs(5), async {
            while !api
                .status()
                .await
                .is_ok_and(|status| status.relay_origin.as_deref() == Some(origin))
            {
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await?;
        Ok(())
    }

    pub(super) async fn wait_backgrounded(&self, source: &SourceId) -> TestResult<()> {
        let mut rx = self.presence.clone();
        timeout(
            Duration::from_secs(6),
            rx.wait_for(|states| states.get(source) == Some(&false)),
        )
        .await??;
        Ok(())
    }

    pub(super) async fn reply(&self, source: &SourceId) -> TestResult<u64> {
        let reply = EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("a private event")],
            ..Default::default()
        });
        let saved = self
            .events
            .append(NewEvent::channel(source.clone(), None, reply, None))
            .await?;
        let event = saved.event().clone();
        let id = event.id;
        self.kernel.signals().publish(Signal::EventAppended {
            event,
            standalone: false,
        });
        Ok(id)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop.cancel();
        self.gateway.shutdown();
        self.kernel.shutdown();
        self.server.abort();
        self.extension.abort();
    }
}
