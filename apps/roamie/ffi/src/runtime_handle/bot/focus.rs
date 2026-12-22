// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One opening owns a command handle and one independent cursor per observer.
//! The runtime retires its signal stream when the last such handle is dropped.

use crate::{
    BridgeError,
    executor::{Cursor, execute},
};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{BotThread, RuntimeResult},
};
use proto::CancelToken;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

pub(super) struct BotFocus {
    // Timelines can hold this identity without retaining the live thread.
    ended: Arc<CancelToken>,
    open: Mutex<Option<OpenThread>>,
}

struct OpenThread {
    thread: BotThread,
    observers: Vec<Weak<Cursor<BotThread>>>,
}

impl BotFocus {
    pub(super) fn new(thread: BotThread) -> Self {
        Self {
            ended: Arc::new(CancelToken::new()),
            open: Mutex::new(Some(OpenThread {
                thread,
                observers: Vec::new(),
            })),
        }
    }

    pub(super) fn identity(&self) -> &Arc<CancelToken> {
        &self.ended
    }

    fn lock(&self) -> MutexGuard<'_, Option<OpenThread>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn open_thread(&self) -> RuntimeResult<BotThread> {
        self.lock()
            .as_ref()
            .map(|open| open.thread.clone())
            .ok_or_else(|| RoamieError::StaleOperation.into())
    }

    pub(super) fn subscribe(&self) -> Option<Arc<Cursor<BotThread>>> {
        // Register under the same lock as leave so a racing observer either
        // participates in cancellation or starts closed.
        let mut state = self.lock();
        let open = state.as_mut()?;
        open.observers.retain(|observer| {
            observer
                .upgrade()
                .is_some_and(|cursor| !cursor.is_cancelled())
        });
        let cursor = Cursor::new(open.thread.clone());
        open.observers.push(Arc::downgrade(&cursor));
        Some(cursor)
    }

    pub(super) fn leave(&self) {
        let Some(open) = self.lock().take() else {
            return;
        };
        self.ended.cancel();
        for observer in open.observers.iter().filter_map(Weak::upgrade) {
            observer.cancel();
        }
    }

    pub(super) async fn run_while_open<T, F>(
        &self,
        operation: impl FnOnce(BotThread) -> F + Send + 'static,
    ) -> Result<T, BridgeError>
    where
        T: Send + 'static,
        F: Future<Output = RuntimeResult<T>> + Send,
    {
        let thread = self.open_thread()?;
        let ended = self.ended.clone();
        execute(async move {
            tokio::select! {
                biased;
                () = ended.cancelled() => Err(RoamieError::StaleOperation.into()),
                result = operation(thread) => result,
            }
        })
        .await
    }
}

impl Drop for BotFocus {
    fn drop(&mut self) {
        self.leave();
    }
}
