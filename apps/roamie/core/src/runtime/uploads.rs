// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One attempt counter and retry deadline per staged part. Bytes remain in local storage.

use super::{RuntimeError, RuntimeResult};
use crate::{
    RoamieError,
    contract::identifiers::{LocalAttachmentId, LocalMessageId},
};
use sdk::CancelToken;
use std::collections::{BTreeMap, btree_map::Entry};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UploadId {
    pub message: LocalMessageId,
    pub attachment: LocalAttachmentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadFailure {
    pub id: UploadId,
    pub error: RuntimeError,
}

struct InFlight {
    attempt: u64,
    cancel: CancelToken,
    retries: u32,
}

struct FailedUpload {
    error: RuntimeError,
    retries: u32,
    retry_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Uploads {
    running: BTreeMap<UploadId, InFlight>,
    failures: BTreeMap<UploadId, FailedUpload>,
    sequence: u64,
    pub revision: u64,
}

impl Uploads {
    pub(super) fn idle(&self) -> bool {
        self.running.is_empty() && self.next_retry().is_none()
    }

    pub(super) fn next_retry(&self) -> Option<Instant> {
        self.failures
            .values()
            .filter_map(|failure| failure.retry_at)
            .min()
    }

    pub(super) fn eligible(&self, id: &UploadId, now: Instant) -> bool {
        !self.running.contains_key(id)
            && self
                .failures
                .get(id)
                .is_none_or(|failure| failure.retry_at.is_some_and(|when| when <= now))
    }

    fn take_failure(&mut self, id: UploadId) -> Option<FailedUpload> {
        let failure = self.failures.remove(&id)?;
        self.revision = self.revision.saturating_add(1);
        Some(failure)
    }

    pub(super) fn record_failure(
        &mut self,
        id: UploadId,
        error: RuntimeError,
        retries: u32,
        policy: &sdk::ReconnectPolicy,
    ) {
        let retry_at = error
            .retry_delay(policy, retries)
            .map(|delay| Instant::now() + delay);
        self.failures.insert(
            id,
            FailedUpload {
                error,
                retries,
                retry_at,
            },
        );
        self.revision = self.revision.saturating_add(1);
    }

    pub(super) fn available_slots(&self, limit: usize) -> usize {
        limit.saturating_sub(self.running.len())
    }

    /// Preserve the order of staged parts, regardless of HTTP completion order.
    /// Stop scanning as soon as all known failures have been visited.
    pub(super) fn failures_in_order<'a>(
        &'a self,
        parts: impl Iterator<Item = UploadId> + 'a,
    ) -> impl Iterator<Item = UploadFailure> + 'a {
        parts
            .filter_map(|id| {
                Some(UploadFailure {
                    id,
                    error: self.failures.get(&id)?.error,
                })
            })
            .take(self.failures.len())
    }

    pub(super) fn start(&mut self, id: UploadId) -> RuntimeResult<(u64, CancelToken)> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(RoamieError::CounterExhausted)?;
        let retries = self
            .take_failure(id)
            .map_or(0, |failure| failure.retries.saturating_add(1));
        let cancel = CancelToken::new();
        self.running.insert(
            id,
            InFlight {
                attempt: self.sequence,
                cancel: cancel.clone(),
                retries,
            },
        );
        Ok((self.sequence, cancel))
    }

    /// A discarded ID may already have another attempt in flight.
    pub(super) fn finish(&mut self, id: UploadId, attempt: u64) -> Option<u32> {
        let Entry::Occupied(entry) = self.running.entry(id) else {
            return None;
        };
        if entry.get().attempt != attempt {
            return None;
        }
        Some(entry.remove().retries)
    }

    pub(super) fn retry(&mut self, id: UploadId) -> bool {
        self.take_failure(id).is_some()
    }

    pub(super) fn retry_all(&mut self) {
        if !self.failures.is_empty() {
            self.failures.clear();
            self.revision = self.revision.saturating_add(1);
        }
    }

    /// Transport teardown already cancels network tasks. Retain the revision
    /// until the host switches to a different session generation.
    pub(super) fn reset(&mut self) {
        self.running.clear();
        self.retry_all();
    }

    pub(super) fn discard(&mut self, message: LocalMessageId) {
        self.running.retain(|id, operation| {
            if id.message == message {
                operation.cancel.cancel();
                return false;
            }
            true
        });
        let before = self.failures.len();
        self.failures.retain(|id, _| id.message != message);
        if self.failures.len() != before {
            self.revision = self.revision.saturating_add(1);
        }
    }
}
