// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A request is recorded as submitted before I/O. Only an explicit retryable
//! refusal returns to the queue. Unknown delivery never triggers a second send.

use crate::{
    contract::{Destination, RECEIPT_LIFETIME_MS},
    crypto::{InvalidHint, OpaqueId, Receipt, Secret},
    listener::Activity,
    relay::{Grant, MAX_SEND_LIFETIME_MS, Outcome, SendRequest},
};
use serde::{Deserialize, Serialize};

const RETRY_AFTER_MS: [i64; 3] = [2_000, 10_000, 45_000];

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Waiting,
    Submitted,
    Accepted,
    Uncertain,
    Rejected,
    Consumed,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Delivery {
    key: String,
    id: OpaqueId,
    receipt: OpaqueId,
    pub(crate) destination: Destination,
    created_at_ms: i64,
    pub(crate) expires_at_ms: i64,
    due_at_ms: i64,
    attempts: usize,
    phase: Phase,
}

impl Delivery {
    pub(crate) fn new(activity: &Activity, now: i64) -> Self {
        Self {
            key: activity.key.clone(),
            id: OpaqueId::random(),
            receipt: OpaqueId::random(),
            destination: activity.destination.clone(),
            created_at_ms: now,
            expires_at_ms: now.saturating_add(RECEIPT_LIFETIME_MS),
            due_at_ms: now,
            attempts: 0,
            phase: Phase::Waiting,
        }
    }

    pub(crate) fn suppresses(&self, activity: &Activity, now: i64) -> bool {
        self.key == activity.key
            || (matches!(self.destination, Destination::Bot { .. })
                && self.destination == activity.destination
                && now.saturating_sub(self.created_at_ms) < 60_000)
    }

    pub(crate) fn id(&self) -> OpaqueId {
        self.id
    }
    pub(crate) fn due_at(&self, delivery: OpaqueId) -> Option<i64> {
        (self.id == delivery && self.phase == Phase::Waiting).then_some(self.due_at_ms)
    }

    pub(crate) fn deadline(&self) -> i64 {
        self.created_at_ms.saturating_add(MAX_SEND_LIFETIME_MS)
    }

    pub(crate) fn suppress(&mut self) {
        if self.phase == Phase::Waiting {
            self.phase = Phase::Rejected;
        }
    }

    pub(crate) fn prepare(
        &mut self,
        grant: Grant,
        key: &Secret,
        valid_until: i64,
    ) -> Result<SendRequest, InvalidHint> {
        self.expires_at_ms = self.expires_at_ms.min(valid_until);
        let receipt = Receipt {
            id: self.receipt,
            expires_at_ms: self.expires_at_ms,
        };
        let hint = receipt.seal(grant.registration, key)?.encoded();
        self.phase = Phase::Submitted;
        self.attempts += 1;
        Ok(SendRequest {
            grant,
            delivery: self.id,
            hint,
            expires_at_ms: self.deadline().min(valid_until),
        })
    }

    pub(crate) fn finish(&mut self, id: OpaqueId, result: Outcome, now: i64) -> bool {
        if id != self.id || self.phase != Phase::Submitted {
            return false;
        }
        self.phase = match result {
            Outcome::Accepted => Phase::Accepted,
            Outcome::Unknown => Phase::Uncertain,
            Outcome::Retryable => {
                if let Some(delay) = RETRY_AFTER_MS.get(self.attempts.saturating_sub(1)) {
                    self.due_at_ms = now.saturating_add(*delay);
                    Phase::Waiting
                } else {
                    Phase::Rejected
                }
            }
            Outcome::InvalidAddress
            | Outcome::Denied
            | Outcome::Unavailable
            | Outcome::Rejected => Phase::Rejected,
        };
        true
    }

    pub(crate) fn consume(&mut self, receipt: OpaqueId, now: i64) -> Option<Destination> {
        if self.receipt != receipt
            || now >= self.expires_at_ms
            || !matches!(
                self.phase,
                Phase::Submitted | Phase::Accepted | Phase::Uncertain
            )
        {
            return None;
        }
        self.phase = Phase::Consumed;
        Some(self.destination.clone())
    }
}
