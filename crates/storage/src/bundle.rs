// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic [`StorageBundle`] assembling the five orthogonal `kernel` persistence traits.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use kernel::KernelDeps;
use kernel::oracle::Oracle;
use kernel::store::{BlobStore, BotStore, EventStore, SecretStore, StateStore};
use kernel::telemetry::Telemetry;

#[cfg(feature = "in-memory")]
use crate::in_memory::InMemoryStorage;
#[cfg(all(feature = "sqlite", feature = "fs"))]
use crate::sqlite::{SqliteFsConfig, SqliteFsStorage};

/// Internal backend shutdown hook (e.g. flushing telemetry and checkpointing SQLite WAL).
#[async_trait]
pub(crate) trait StorageLifecycle: Send + Sync {
    async fn shutdown(&self) -> kernel::Result<()>;
}

/// Composable handle bundling all five orthogonal persistence boundaries required by [`kernel::Kernel`].
///
/// Structured stores (`events`, `bots`, `state`, `telemetry`) and binary object storage (`blobs`)
/// are intentionally independent so hosts can freely pair backends (for example `in_memory`,
/// `sqlite + fs`, or future `postgres + s3`) without changing downstream kernel assembly.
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
    /// Optional host-managed isolated credential vault backing `secret.*` Syscalls.
    pub secrets: Option<Arc<dyn SecretStore>>,
    /// Asynchronous usage, metrics, and diagnostic trace sink.
    pub telemetry: Arc<dyn Telemetry>,
    lifecycle: Option<Arc<dyn StorageLifecycle>>,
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
            secrets: None,
            telemetry,
            lifecycle: None,
        }
    }

    /// Attaches a host-managed [`SecretStore`] to this [`StorageBundle`].
    #[must_use]
    pub fn with_secrets(mut self, secrets: Arc<dyn SecretStore>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    #[cfg(all(feature = "sqlite", feature = "fs"))]
    pub(crate) fn with_lifecycle(
        events: Arc<dyn EventStore>,
        bots: Arc<dyn BotStore>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        telemetry: Arc<dyn Telemetry>,
        lifecycle: Arc<dyn StorageLifecycle>,
    ) -> Self {
        Self {
            events,
            bots,
            state,
            blobs,
            secrets: None,
            telemetry,
            lifecycle: Some(lifecycle),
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

    /// Opens a durable local `sqlite + fs` [`StorageBundle`] backed by [`kernel::SystemClock`].
    #[cfg(all(feature = "sqlite", feature = "fs"))]
    pub async fn sqlite_fs(config: SqliteFsConfig) -> kernel::Result<Self> {
        Ok(SqliteFsStorage::open(config).await?.bundle())
    }

    /// Opens a durable local `sqlite + fs` [`StorageBundle`] sharing an explicit [`kernel::Clock`].
    #[cfg(all(feature = "sqlite", feature = "fs"))]
    pub async fn sqlite_fs_with_clock(
        config: SqliteFsConfig,
        clock: Arc<dyn kernel::Clock>,
    ) -> kernel::Result<Self> {
        Ok(SqliteFsStorage::open_with_clock(config, clock)
            .await?
            .bundle())
    }

    /// Converts this storage bundle plus inference boundary into [`KernelDeps`].
    pub fn into_kernel_deps(self, oracle: Arc<dyn Oracle>) -> KernelDeps {
        KernelDeps {
            events: self.events,
            bots: self.bots,
            state: self.state,
            blobs: self.blobs,
            secrets: self.secrets,
            oracle,
            telemetry: self.telemetry,
        }
    }

    /// Flushes buffered telemetry records prior to graceful host shutdown.
    pub async fn flush_telemetry(&self) -> kernel::Result<()> {
        self.telemetry.flush().await
    }

    /// Performs backend-appropriate graceful shutdown (flushing buffered telemetry and running
    /// any registered durability teardown such as SQLite `PRAGMA wal_checkpoint(TRUNCATE)`).
    pub async fn shutdown(&self) -> kernel::Result<()> {
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.shutdown().await
        } else {
            self.flush_telemetry().await
        }
    }
}

impl fmt::Debug for StorageBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageBundle").finish_non_exhaustive()
    }
}
