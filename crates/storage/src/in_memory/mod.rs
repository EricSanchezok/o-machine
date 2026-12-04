// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM reference backend implementing all five orthogonal `kernel` persistence traits.
//!
//! Designed for zero-setup local runs, deterministic `ManualClock` testing, and as the reference
//! target for the backend-agnostic storage conformance suite.

mod blob;
mod bot;
mod event;
mod secret;
mod state;
mod telemetry;

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use kernel::{Clock, SystemClock};

use crate::bundle::StorageBundle;

pub use blob::InMemoryBlobStore;
pub use bot::InMemoryBotStore;
pub use event::InMemoryEventStore;
pub use secret::InMemorySecretStore;
pub use state::InMemoryStateStore;
pub use telemetry::InMemoryTelemetry;

/// Concrete handles to all five pure-RAM stores sharing a single [`Clock`].
#[derive(Clone)]
pub struct InMemoryStorage {
    /// Three-timeline append-only event tape.
    pub events: Arc<InMemoryEventStore>,
    /// Persistent specialist `Bot` registry.
    pub bots: Arc<InMemoryBotStore>,
    /// Atomic key-value state store.
    pub state: Arc<InMemoryStateStore>,
    /// SHA-256 content-addressed binary asset store.
    pub blobs: Arc<InMemoryBlobStore>,
    /// Namespace-isolated in-memory secret store backing `secret.*` Syscalls.
    pub secrets: Arc<InMemorySecretStore>,
    /// Time-ordered telemetry metrics, usage, and trace store.
    pub telemetry: Arc<InMemoryTelemetry>,
}

impl InMemoryStorage {
    /// Creates an empty [`InMemoryStorage`] backed by [`SystemClock`].
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock::new()))
    }

    /// Creates an empty [`InMemoryStorage`] sharing an explicit [`Clock`].
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            events: Arc::new(InMemoryEventStore::with_clock(Arc::clone(&clock))),
            bots: Arc::new(InMemoryBotStore::new()),
            state: Arc::new(InMemoryStateStore::new()),
            blobs: Arc::new(InMemoryBlobStore::with_clock(clock)),
            secrets: Arc::new(InMemorySecretStore::new()),
            telemetry: Arc::new(InMemoryTelemetry::new()),
        }
    }

    /// Wraps all concrete handles into a trait-erased [`StorageBundle`].
    pub fn bundle(&self) -> StorageBundle {
        StorageBundle::new(
            Arc::clone(&self.events) as Arc<dyn kernel::store::EventStore>,
            Arc::clone(&self.bots) as Arc<dyn kernel::store::BotStore>,
            Arc::clone(&self.state) as Arc<dyn kernel::store::StateStore>,
            Arc::clone(&self.blobs) as Arc<dyn kernel::store::BlobStore>,
            Arc::clone(&self.telemetry) as Arc<dyn kernel::telemetry::Telemetry>,
        )
        .with_secrets(Arc::clone(&self.secrets) as Arc<dyn kernel::store::SecretStore>)
    }
}

impl Default for InMemoryStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for InMemoryStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InMemoryStorage").finish_non_exhaustive()
    }
}

impl From<InMemoryStorage> for StorageBundle {
    fn from(storage: InMemoryStorage) -> Self {
        storage.bundle()
    }
}

impl From<&InMemoryStorage> for StorageBundle {
    fn from(storage: &InMemoryStorage) -> Self {
        storage.bundle()
    }
}

#[inline]
pub(super) fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

#[inline]
pub(super) fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}
