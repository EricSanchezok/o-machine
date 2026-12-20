// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded network concurrency. An individual task owns exactly one business
//! event for one registration until it succeeds or exhausts safe retry options.

use crate::{
    crypto::OpaqueId,
    provider::relay::Transport,
    registry::Registry,
    relay::{SEND_PATH, SendRequest},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore};

pub(crate) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

#[derive(Clone)]
pub(crate) struct Worker {
    pub(crate) registry: Arc<Mutex<Registry>>,
    pub(crate) relay: Transport,
    pub(crate) permits: Arc<Semaphore>,
}

impl Worker {
    pub(crate) async fn deliver(&self, registration: OpaqueId, delivery: OpaqueId) {
        loop {
            let Ok(permit) = self.permits.acquire().await else {
                return;
            };
            let Some((origin, request)) = self.prepare(registration, delivery).await else {
                return;
            };
            let result = self.relay.post(&origin, SEND_PATH, &request).await;
            drop(permit);
            let retry_at = {
                let mut registry = self.registry.lock().await;
                let Some(mut device) = registry.find(registration).cloned() else {
                    return;
                };
                if !device.finish(registration, delivery, result.outcome, now_ms()) {
                    return;
                }
                let retry_at = device.due_at(delivery);
                if registry.save(device).await.is_err() {
                    return;
                }
                retry_at
            };
            let Some(deadline) = retry_at else { return };
            let delay = u64::try_from(deadline.saturating_sub(now_ms())).unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }

    async fn prepare(
        &self,
        registration: OpaqueId,
        delivery: OpaqueId,
    ) -> Option<(String, SendRequest)> {
        let mut registry = self.registry.lock().await;
        let mut device = registry.find(registration)?.clone();
        device.due_at(delivery)?;
        let Ok(credentials) = registry.credentials(registration).await else {
            registry.suspend(Some(&device.source));
            return None;
        };
        let origin = device.origin.clone();
        let request = device.prepare(delivery, credentials.grant, &credentials.hint_key, now_ms());
        registry.save(device).await.ok()?;
        request.map(|request| (origin, request))
    }
}
