// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stall the first dialogue write, then fail all attempts for that batch.
//! The rest of the real Gateway and Bot timeline remain available.

use super::BarrierGate;
use async_trait::async_trait;
use kernel::store::{
    AppendOutcome, EventSearchFilter, EventStore, ForegroundCommit, ForegroundCommitFootprint,
    ForegroundCommitOutcome, ForegroundHead, NewEvent, PersistedChannelSummary, Timeline,
};
use kernel::{KernelError, StoreErrorKind};
use proto::event::Event;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Mutex;

pub(crate) struct StalledInbox {
    pub(crate) inner: Arc<dyn EventStore>,
    pub(crate) first_attempt: Mutex<Option<BarrierGate>>,
    pub(crate) attempts: AtomicUsize,
}

#[async_trait]
impl EventStore for StalledInbox {
    async fn append(&self, event: NewEvent) -> kernel::Result<AppendOutcome> {
        self.inner.append(event).await
    }

    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> kernel::Result<bool> {
        if idempotency_key.starts_with("embodied:dialogue:")
            && idempotency_key.ends_with(":batch_1")
        {
            let gate = self.first_attempt.lock().await.take();
            if let Some(gate) = gate {
                gate.enter_and_wait().await;
            }
            if self.attempts.fetch_add(1, Ordering::Relaxed) < 3 {
                return Err(KernelError::store(
                    StoreErrorKind::Internal,
                    "simulated inbox failure",
                ));
            }
        }
        self.inner
            .contains_idempotency_key(timeline, idempotency_key)
            .await
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.list_since(timeline, since_id, limit).await
    }

    async fn list_before(
        &self,
        timeline: Timeline<'_>,
        before_id: Option<u64>,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.list_before(timeline, before_id, limit).await
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.range(timeline, start_id, end_id, limit).await
    }

    async fn search(
        &self,
        timeline: Timeline<'_>,
        filter: &EventSearchFilter,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.search(timeline, filter).await
    }

    async fn list_channels(&self, limit: usize) -> kernel::Result<Vec<PersistedChannelSummary>> {
        self.inner.list_channels(limit).await
    }

    async fn foreground_head(&self) -> kernel::Result<ForegroundHead> {
        self.inner.foreground_head().await
    }

    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> kernel::Result<Vec<ForegroundCommit>> {
        self.inner
            .list_foreground_commits_since(since_version)
            .await
    }

    async fn commit_foreground(
        &self,
        expected_version: u64,
        turn_id: Option<u64>,
        events: Vec<NewEvent>,
        footprint: ForegroundCommitFootprint,
    ) -> kernel::Result<ForegroundCommitOutcome> {
        self.inner
            .commit_foreground(expected_version, turn_id, events, footprint)
            .await
    }
}
