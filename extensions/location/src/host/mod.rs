// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ephemeral device state. Every lock protects only an in-memory transition.
mod catalog;
mod devices;
mod projection;

use crate::contract::{FIX_TIMEOUT, LocationWatchAssignment, RESOLVE, WATCH};
use async_trait::async_trait;
use devices::{Devices, RequestAttempt};
use proto::{
    CapabilityOutput, Value,
    actor::Actor,
    event::Source,
    hook::{BeforeInferOutput, HookInput, HookOutput},
    permissions::resolve_extension_control_namespace,
    signal::{Signal, SignalChannel},
    wire::ExtensionRegistration,
};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext};
use serde::Deserialize;
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout, timeout_at};

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

fn invalid() -> ExtensionHandlerError {
    ExtensionHandlerError::invalid_argument("Invalid location report")
}

fn unauthorized() -> ExtensionHandlerError {
    ExtensionHandlerError::unauthorized("No matching location request for this phone")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    device: String,
}

pub struct LocationService {
    source: Source,
    namespace: String,
    devices: Mutex<Devices>,
}

/// Clear expired observations even when no clients are active. Reads also
/// apply the deadline, independent of the housekeeping interval.
pub async fn run(client: sdk::OMachineClient, source: Source) -> std::result::Result<(), String> {
    let service = Arc::new(LocationService::new(source)?);
    let connection = sdk::ExtensionClient::connect(client, service.registration()?);
    let mut sweep = interval(Duration::from_secs(30));
    sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tokio::select! {
        () = sdk::daemon::run_extension_daemon(connection, service.clone()) => Ok(()),
        () = async move {
            sweep.tick().await;
            loop {
                sweep.tick().await;
                service.devices().expire(Instant::now());
            }
        } => Ok(()),
    }
}

impl LocationService {
    pub fn new(source: Source) -> std::result::Result<Self, String> {
        let namespace = resolve_extension_control_namespace(&source.id, None, "location")?;
        Ok(Self {
            source,
            namespace,
            devices: Mutex::default(),
        })
    }

    pub fn registration(&self) -> std::result::Result<ExtensionRegistration, String> {
        catalog::registration(&self.source, &self.namespace)
    }

    fn devices(&self) -> MutexGuard<'_, Devices> {
        self.devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl ExtensionHandler for LocationService {
    async fn on_disconnected(&self, _: bool) {
        self.devices().reset();
    }

    async fn on_signal(&self, signal: Signal, _: ExtensionSignalContext) {
        if let Signal::TokenRevoked { source_id, .. } = signal {
            self.devices().revoke(&source_id);
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, _: u64) {
        if channel == SignalChannel::Fact {
            self.devices().reset();
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> Result<Value> {
        let Some(Actor::Control { source_id }) = ctx.actor() else {
            return Err(unauthorized());
        };
        if namespace != self.namespace {
            return Err(unauthorized());
        }
        if ctx.cancel().is_cancelled() {
            return Err(ExtensionHandlerError::cancelled(
                "Location control request stopped",
            ));
        }
        match action {
            WATCH => {
                let watch = serde_json::from_value(payload).map_err(|_| invalid())?;
                let (id, receiver, wait) =
                    self.devices()
                        .watch(source_id, watch, now_ms(), Instant::now())?;
                let request = tokio::select! {
                    biased;
                    () = ctx.cancel().cancelled() => return Err(ExtensionHandlerError::cancelled("Location watch stopped")),
                    response = timeout(wait, receiver) => match response {
                        Ok(Ok(request)) => Some(request),
                        Err(_) => {
                            self.devices().begin_rollover(&id, Instant::now());
                            None
                        }
                        Ok(Err(_)) => return Err(ExtensionHandlerError::cancelled("Location watch replaced")),
                    }
                };
                serde_json::to_value(LocationWatchAssignment { request }).map_err(|_| invalid())
            }
            RESOLVE => {
                let result = serde_json::from_value(payload).map_err(|_| invalid())?;
                self.devices()
                    .resolve(source_id, &result, now_ms(), Instant::now())?;
                Ok(serde_json::json!({}))
            }
            _ => Err(ExtensionHandlerError::not_found("Unknown location action")),
        }
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        _: ExtensionCallContext,
    ) -> Result<HookOutput> {
        let (catalog::HOOK, HookInput::BeforeInfer(payload)) = (hook_id, input) else {
            return Err(ExtensionHandlerError::not_found("Unknown location hook"));
        };
        let mut devices = self.devices();
        let now = Instant::now();
        devices.expire(now);
        let inject_texts = if matches!(payload.actor, Actor::Foreground) {
            projection::snapshot(&devices, now, payload.remaining_bytes)
        } else {
            Vec::new()
        };
        Ok(HookOutput::BeforeInfer(BeforeInferOutput { inject_texts }))
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> Result<CapabilityOutput> {
        if (group, name) != (catalog::GROUP, catalog::TOOL)
            || !matches!(ctx.actor(), Some(Actor::Foreground))
        {
            return Err(unauthorized());
        }
        let Ok(Target { device }) = serde_json::from_value(args) else {
            return Ok(CapabilityOutput::error_text(
                "invalid_device",
                "Supply exactly one listed device ID from <device_locations>.",
            ));
        };
        if ctx.cancel().is_cancelled() {
            return Err(ExtensionHandlerError::cancelled("Location request stopped"));
        }
        let deadline = Instant::now() + FIX_TIMEOUT;
        let mut allow_grace = true;
        let receiver = loop {
            let attempt = self
                .devices()
                .try_request(&device, Instant::now(), allow_grace)?;
            match attempt {
                RequestAttempt::Assigned(receiver) => break receiver,
                RequestAttempt::Failed(error) => return Ok(error),
                RequestAttempt::WaitForWatch { mut changes, until } => {
                    let wait_until = until.min(deadline);
                    tokio::select! {
                        biased;
                        () = ctx.cancel().cancelled() => {
                            return Err(ExtensionHandlerError::cancelled("Location request stopped"));
                        }
                        () = sleep_until(wait_until) => {
                            allow_grace = false;
                        }
                        changed = changes.changed() => {
                            if changed.is_err() {
                                allow_grace = false;
                            }
                        }
                    }
                }
            }
        };
        tokio::select! {
            biased;
            () = ctx.cancel().cancelled() => Err(ExtensionHandlerError::cancelled("Location request stopped")),
            response = timeout_at(deadline, receiver) => Ok(match response {
                Ok(Ok(outcome)) => projection::tool_result(&device, outcome),
                Ok(Err(_)) => CapabilityOutput::error_text(
                    "device_unavailable",
                    "The phone disconnected before completing the location request. Ask the user to reopen Roamie or provide a place.",
                ),
                Err(_) => CapabilityOutput::error_text(
                    "location_expired",
                    "No current fix arrived within 20 seconds. Ask the user for a place or use a dated observation if suitable.",
                ),
            })
        }
    }
}
