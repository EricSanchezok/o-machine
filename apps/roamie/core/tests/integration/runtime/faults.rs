// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Inject HTTP failures at the loopback boundary while keeping the real SDK and socket connections.

use super::{enroll, host, operator, wait_until};
use crate::{
    harness::{DeviceVault, Loopback, TestResult},
    local_storage::{input, layout},
};
use axum::{
    body::Body,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
};
use gateway::{GatewayServer, ServerConfig, protocol::HEADER_MACHINE_ID};
use o_machine_roamie_core::{
    contract::{
        blob::MessageAttachment,
        identifiers::{LocalAttachmentId, LocalMessageId},
    },
    runtime::{RoamieRuntime, RuntimeConfig, SessionHandle, UploadProgress},
    storage::StagedAttachment,
};
use proto::{BlobId, BotId, MachineId, Signal, event::BlobData, store::BotStatus};
use sdk::CreatePairingRequest;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

fn control_response(id: &MachineId, value: &serde_json::Value) -> Response {
    Response::builder()
        .header(HEADER_MACHINE_ID, id.as_str())
        .header("content-type", "application/json")
        .body(Body::from(value.to_string()))
        .unwrap_or_default()
}

pub(super) enum Reply {
    PauseBody,
    Forward,
    Reject(StatusCode),
    WithoutIdentity(StatusCode),
    WrongMachine,
    Control(serde_json::Value),
    CaptureControl(
        oneshot::Sender<proto::wire::ControlRequest>,
        serde_json::Value,
    ),
    CorruptBody,
    LegacyHead,
}

struct PlannedReply {
    reply: Reply,
    barrier: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

#[derive(Default)]
struct Responses(Mutex<HashMap<String, VecDeque<PlannedReply>>>);

impl Responses {
    fn queue(&self, path: &str, reply: PlannedReply) -> TestResult {
        self.0
            .lock()
            .map_err(|_| "response queue poisoned")?
            .entry(path.to_owned())
            .or_default()
            .push_back(reply);
        Ok(())
    }

    async fn respond(&self, id: &MachineId, request: Request, next: Next) -> Response {
        let path = request
            .uri()
            .path_and_query()
            .map_or("", |value| value.as_str());
        let plan = self
            .0
            .lock()
            .ok()
            .and_then(|mut routes| routes.get_mut(path)?.pop_front());
        let Some(PlannedReply { reply, barrier }) = plan else {
            return next.run(request).await;
        };
        if matches!(reply, Reply::PauseBody)
            && let Some((arrived, release)) = barrier
        {
            use futures_util::{StreamExt as _, stream};
            let (parts, body) = next.run(request).await.into_parts();
            let mut bytes = axum::body::to_bytes(body, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
                .await
                .unwrap_or_default();
            let prefix = bytes.split_to(bytes.len() / 2);
            let chunks =
                stream::iter([Ok::<_, std::io::Error>(prefix)]).chain(stream::once(async move {
                    let _ = arrived.send(());
                    let _ = release.await;
                    Ok(bytes)
                }));
            return Response::from_parts(parts, Body::from_stream(chunks));
        }
        if let Some((arrived, release)) = barrier {
            let _ = arrived.send(());
            let _ = release.await;
        }
        let (status, machine) = match reply {
            Reply::Forward | Reply::PauseBody => return next.run(request).await,
            Reply::Control(value) => return control_response(id, &value),
            Reply::CaptureControl(sender, value) => {
                if let Ok(bytes) = axum::body::to_bytes(request.into_body(), 8192).await
                    && let Ok(input) = serde_json::from_slice(&bytes)
                {
                    let _ = sender.send(input);
                }
                return control_response(id, &value);
            }
            Reply::LegacyHead => {
                let mut response = next.run(request).await;
                response
                    .headers_mut()
                    .remove(gateway::protocol::HEADER_BLOB_PREVIEW_VERSION);
                return response;
            }
            Reply::CorruptBody => {
                let (parts, body) = next.run(request).await.into_parts();
                let mut bytes = axum::body::to_bytes(body, proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
                    .await
                    .unwrap_or_default()
                    .to_vec();
                if let Some(first) = bytes.first_mut() {
                    *first ^= 1;
                }
                return Response::from_parts(parts, Body::from(bytes));
            }
            Reply::WithoutIdentity(status) => {
                return Response::builder()
                    .status(status)
                    .body(Body::from("upstream unavailable"))
                    .unwrap_or_default();
            }
            Reply::Reject(status) => (status, id.clone()),
            Reply::WrongMachine => (
                StatusCode::CONFLICT,
                MachineId::from_sha256_bytes(&[33; 32]),
            ),
        };
        Response::builder()
            .status(status)
            .header(HEADER_MACHINE_ID, machine.as_str())
            .body(Body::empty())
            .unwrap_or_default()
    }
}

pub(super) struct HeldReply {
    pub arrived: oneshot::Receiver<()>,
    pub release: oneshot::Sender<()>,
}

pub(super) struct Connected {
    pub layout: o_machine_roamie_core::layout::RoamieLayout,
    pub runtime: RoamieRuntime,
    pub session: SessionHandle,
    pub vault: Arc<DeviceVault>,
    pub admin: sdk::OMachineClient,
    kernel: Arc<kernel::Kernel>,
    pub events: Arc<dyn kernel::store::EventStore>,
    responses: Arc<Responses>,
}

impl Connected {
    /// HTTP can reach a held reply before the worker publishes the new attempts.
    /// Return the whole snapshot that first shows the expected upload.
    pub(super) async fn wait_for_upload_progress(
        &self,
        matches_upload: impl Fn(&UploadProgress) -> bool,
    ) -> TestResult<Vec<UploadProgress>> {
        let status = self
            .runtime
            .subscribe()
            .wait_for(|status| status.upload_progress.iter().any(&matches_upload))
            .await?;
        Ok(status.upload_progress)
    }

    pub(super) async fn spawn_bot(&self) -> TestResult<BotId> {
        let revision = self.runtime.status().bot_revision;
        let bot = self.session.spawn_bot("task".into(), "test".into()).await?;
        self.runtime
            .subscribe()
            .wait_for(|s| s.bot_revision > revision)
            .await?;
        Ok(bot.bot_id)
    }

    pub(super) async fn upload_blob(&self, bytes: Vec<u8>) -> TestResult<BlobId> {
        Ok(self
            .admin
            .blobs()
            .upload(BlobData::new("application/octet-stream", None, bytes))
            .await?
            .id)
    }

    pub(super) async fn enqueue_attachment(
        &self,
        ordinal: u128,
        name: &str,
        length: usize,
    ) -> TestResult<LocalMessageId> {
        let local = LocalMessageId::new(ordinal)?;
        let attachment_id = LocalAttachmentId::new(ordinal)?;
        let mut draft = input(local);
        draft
            .draft
            .attachments
            .push(MessageAttachment::Staged { attachment_id });
        self.session
            .enqueue(
                draft,
                vec![StagedAttachment {
                    local_message_id: local,
                    attachment_id,
                    mime: "application/octet-stream".into(),
                    name: Some(name.into()),
                    content: vec![42; length],
                }],
            )
            .await?;
        Ok(local)
    }

    pub(super) fn next_reply(&self, path: &str, reply: Reply) -> TestResult {
        self.responses.queue(
            path,
            PlannedReply {
                reply,
                barrier: None,
            },
        )
    }

    pub(super) fn hold_reply(&self, path: &str, reply: Reply) -> TestResult<HeldReply> {
        let (release, wait) = oneshot::channel();
        let (notify, arrived) = oneshot::channel();
        self.responses.queue(
            path,
            PlannedReply {
                reply,
                barrier: Some((notify, wait)),
            },
        )?;
        Ok(HeldReply { arrived, release })
    }

    pub(super) fn signals(&self) -> &kernel::signal::SignalBus {
        self.kernel.signals()
    }

    pub(super) fn signal_change(&self) -> TestResult {
        self.kernel.signals().publish(Signal::BotStatusChanged {
            bot_id: BotId::new("bot_alpha")?,
            name: "alpha".into(),
            status: BotStatus::Idle,
            status_note: None,
        });
        Ok(())
    }
}

pub(super) async fn with_responses(
    scenario: impl AsyncFnOnce(Connected) -> TestResult,
) -> TestResult {
    with_clock_timeout(
        kernel::SystemClock::shared(),
        Duration::from_secs(10),
        scenario,
    )
    .await
}

pub(super) async fn with_responses_timeout(
    limit: Duration,
    scenario: impl AsyncFnOnce(Connected) -> TestResult,
) -> TestResult {
    with_clock_timeout(kernel::SystemClock::shared(), limit, scenario).await
}

pub(super) async fn with_clock(
    clock: Arc<dyn kernel::Clock>,
    scenario: impl AsyncFnOnce(Connected) -> TestResult,
) -> TestResult {
    with_clock_timeout(clock, Duration::from_secs(10), scenario).await
}

async fn with_clock_timeout(
    clock: Arc<dyn kernel::Clock>,
    limit: Duration,
    scenario: impl AsyncFnOnce(Connected) -> TestResult,
) -> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session,
        events,
    } = Loopback::with_clock(None, clock).await?;
    let admin = operator(&client, &session)?;
    let machine = session.channel.machine_id;
    let responses = Arc::new(Responses::default());
    let script = responses.clone();
    let router = GatewayServer::new(kernel.clone(), ServerConfig::default())
        .router()
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let script = script.clone();
            let machine = machine.clone();
            async move { script.respond(&machine, request, next).await }
        }));
    let run = async {
        let root = tempfile::tempdir()?;
        let config = RuntimeConfig {
            upload_memory_budget_bytes: 64,
            reconnect: sdk::ReconnectPolicy {
                initial_delay: Duration::from_millis(20),
                max_delay: Duration::from_millis(20),
                max_attempts: Some(1),
            },
            ..RuntimeConfig::default()
        };
        let vault = Arc::new(DeviceVault::default());
        let runtime =
            RoamieRuntime::open(layout(root.path())?, vault.clone(), host(), config, |_| {})
                .await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        runtime.subscribe().wait_for(|s| s.bot_revision > 0).await?;
        let result = scenario(Connected {
            layout: layout(root.path())?,
            runtime: runtime.clone(),
            vault,
            admin,
            session,
            events,
            kernel,
            responses,
        })
        .await;
        runtime.shutdown().await?;
        result
    };
    tokio::select! {
        result = axum::serve(listener, router) => {
            result?;
            Err("gateway stopped early".into())
        }
        result = tokio::time::timeout(limit, run) => result?,
    }
}
