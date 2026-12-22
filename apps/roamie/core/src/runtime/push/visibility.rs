// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Refresh one short foreground lease while this exact session is usable.
//! Transitions are serialized, and a missed release expires at the broker.

use super::{
    Broker, Coordination, Installation, RoamieRuntime, RuntimeError, RuntimeResult, now_ms,
};
use crate::{
    contract::{lifecycle::ApplicationState, machine::SessionId},
    runtime::{RuntimeStatus, worker::Command},
    storage::Pairing,
};
use om_ext_push::contract::{Presence, Proof, Registration, RegistrationState};
use sdk::OMachineClient;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

const HEARTBEAT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const RENEW_BEFORE_MS: i64 = 86_400_000;

#[derive(Default)]
pub(in crate::runtime) struct Visibility {
    current: Option<Lease>,
    sequence: u64,
}

struct Lease {
    session: SessionId,
    pairing: Pairing,
    renew_after: Option<i64>,
    client: Arc<OMachineClient>,
    broker: Broker,
    proof: Proof,
}

fn visible_session(status: &RuntimeStatus) -> Option<SessionId> {
    let environment = status.environment?;
    if environment.application != ApplicationState::Foreground
        || !environment.device.notifications_permitted
        || !environment.planes.control
        || environment.require_delivery_connection().is_err()
    {
        return None;
    }
    Some(status.version.as_ref()?.session_id.clone())
}

pub(in crate::runtime) fn observe_visibility(runtime: &RoamieRuntime) {
    // Do not own a command sender while idle. Dropping the final runtime handle
    // must still shut down both the worker and this task.
    tokio::spawn(observe(
        runtime.commands.downgrade(),
        runtime.status.clone(),
        runtime.notifications.clone(),
    ));
}

async fn observe(
    worker: mpsc::WeakSender<Command>,
    mut status: watch::Receiver<RuntimeStatus>,
    notifications: Arc<Coordination>,
) {
    loop {
        let visible = visible_session(&status.borrow_and_update());
        let enrolled = if let Some(commands) = worker.upgrade() {
            let runtime = RoamieRuntime {
                commands,
                status: status.clone(),
                notifications: notifications.clone(),
            };
            runtime.synchronize_visibility().await
        } else {
            break;
        };
        tokio::select! {
            result = status.wait_for(|state| visible_session(state) != visible) => {
                if result.is_err() { break; }
            }
            () = notifications.refresh.notified() => {}
            () = tokio::time::sleep(HEARTBEAT), if enrolled => {}
        }
    }
    notifications.visibility.lock().await.release().await;
}

impl Visibility {
    async fn release(&mut self) {
        if let Some(lease) = self.current.take() {
            let _ = timeout(REQUEST_TIMEOUT, lease.report(false, &mut self.sequence)).await;
        }
    }

    /// Record the foreground report before returning from confirmation, even
    /// if Home or a machine switch occurs before the observer's next poll.
    async fn synchronize(&mut self, runtime: &RoamieRuntime) {
        let next = match visible_session(&runtime.status()) {
            Some(id) => runtime.visible_lease(id).await.ok().flatten(),
            None => None,
        };
        let Some(lease) = next else {
            self.release().await;
            return;
        };
        if self
            .current
            .as_ref()
            .is_some_and(|previous| previous.proof.registration != lease.proof.registration)
        {
            self.release().await;
        }
        let current = self.current.insert(lease);
        let pulse = current.heartbeat(runtime, &mut self.sequence);
        match timeout(REQUEST_TIMEOUT, pulse).await {
            Ok(Ok(false)) => {
                self.current = None;
            }
            Ok(Err(error)) if error.ends_authentication() => {
                let pairing = current.pairing.clone();
                self.current = None;
                let _ = runtime
                    .call(move |worker| worker.record_pairing_denial(&pairing, error))
                    .await;
            }
            Ok(Ok(true) | Err(_)) | Err(_) => {}
        }
    }
}

impl RoamieRuntime {
    /// Serialize only the presence sequence. Enrollment, removal and opt-out
    /// do not wait on a slow foreground or background report.
    pub(super) async fn synchronize_visibility(&self) -> bool {
        let mut visibility = self.notifications.visibility.lock().await;
        visibility.synchronize(self).await;
        visibility.current.is_some()
    }

    async fn visible_lease(&self, id: SessionId) -> RuntimeResult<Option<Lease>> {
        self.call(move |worker| {
            worker.with_session(&id, |session, resources| {
                let Some(device) = Installation::read(resources, &session.pairing)? else {
                    return Ok(None);
                };
                let Some(route) = device
                    .active
                    .as_ref()
                    .filter(|route| route.registered_until.is_some())
                else {
                    return Ok(None);
                };
                let transport = session
                    .transport
                    .as_ref()
                    .ok_or(RuntimeError::Interrupted)?;
                let lease = Lease {
                    session: id.clone(),
                    pairing: session.pairing.clone(),
                    renew_after: route.renew_after,
                    client: transport.client.clone(),
                    broker: device.broker.clone(),
                    proof: device.proof(route),
                };
                Ok(Some(lease))
            })
        })
        .await
    }
}

impl Lease {
    async fn report(&self, foreground: bool, sequence: &mut u64) -> RuntimeResult<Registration> {
        let broker = self.broker.connect(&self.client).await?;
        // Recover from a device clock rollback or a restart with a lower sequence.
        for _ in 0..2 {
            *sequence = sequence.saturating_add(1).max(now_ms()?.unsigned_abs());
            let submitted = *sequence;
            let result = broker
                .presence(&Presence {
                    proof: self.proof.clone(),
                    foreground,
                    sequence: submitted,
                })
                .await?;
            if result.id != self.proof.registration {
                return Err(RuntimeError::Protocol);
            }
            *sequence = submitted.max(result.sequence);
            if result.sequence == submitted || result.state != RegistrationState::Active {
                return Ok(result);
            }
        }
        Err(RuntimeError::Refused)
    }

    /// A terminal response clears eligibility until an explicit enrollment.
    /// Transient errors leave the current lease eligible for the next heartbeat.
    async fn heartbeat(&self, runtime: &RoamieRuntime, sequence: &mut u64) -> RuntimeResult<bool> {
        let response = self.report(true, sequence).await?;
        let now = now_ms()?;
        if response.state == RegistrationState::Active
            && (response.expires_at_ms > now.saturating_add(RENEW_BEFORE_MS)
                || self.renew_after.is_some_and(|next| next > now))
        {
            return Ok(true);
        }

        // Only a mutation needs the enrollment lock. Never commit the snapshot
        // from before the request over a new address, preferences or opt-out.
        // notify_waiters observes this future from creation, including the
        // local snapshot read before select! first polls it.
        let interrupted = runtime.notifications.interrupt_renewal.notified();
        let Ok(_change) = runtime.notifications.changes.try_lock() else {
            return Ok(true);
        };
        let id = self.session.clone();
        if visible_session(&runtime.status()).as_ref() != Some(&id) {
            return Ok(true);
        }
        let (pairing, device) = runtime
            .call(move |worker| {
                worker.with_session(&id, |session, resources| {
                    Ok((
                        session.pairing.clone(),
                        Installation::read(resources, &session.pairing)?,
                    ))
                })
            })
            .await?;
        let Some(mut device) = device else {
            return Ok(false);
        };
        let Some(route) = device.active.as_ref().filter(|route| {
            route.grant.registration == self.proof.registration && route.registered_until.is_some()
        }) else {
            return Ok(false);
        };

        let expires = match response.state {
            RegistrationState::InvalidAddress | RegistrationState::Removed => None,
            _ if route.confirmed_until.is_some_and(|expiry| expiry > now) => {
                tokio::select! {
                    biased;
                    () = interrupted => return Ok(true),
                    result = device.register(&self.client, &pairing, route, true) => Some(result?),
                }
            }
            _ => None,
        };
        let active = device.active.as_mut().ok_or(RuntimeError::Refused)?;
        active.registered_until = expires;
        active.renew_after = expires.map(|_| now.saturating_add(RENEW_BEFORE_MS / 2));
        runtime.save_push(&pairing, &device).await?;
        Ok(expires.is_some())
    }
}
