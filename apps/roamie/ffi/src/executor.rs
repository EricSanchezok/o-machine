// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native executors can move a future between polls. Drive mobile work on a
//! process pool and abort outstanding calls when `UniFFI` releases the future.

use crate::BridgeError;
use o_machine_roamie_core::{
    RoamieError,
    runtime::{RuntimeError, RuntimeResult},
};
use std::sync::{Arc, OnceLock};
use tokio::{
    runtime::{Builder, Runtime},
    sync::Mutex,
};
use tokio_util::task::AbortOnDropHandle;

pub(crate) fn executor() -> RuntimeResult<&'static Runtime> {
    static POOL: OnceLock<RuntimeResult<Runtime>> = OnceLock::new();
    POOL.get_or_init(|| {
        Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_name("roamie-native")
            .build()
            .map_err(|_| RuntimeError::RuntimeUnavailable)
    })
    .as_ref()
    .map_err(|error| *error)
}

pub(crate) async fn execute<T: Send + 'static>(
    task: impl Future<Output = RuntimeResult<T>> + Send + 'static,
) -> Result<T, BridgeError> {
    let result = AbortOnDropHandle::new(executor()?.spawn(task))
        .await
        .map_err(|_| RuntimeError::RuntimeUnavailable)?;
    Ok(result?)
}

/// A native screen owns one mutable cursor. A second waiter cannot silently
/// consume the next update. Cancellation never waits behind a pending read.
pub(crate) struct Cursor<T> {
    value: Mutex<Option<T>>,
    cancelled: proto::CancelToken,
}

impl<T> Cursor<T> {
    pub(crate) fn new(value: T) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(Some(value)),
            cancelled: proto::CancelToken::new(),
        })
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.is_cancelled()
    }

    pub(crate) fn cancel(self: &Arc<Self>)
    where
        T: Send + 'static,
    {
        if self.cancelled.is_cancelled() {
            return;
        }
        self.cancelled.cancel();
        if let Ok(mut value) = self.value.try_lock() {
            value.take();
        } else if let Ok(pool) = executor() {
            // The active native future can be dropped without ever polling again.
            let cursor = self.clone();
            pool.spawn(async move {
                cursor.value.lock().await.take();
            });
        }
    }

    pub(crate) async fn read<R>(
        &self,
        operation: impl AsyncFnOnce(&mut T) -> RuntimeResult<R>,
    ) -> RuntimeResult<R> {
        // The previous waiter may still hold the lock after its host cancelled the cursor.
        if self.cancelled.is_cancelled() {
            return Err(RoamieError::OperationCancelled.into());
        }
        let mut slot = self
            .value
            .try_lock()
            .map_err(|_| RuntimeError::AtCapacity)?;
        let value = slot.as_mut().ok_or(RoamieError::OperationCancelled)?;
        let result = self.cancelled.run_until_cancelled(operation(value)).await;
        if self.cancelled.is_cancelled() {
            slot.take();
            return Err(RoamieError::OperationCancelled.into());
        }
        result.ok_or(RoamieError::OperationCancelled)?
    }
}
