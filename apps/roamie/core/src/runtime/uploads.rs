// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One attempt counter and retry deadline per staged part. Bytes remain in local storage.

use super::{RuntimeError, RuntimeResult, upload_budget::UploadPermit};
use crate::{
    RoamieError,
    contract::identifiers::{LocalAttachmentId, LocalMessageId},
};
use sdk::CancelToken;
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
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

/// Stream progress can restart on endpoint failover. A full body still awaits the server receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadProgress {
    pub id: UploadId,
    pub attempt: u64,
    pub bytes_streamed: u64,
    pub total_bytes: u64,
}

#[derive(Clone)]
pub(super) struct InFlight {
    pub attempt: u64,
    pub cancel: CancelToken,
    retries: u32,
    total_bytes: usize,
    bytes_streamed: Arc<AtomicU64>,
    pub permit: Arc<UploadPermit>,
}

impl InFlight {
    /// Coalesce SDK callbacks into at most 32 progress intervals per HTTP body.
    pub(super) fn report(&self, bytes: u64, wake: &tokio::sync::Notify) {
        let previous = self.bytes_streamed.swap(bytes, Ordering::Relaxed);
        let total = self.total_bytes as u64;
        let interval = total.div_ceil(32).max(1);
        if previous / interval != bytes / interval || bytes == total || bytes < previous {
            wake.notify_one();
        }
    }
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
    deferred: Option<UploadId>,
    pub revision: u64,
}

impl Uploads {
    pub(super) fn idle(&self) -> bool {
        self.running.is_empty() && self.next_retry().is_none()
    }

    fn next_retry(&self) -> Option<Instant> {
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

    /// Preserve the first deferred part's place. Earlier retries may still fit.
    /// Do not keep rereading the same SQLite row on unrelated worker wakeups.
    pub(super) fn before_deferred(&self, id: &UploadId) -> bool {
        self.deferred.as_ref() != Some(id)
    }

    pub(super) fn retry_deadline(&self, parts: impl Iterator<Item = UploadId>) -> Option<Instant> {
        if self.deferred.is_none() || self.failures.is_empty() {
            return self.next_retry();
        }
        parts
            .take_while(|id| self.before_deferred(id))
            .filter_map(|id| self.failures.get(&id)?.retry_at)
            .min()
    }

    pub(super) fn defer_until_release(&mut self, id: UploadId) {
        self.deferred = Some(id);
    }

    pub(super) fn capacity_released(&mut self) {
        self.deferred = None;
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

    pub(super) fn progress(&self) -> Vec<UploadProgress> {
        self.running
            .iter()
            .map(|(id, operation)| UploadProgress {
                id: *id,
                attempt: operation.attempt,
                bytes_streamed: operation.bytes_streamed.load(Ordering::Relaxed),
                total_bytes: operation.total_bytes as u64,
            })
            .collect()
    }

    pub(super) fn start(
        &mut self,
        id: UploadId,
        total_bytes: usize,
        permit: Arc<UploadPermit>,
    ) -> RuntimeResult<InFlight> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(RoamieError::CounterExhausted)?;
        let retries = self
            .take_failure(id)
            .map_or(0, |failure| failure.retries.saturating_add(1));
        let operation = InFlight {
            attempt: self.sequence,
            cancel: CancelToken::new(),
            retries,
            total_bytes,
            permit,
            bytes_streamed: Arc::default(),
        };
        self.running.insert(id, operation.clone());
        Ok(operation)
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
        self.deferred = None;
        self.running.clear();
        self.retry_all();
    }

    pub(super) fn discard(&mut self, message: LocalMessageId) {
        // The discarded message may contain the waiting part or free a running slot.
        self.deferred = None;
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
