// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic [`StorageBundle`] assembling the five orthogonal `kernel` persistence traits.

use std::fmt;
use std::sync::Arc;

use kernel::KernelDeps;
use kernel::oracle::Oracle;
use kernel::runtime::ContextHook;
use kernel::store::{BlobStore, BotStore, EventStore, StateStore};
use kernel::telemetry::Telemetry;

#[cfg(feature = "in-memory")]
use crate::in_memory::InMemoryStorage;

/// Composable handle bundling all five orthogonal persistence boundaries required by [`kernel::Kernel`].
///
/// Structured stores (`events`, `bots`, `state`, `telemetry`) and binary object storage (`blobs`)
/// are intentionally independent so hosts can freely pair backends (for example `in_memory`, or
/// future `sqlite + fs` and `postgres + s3`) without changing downstream kernel assembly.
#[derive(Clone)]
pub struct StorageBundle {
    /// Authoritative three-timeline append-only event tape.
    pub events: Arc<dyn EventStore>,
    /// Persistent specialist `Bot` registry.
    pub bots: Arc<dyn BotStore>,
    /// Atomic key-value store for tokens, compaction cursors, and pending channel markers.
    pub state: Arc<dyn StateStore>,
    /// Content-addressed binary asset store.
    pub blobs: Arc<dyn BlobStore>,
    /// Asynchronous usage, metrics, and diagnostic trace sink.
    pub telemetry: Arc<dyn Telemetry>,
}

impl StorageBundle {
    /// Constructs a [`StorageBundle`] from any compatible set of persistence trait objects.
    pub fn new(
        events: Arc<dyn EventStore>,
        bots: Arc<dyn BotStore>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        telemetry: Arc<dyn Telemetry>,
    ) -> Self {
        Self {
            events,
            bots,
            state,
            blobs,
            telemetry,
        }
    }

    /// Constructs a pure-RAM [`StorageBundle`] backed by [`kernel::SystemClock`].
    #[cfg(feature = "in-memory")]
    pub fn in_memory() -> Self {
        InMemoryStorage::new().bundle()
    }

    /// Constructs a pure-RAM [`StorageBundle`] sharing an explicit [`kernel::Clock`].
    #[cfg(feature = "in-memory")]
    pub fn in_memory_with_clock(clock: Arc<dyn kernel::Clock>) -> Self {
        InMemoryStorage::with_clock(clock).bundle()
    }

    /// Converts this storage bundle plus inference and hook boundaries into [`KernelDeps`].
    pub fn into_kernel_deps(
        self,
        oracle: Arc<dyn Oracle>,
        hooks: Vec<Arc<dyn ContextHook>>,
    ) -> KernelDeps {
        KernelDeps {
            events: self.events,
            bots: self.bots,
            state: self.state,
            blobs: self.blobs,
            oracle,
            telemetry: self.telemetry,
            hooks,
        }
    }

    /// Flushes buffered telemetry records prior to graceful host shutdown.
    pub async fn flush_telemetry(&self) -> kernel::Result<()> {
        self.telemetry.flush().await
    }
}

impl fmt::Debug for StorageBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageBundle").finish_non_exhaustive()
    }
}
