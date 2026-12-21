// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded network concurrency. An individual task owns exactly one business
//! event for one registration until it succeeds or exhausts safe retry options.

use crate::{
    crypto::OpaqueId,
    provider::relay::Transport,
    registry::Registry,
    relay::{MAX_SEND_LIFETIME_MS, SEND_PATH, SendRequest},
};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, Semaphore},
    time::{Instant, sleep},
};

pub(crate) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

#[derive(Clone)]
pub(crate) struct Worker {
    pub(crate) registry: Arc<Mutex<Registry>>,
    pub(crate) relay: Transport,
    pub(crate) permits: Arc<Semaphore>,
}

enum Attempt {
    Wait(Duration),
    Submit {
        origin: String,
        request: SendRequest,
    },
}

impl Worker {
    pub(crate) async fn deliver(&self, registration: OpaqueId, delivery: OpaqueId) {
        let lifetime = Duration::from_millis(MAX_SEND_LIFETIME_MS.unsigned_abs());
        let expires = Instant::now() + lifetime;
        loop {
            let Ok(permit) = self.permits.acquire().await else {
                return;
            };
            let Some(attempt) = self.prepare(registration, delivery, expires).await else {
                return;
            };
            let (origin, request) = match attempt {
                Attempt::Wait(delay) => {
                    drop(permit);
                    sleep(delay).await;
                    continue;
                }
                Attempt::Submit { origin, request } => (origin, request),
            };
            let result = self.relay.post(&origin, SEND_PATH, &request).await;
            drop(permit);
            let mut registry = self.registry.lock().await;
            let Some(mut device) = registry.find(registration).cloned() else {
                return;
            };
            if !device.finish(registration, delivery, result.outcome, now_ms()) {
                return;
            }
            let retry = device.due_at(delivery).is_some();
            if registry.save(device).await.is_err() || !retry {
                return;
            }
        }
    }

    async fn prepare(
        &self,
        registration: OpaqueId,
        delivery: OpaqueId,
        expires: Instant,
    ) -> Option<Attempt> {
        let mut registry = self.registry.lock().await;
        let mut device = registry.find(registration)?.clone();
        let due = device.due_at(delivery)?;
        // Timers are monotonic, relay deadlines are UTC. A timer can wake
        // before the stored deadline after clock correction. Recheck on each
        // wake without retaining a network permit or extending the lifetime.
        let now = now_ms();
        let delay = Duration::from_millis(u64::try_from(due.saturating_sub(now)).unwrap_or(0));
        if delay >= expires.saturating_duration_since(Instant::now()) {
            device.suppress_waiting(delivery);
            registry.save(device).await.ok()?;
            return None;
        }
        if !delay.is_zero() {
            return Some(Attempt::Wait(delay));
        }
        let Ok(credentials) = registry.credentials(registration).await else {
            registry.suspend(Some(&device.source));
            return None;
        };
        let origin = device.origin.clone();
        let request = device.prepare(delivery, credentials.grant, &credentials.hint_key, now);
        registry.save(device).await.ok()?;
        request.map(|request| Attempt::Submit { origin, request })
    }
}
