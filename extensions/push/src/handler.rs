// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use async_trait::async_trait;
use proto::{
    ExtensionConfigSnapshot, SourceId, Value,
    actor::Actor,
    event::Source,
    permissions::resolve_extension_control_namespace,
    signal::{Signal, SignalChannel},
    wire::ExtensionRegistration,
};
use sdk::{
    ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext,
    OMachineClient,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{sync::Arc, time::Instant};
use tokio::sync::{Mutex, Semaphore};

use crate::{
    catalog,
    config::relay_origin,
    contract::{self, Presence, Proof, Register, RegistrationState, Resolve, Status, Update},
    listener::Activity,
    provider::relay::Transport,
    registry::{Registry, unauthorized},
    relay::{Outcome, VERIFY_PATH},
    state::Device,
    worker::{Worker, now_ms},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    config_revision: Option<u64>,
}

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

pub struct PushService {
    source: Source,
    namespace: String,
    worker: Worker,
    interactive_permits: Arc<Semaphore>,
}

impl PushService {
    pub async fn open(source: Source, client: OMachineClient) -> Result<Self> {
        let namespace = resolve_extension_control_namespace(&source.id, None, "push")
            .map_err(ExtensionHandlerError::invalid_argument)?;
        let worker = Worker {
            registry: Arc::new(Mutex::new(Registry::load(client, now_ms()).await?)),
            relay: Transport::new().map_err(|_| {
                ExtensionHandlerError::internal("Cannot configure the relay transport")
            })?,
            permits: Arc::new(Semaphore::new(6)),
        };
        Ok(Self {
            source,
            namespace,
            worker,
            interactive_permits: Arc::new(Semaphore::new(6)),
        })
    }

    pub fn registration(&self) -> ExtensionRegistration {
        catalog::registration(&self.source, &self.namespace)
    }

    async fn status(&self, source: &SourceId, config: &ExtensionConfigSnapshot) -> Status {
        let registry = self.worker.registry.lock().await;
        let mut status = Status {
            relay_origin: relay_origin(config),
            revision: config.revision,
            active: 0,
            paused: 0,
        };
        let now = now_ms();
        for device in registry.all().filter(|device| device.source == *source) {
            if device.state(now) == RegistrationState::Active
                && Some(&device.origin) == status.relay_origin.as_ref()
            {
                status.active += 1;
            } else {
                status.paused += 1;
            }
        }
        status
    }

    async fn register(
        &self,
        source: &SourceId,
        request: Register,
        ctx: &ExtensionCallContext,
    ) -> Result<Value> {
        if relay_origin(&ctx.config()).as_ref() != Some(&request.relay_origin) {
            return Err(ExtensionHandlerError::new(
                "relay_changed",
                "Check the current relay before registering",
            ));
        }
        let generation = tokio::select! {
            biased;
            () = ctx.cancel().cancelled() => return Err(cancelled()),
            registry = self.worker.registry.lock() => registry.generation_for(source),
        };
        let permit = tokio::select! {
            biased;
            () = ctx.cancel().cancelled() => return Err(cancelled()),
            permit = self.interactive_permits.acquire() => permit.map_err(|_| unauthorized())?,
        };
        let verified = tokio::select! {
            biased;
            () = ctx.cancel().cancelled() => return Err(cancelled()),
            res = self
                .worker
                .relay
                .post(&request.relay_origin, VERIFY_PATH, &request.grant) => res,
        };
        drop(permit);
        let Some(expiry) = verified
            .expires_at_ms
            .filter(|_| verified.outcome == Outcome::Accepted)
        else {
            return Err(ExtensionHandlerError::new(
                "relay_unverified",
                "This route has not been verified",
            ));
        };
        let now = now_ms();
        let device =
            Device::enroll(source.clone(), &request, expiry, now).ok_or_else(invalid_request)?;
        let mut registry = tokio::select! {
            biased;
            () = ctx.cancel().cancelled() => return Err(cancelled()),
            registry = self.worker.registry.lock() => registry,
        };
        if ctx.cancel().is_cancelled() {
            return Err(cancelled());
        }
        if generation != registry.generation_for(source)
            || relay_origin(&ctx.config()).as_ref() != Some(&request.relay_origin)
        {
            return Err(unauthorized());
        }
        let device = registry.install(device, &request, now).await?;
        encode(device.summary(now))
    }

    async fn change(
        &self,
        source: &SourceId,
        origin: Option<&str>,
        action: &str,
        payload: Value,
    ) -> Result<Value> {
        let mut registry = self.worker.registry.lock().await;
        let now = now_ms();
        let lookup = |proof: &Proof| -> Result<Device> {
            let device = registry.owned(source, proof)?;
            if action != contract::REMOVE && Some(device.origin.as_str()) != origin {
                return Err(unauthorized());
            }
            Ok(device)
        };
        match action {
            contract::REMOVE => {
                let device = lookup(&decode(payload)?)?;
                registry.remove(&device).await?;
                let mut summary = device.summary(now);
                summary.state = RegistrationState::Removed;
                encode(summary)
            }
            contract::PRESENCE => {
                let request: Presence = decode(payload)?;
                let mut device = lookup(&request.proof)?;
                // A late heartbeat must not recreate a removed device if the
                // store committed the deletion but lost its acknowledgement.
                if device.state(now) != RegistrationState::Active {
                    return encode(device.summary(now));
                }
                device.set_presence(request.sequence, request.foreground, now);
                let summary = device.summary(now);
                registry.save(device).await?;
                encode(summary)
            }
            contract::UPDATE => {
                let request: Update = decode(payload)?;
                let mut device = lookup(&request.proof)?;
                if device.state(now) != RegistrationState::Active {
                    return Err(unauthorized());
                }
                if !device.update(request.preferences) {
                    return Err(invalid_request());
                }
                let summary = device.summary(now);
                registry.save(device).await?;
                encode(summary)
            }
            contract::RESOLVE => {
                let request: Resolve = decode(payload)?;
                let mut device = lookup(&request.proof)?;
                let destination = device
                    .consume(request.receipt, now)
                    .ok_or_else(unauthorized)?;
                registry.save(device).await?;
                encode(destination)
            }
            _ => Err(ExtensionHandlerError::not_found("Unknown Push operation")),
        }
    }

    async fn probe(&self, origin: Option<&str>, ctx: &ExtensionCallContext) -> Result<Value> {
        let started = Instant::now();
        let ok = if let Some(origin) = origin {
            let _permit = tokio::select! {
                biased;
                () = ctx.cancel().cancelled() => return Err(cancelled()),
                permit = self.interactive_permits.acquire() => {
                    permit.map_err(|_| ExtensionHandlerError::unavailable("Push probe unavailable"))?
                }
            };
            tokio::select! {
                biased;
                () = ctx.cancel().cancelled() => return Err(cancelled()),
                ok = self.worker.relay.healthy(origin) => ok,
            }
        } else {
            if ctx.cancel().is_cancelled() {
                return Err(cancelled());
            }
            false
        };
        Ok(json!({
            "ok": ok,
            "latency_ms": started.elapsed().as_millis(),
            "message": if ok {
                "Roamie relay v1 responded"
            } else {
                "Configure a reachable Roamie relay v1 origin"
            }
        }))
    }
}

#[async_trait]
impl ExtensionHandler for PushService {
    async fn on_registered(&self, _epoch: u64, reconnected: bool) {
        if reconnected {
            self.worker.registry.lock().await.suspend(None);
        }
    }

    async fn on_config_changed(&self, config: Arc<ExtensionConfigSnapshot>) {
        let origin = relay_origin(&config);
        self.worker
            .registry
            .lock()
            .await
            .suspend_outside(origin.as_deref());
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, _skipped: u64) {
        if channel == SignalChannel::Fact {
            self.worker.registry.lock().await.suspend(None);
        }
    }

    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        if let Signal::TokenRevoked { source_id, .. } = &signal {
            // The actor carries a source, not the authenticating token ID. A live
            // sibling token therefore never implicitly reauthorizes another phone.
            self.worker.registry.lock().await.suspend(Some(source_id));
            return;
        }
        let now = now_ms();
        let Some(activity) = Activity::from_signal(&signal, now) else {
            return;
        };
        let Some(origin) = relay_origin(&ctx.config()) else {
            return;
        };
        let mut registry = self.worker.registry.lock().await;
        let targets: Vec<_> = registry
            .all()
            .filter(|d| d.origin == origin)
            .cloned()
            .collect();
        for mut device in targets {
            let Some(id) = device.enqueue(&activity, now) else {
                continue;
            };
            let registration = device.registration;
            let source_id = device.source.clone();
            if let Err(err) = registry.save(device).await {
                tracing::warn!(
                    source_id = %source_id,
                    error = %err.message,
                    "failed to persist queued push delivery; continuing fanout"
                );
                continue;
            }
            let cancel = ctx.cancel().clone();
            let worker = self.worker.clone();
            tokio::spawn(async move {
                cancel
                    .run_until_cancelled(worker.deliver(registration, id))
                    .await;
            });
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> Result<Value> {
        if ctx.cancel().is_cancelled() {
            return Err(cancelled());
        }
        if namespace != self.namespace {
            return Err(unauthorized());
        }
        let Some(Actor::Control { source_id }) = ctx.actor() else {
            return Err(unauthorized());
        };
        let config = ctx.config();
        let origin = relay_origin(&config);
        let result = match action {
            contract::STATUS => {
                if payload != json!({}) {
                    return Err(invalid_request());
                }
                let status = tokio::select! {
                    biased;
                    () = ctx.cancel().cancelled() => return Err(cancelled()),
                    status = self.status(source_id, &config) => status,
                };
                encode(status)
            }
            contract::TEST_CONFIG => {
                let probe: Probe = decode(payload)?;
                if probe
                    .config_revision
                    .is_some_and(|revision| revision != config.revision)
                {
                    return Err(ExtensionHandlerError::unavailable(
                        "Waiting for the new relay configuration",
                    ));
                }
                self.probe(origin.as_deref(), &ctx).await
            }
            contract::REGISTER => self.register(source_id, decode(payload)?, &ctx).await,
            _ => {
                self.change(source_id, origin.as_deref(), action, payload)
                    .await
            }
        }?;
        if matches!(
            action,
            contract::REGISTER | contract::UPDATE | contract::REMOVE
        ) {
            let _ = tokio::select! {
                biased;
                () = ctx.cancel().cancelled() => Ok(()),
                res = ctx.emit_signal(format!("{}.changed", self.namespace), json!({})) => {
                    res.map(|_| ())
                }
            };
        }
        Ok(result)
    }
}

fn cancelled() -> ExtensionHandlerError {
    ExtensionHandlerError::cancelled("Push request cancelled")
}

fn invalid_request() -> ExtensionHandlerError {
    ExtensionHandlerError::invalid_argument("Invalid push request")
}
fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| invalid_request())
}
fn encode(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|_| ExtensionHandlerError::internal("Cannot encode push result"))
}
