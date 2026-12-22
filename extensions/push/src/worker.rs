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
    WaitUntil(i64),
    Submit {
        origin: String,
        request: SendRequest,
    },
}

impl Worker {
    pub(crate) async fn deliver(&self, registration: OpaqueId, delivery: OpaqueId) {
        let lifetime = Duration::from_millis(MAX_SEND_LIFETIME_MS.unsigned_abs());
        let expires = Instant::now() + lifetime;
        let mut due_at_ms = now_ms();
        loop {
            // Wait before joining the network queue. The device may change
            // while we sleep or wait for a slot, so prepare rechecks it.
            let delay = delay_until(due_at_ms, now_ms());
            if !delay.is_zero() {
                sleep(delay.min(expires.saturating_duration_since(Instant::now()))).await;
            }
            let Ok(permit) = self.permits.acquire().await else {
                return;
            };
            let Some(attempt) = self.prepare(registration, delivery, expires).await else {
                return;
            };
            let (origin, request) = match attempt {
                Attempt::WaitUntil(deadline) => {
                    due_at_ms = deadline;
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
            let retry_at_ms = device.due_at(delivery);
            if registry.save(device).await.is_err() {
                return;
            }
            let Some(retry_at_ms) = retry_at_ms else {
                return;
            };
            due_at_ms = retry_at_ms;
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
        let delay = delay_until(due, now);
        if delay >= expires.saturating_duration_since(Instant::now()) {
            device.suppress_waiting(delivery);
            registry.save(device).await.ok()?;
            return None;
        }
        if !delay.is_zero() {
            return Some(Attempt::WaitUntil(due));
        }
        let Ok(credentials) = registry.credentials(registration).await else {
            tracing::warn!(
                source_id = %device.source,
                "failed to load push route credentials; suspending affected installation"
            );
            registry.suspend_installation(device.installation);
            return None;
        };
        let origin = device.origin.clone();
        let request = device.prepare(delivery, credentials.grant, &credentials.hint_key, now);
        registry.save(device).await.ok()?;
        request.map(|request| Attempt::Submit { origin, request })
    }
}

fn delay_until(due_at_ms: i64, now_ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(due_at_ms.saturating_sub(now_ms)).unwrap_or(0))
}
