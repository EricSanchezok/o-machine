// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One host budget spans outbox attempts, direct Bot transfers and retiring sessions.
//! Only the storage worker admits bodies. Their last owner can release them on any thread.

use super::{RuntimeConfig, RuntimeError, RuntimeResult};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Default)]
struct Usage {
    bodies: usize,
    bytes: usize,
}

pub(super) struct UploadBudget {
    max_bodies: usize,
    max_bytes: usize,
    usage: Mutex<Usage>,
    pub released: Notify,
}

pub(super) struct UploadPermit {
    budget: Arc<UploadBudget>,
    bytes: usize,
}

pub(super) struct UploadCapacity {
    pub slots: usize,
    pub body_bytes: usize,
}

impl UploadBudget {
    pub(super) fn new(config: &RuntimeConfig) -> Arc<Self> {
        Arc::new(Self {
            max_bodies: config.concurrent_uploads,
            max_bytes: config.upload_memory_budget_bytes,
            usage: Mutex::default(),
            released: Notify::new(),
        })
    }

    fn remaining(&self, usage: &Usage) -> UploadCapacity {
        let slots = self.max_bodies.saturating_sub(usage.bodies);
        // A host can choose a smaller budget than one permitted file. Let it run alone.
        let body_bytes = if usage.bodies == 0 {
            proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES
        } else {
            self.max_bytes
                .saturating_sub(usage.bytes)
                .min(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES)
        };
        UploadCapacity { slots, body_bytes }
    }

    pub(super) fn available(&self) -> UploadCapacity {
        let usage = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.remaining(&usage)
    }

    pub(super) fn reserve(self: &Arc<Self>, bytes: usize) -> RuntimeResult<Arc<UploadPermit>> {
        let mut usage = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let available = self.remaining(&usage);
        if available.slots == 0 || bytes > available.body_bytes {
            return Err(RuntimeError::AtCapacity);
        }
        usage.bodies += 1;
        usage.bytes += bytes;
        Ok(Arc::new(UploadPermit {
            budget: Arc::clone(self),
            bytes,
        }))
    }
}

impl Drop for UploadPermit {
    fn drop(&mut self) {
        let mut usage = self
            .budget
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        usage.bodies -= 1;
        usage.bytes -= self.bytes;
        drop(usage);
        // Aborted direct requests have no completion message to wake a waiting outbox.
        self.budget.released.notify_one();
    }
}
