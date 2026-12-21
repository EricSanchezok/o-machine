// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One credential cache per account. A proven refusal allows at most one
//! reissue for this submission. Concurrent senders may share that reissue.

use super::{now_ms, response};
use om_ext_push::relay::{Outcome, Provider};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

pub(super) struct Access {
    pub value: Zeroizing<String>,
    pub refresh_at_ms: i64,
}

impl Access {
    pub(super) fn new(value: String, now: i64, seconds: i64) -> Self {
        Self {
            value: Zeroizing::new(value),
            refresh_at_ms: now.saturating_add(seconds.saturating_mul(1000)),
        }
    }
}

#[derive(Default)]
pub(super) struct AccessCache {
    token: Mutex<Option<Arc<Access>>>,
}

impl AccessCache {
    // The lock serializes credential exchanges, never delivery requests.
    pub(super) async fn send<Authorization, Submission>(
        &self,
        provider: Provider,
        authorize: impl Fn() -> Authorization,
        submit: impl Fn(Arc<Access>) -> Submission,
    ) -> Outcome
    where
        Authorization: Future<Output = Result<Access, Outcome>>,
        Submission: Future<Output = Result<(u16, Value), Outcome>>,
    {
        let mut renewed = false;
        loop {
            let access = match self.access(&authorize).await {
                Ok(value) => value,
                Err(outcome) => return outcome,
            };
            let (status, body) = match submit(access.clone()).await {
                Ok(reply) => reply,
                Err(outcome) => return outcome,
            };
            let outcome = response::classify(provider, status, &body);
            if outcome != Outcome::Unavailable || !response::can_renew(provider, status, &body) {
                return outcome;
            }
            self.invalidate(&access).await;
            if renewed {
                return outcome;
            }
            renewed = true;
        }
    }

    async fn access<Authorization: Future<Output = Result<Access, Outcome>>>(
        &self,
        authorize: impl FnOnce() -> Authorization,
    ) -> Result<Arc<Access>, Outcome> {
        let mut slot = self.token.lock().await;
        if let Some(access) = slot.as_ref().filter(|entry| entry.refresh_at_ms > now_ms()) {
            return Ok(access.clone());
        }
        let refreshed = Arc::new(authorize().await?);
        *slot = Some(refreshed.clone());
        Ok(refreshed)
    }

    async fn invalidate(&self, rejected: &Arc<Access>) {
        let mut current = self.token.lock().await;
        // Another sender may have renewed between dispatch and rejection.
        if current
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, rejected))
        {
            *current = None;
        }
    }
}
