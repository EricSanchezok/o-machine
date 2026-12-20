// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A real push@1.0 extension and Control gateway. The distributor test double
//! exposes only the same challenge and sealed hint that the platform receives.

use crate::{
    harness::{Loopback, TestResult},
    runtime::operator,
};
use axum::{Json, Router, routing::post};
use gateway::{GatewayServer, ServerConfig};
use kernel::{
    CancelToken, Kernel,
    store::{EventStore, NewEvent},
};
use om_ext_push::{
    PushService,
    client::PushClient,
    crypto::{Hint, Secret},
    relay::{self, ChallengeRequest, Outcome, Response, SendRequest},
};
use proto::{
    ExtensionConfigSnapshot, ExtensionManifest, PlaneAccess, SourceId, TokenPolicy,
    event::{AssistantTurn, EventKind, Part, Source},
    signal::Signal,
};
use sdk::{ClientConfig, ExtensionClient, OMachineClient};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

pub(super) struct Machine {
    pub admin: OMachineClient,
    pub origin: String,
    pub inbound: mpsc::Receiver<String>,
    pub revoked: mpsc::Receiver<()>,
    events: Arc<dyn EventStore>,
    kernel: Arc<Kernel>,
    gateway: GatewayServer,
    stop: CancelToken,
    tasks: Vec<JoinHandle<()>>,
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
                Json(Response::new(Outcome::Accepted))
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

impl Machine {
    pub(super) async fn start() -> TestResult<Self> {
        let (received, inbound) = mpsc::channel(16);
        let (revocations, revoked) = mpsc::channel(16);
        let distributor = distributor(received, revocations);
        let local = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", local.local_addr()?);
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
        let relay = tokio::spawn(async move {
            let _ = axum::serve(local, distributor).await;
        });
        let driver = OMachineClient::new(ClientConfig::new(admin.active_endpoint(), credential))?;
        let service = Arc::new(
            PushService::open(Source::new(id.source_id(), "extension"), driver.clone())
                .await
                .map_err(|error| error.message)?,
        );
        let mut config = ExtensionConfigSnapshot::default();
        config.extension_id = "push".into();
        config.revision = 1;
        config
            .values
            .insert("relay_origin".into(), origin.clone().into());
        let extension =
            ExtensionClient::connect(driver, service.registration()).with_initial_config(config);
        let stop = CancelToken::new();
        let cancel = stop.clone();
        let handler = tokio::spawn(async move {
            extension.run(service, cancel).await;
        });
        let machine = Self {
            admin,
            origin,
            inbound,
            revoked,
            events,
            kernel,
            gateway,
            stop,
            tasks: vec![server, relay, handler],
        };
        let api = PushClient::new(&machine.admin, "push")?;
        timeout(Duration::from_secs(5), async {
            while !api
                .status()
                .await
                .is_ok_and(|status| status.relay_origin.as_ref() == Some(&machine.origin))
            {
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await?;
        Ok(machine)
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

    pub(super) async fn receive(&mut self) -> TestResult<String> {
        Ok(timeout(Duration::from_secs(4), self.inbound.recv())
            .await?
            .ok_or("distributor stopped")?)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop.cancel();
        self.gateway.shutdown();
        self.kernel.shutdown();
        for task in &self.tasks {
            task.abort();
        }
    }
}
