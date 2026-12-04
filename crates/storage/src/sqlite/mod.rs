// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Feature-gated SQLite (WAL, SWMR) persistence backend implementing O-Machine's structured
//! storage traits (`EventStore`, `BotStore`, `StateStore`, `Telemetry`), plus `SqliteFsStorage`
//! combining SQLite metadata with [`crate::fs::FsBlobCas`] when the `fs` feature is enabled.

#[cfg(feature = "fs")]
pub mod blob;
pub mod bot;
pub mod codec;
pub mod db;
pub mod event;
pub mod migrations;
pub mod state;
pub mod telemetry;

#[cfg(feature = "fs")]
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(feature = "fs")]
use async_trait::async_trait;
#[cfg(feature = "fs")]
use kernel::store::BlobStore;
use kernel::telemetry::Telemetry;
use kernel::{Clock, Result, SystemClock};

#[cfg(feature = "fs")]
pub use blob::SqliteFsBlobStore;
pub use bot::SqliteBotStore;
pub use db::{DEFAULT_READ_POOL_SIZE, SqliteConfig, SqliteDb, SqliteSyncMode};
pub use event::SqliteEventStore;
pub use migrations::migrations;
pub use state::SqliteStateStore;
pub use telemetry::SqliteTelemetry;

#[cfg(feature = "fs")]
use crate::bundle::{StorageBundle, StorageLifecycle};
#[cfg(feature = "fs")]
use crate::fs::FsBlobCas;

/// Aggregate builder owning the four SQLite structured stores (`EventStore`, `BotStore`,
/// `StateStore`, `Telemetry`) backed by one SWMR [`SqliteDb`].
#[derive(Debug, Clone)]
pub struct SqliteStorage {
    db: SqliteDb,
    events: Arc<SqliteEventStore>,
    bots: Arc<SqliteBotStore>,
    state: Arc<SqliteStateStore>,
    telemetry: Arc<SqliteTelemetry>,
}

impl SqliteStorage {
    /// Opens a durable [`SqliteStorage`] using [`SystemClock`].
    pub async fn open(config: SqliteConfig) -> Result<Self> {
        Self::open_with_clock(config, SystemClock::shared()).await
    }

    /// Opens a durable [`SqliteStorage`] sharing an explicit [`Clock`].
    pub async fn open_with_clock(config: SqliteConfig, clock: Arc<dyn Clock>) -> Result<Self> {
        let db = SqliteDb::open(config).await?;
        let events = Arc::new(SqliteEventStore::new(db.clone(), clock));
        let bots = Arc::new(SqliteBotStore::new(db.clone()));
        let state = Arc::new(SqliteStateStore::new(db.clone()));
        let telemetry = Arc::new(SqliteTelemetry::spawn(db.clone()));
        Ok(Self {
            db,
            events,
            bots,
            state,
            telemetry,
        })
    }

    /// Underlying SWMR [`SqliteDb`] handle (supports online hot backup and checkpoints).
    #[inline]
    #[must_use]
    pub const fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// Concrete [`SqliteEventStore`] handle.
    #[inline]
    #[must_use]
    pub fn events(&self) -> Arc<SqliteEventStore> {
        Arc::clone(&self.events)
    }

    /// Concrete [`SqliteBotStore`] handle.
    #[inline]
    #[must_use]
    pub fn bots(&self) -> Arc<SqliteBotStore> {
        Arc::clone(&self.bots)
    }

    /// Concrete [`SqliteStateStore`] handle.
    #[inline]
    #[must_use]
    pub fn state(&self) -> Arc<SqliteStateStore> {
        Arc::clone(&self.state)
    }

    /// Concrete [`SqliteTelemetry`] handle.
    #[inline]
    #[must_use]
    pub fn telemetry(&self) -> Arc<SqliteTelemetry> {
        Arc::clone(&self.telemetry)
    }

    /// Flushes buffered telemetry records and folds WAL frames via `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub async fn shutdown(&self) -> Result<()> {
        self.telemetry.flush().await?;
        self.db.checkpoint_truncate().await
    }
}

/// Configuration for opening a combined durable `sqlite + fs` persistence backend.
#[cfg(feature = "fs")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteFsConfig {
    /// Path to the SQLite WAL database file (e.g. `<data-dir>/data/o-machine.db`).
    pub db_path: PathBuf,
    /// Directory hosting sharded content-addressed blob payload files (e.g. `<data-dir>/data/blobs`).
    pub blobs_dir: PathBuf,
    /// SQLite WAL durability mode (`Normal` default or `Full`).
    pub sync_mode: SqliteSyncMode,
    /// Maximum concurrent SQLite WAL read connections (`1..=64`, default `4`).
    pub read_pool_size: usize,
}

#[cfg(feature = "fs")]
impl SqliteFsConfig {
    /// Creates a [`SqliteFsConfig`] rooted under `data_dir` (`<data_dir>/o-machine.db` and
    /// `<data_dir>/blobs`) with recommended WAL defaults.
    #[must_use]
    pub fn in_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let dir = data_dir.into();
        Self {
            db_path: dir.join("o-machine.db"),
            blobs_dir: dir.join("blobs"),
            sync_mode: SqliteSyncMode::Normal,
            read_pool_size: DEFAULT_READ_POOL_SIZE,
        }
    }
}

/// Combined durable persistence aggregate pairing [`SqliteStorage`] (4 structured stores) with
/// [`SqliteFsBlobStore`] (SQLite metadata + sharded local disk [`FsBlobCas`]).
#[cfg(feature = "fs")]
#[derive(Debug, Clone)]
pub struct SqliteFsStorage {
    sqlite: SqliteStorage,
    cas: FsBlobCas,
    blobs: Arc<SqliteFsBlobStore>,
}

#[cfg(feature = "fs")]
impl SqliteFsStorage {
    /// Opens a durable `sqlite + fs` backend using [`SystemClock`].
    pub async fn open(config: SqliteFsConfig) -> Result<Self> {
        Self::open_with_clock(config, SystemClock::shared()).await
    }

    /// Opens a durable `sqlite + fs` backend sharing an explicit [`Clock`].
    pub async fn open_with_clock(config: SqliteFsConfig, clock: Arc<dyn Clock>) -> Result<Self> {
        let cas = FsBlobCas::open(config.blobs_dir)?;
        let sqlite = SqliteStorage::open_with_clock(
            SqliteConfig {
                db_path: config.db_path,
                sync_mode: config.sync_mode,
                read_pool_size: config.read_pool_size,
            },
            Arc::clone(&clock),
        )
        .await?;
        let blobs = Arc::new(SqliteFsBlobStore::new(
            sqlite.db().clone(),
            cas.clone(),
            clock,
        ));
        Ok(Self { sqlite, cas, blobs })
    }

    /// Underlying SWMR [`SqliteDb`] handle.
    #[inline]
    #[must_use]
    pub const fn db(&self) -> &SqliteDb {
        self.sqlite.db()
    }

    /// Underlying content-addressed local disk [`FsBlobCas`] handle.
    #[inline]
    #[must_use]
    pub const fn cas(&self) -> &FsBlobCas {
        &self.cas
    }

    /// Concrete [`SqliteFsBlobStore`] handle.
    #[inline]
    #[must_use]
    pub fn blobs(&self) -> Arc<SqliteFsBlobStore> {
        Arc::clone(&self.blobs)
    }

    /// Converts this aggregate into a backend-agnostic [`StorageBundle`] wired with graceful
    /// telemetry flush and WAL checkpoint shutdown lifecycle.
    #[must_use]
    pub fn bundle(&self) -> StorageBundle {
        let lifecycle: Arc<dyn StorageLifecycle> = Arc::new(SqliteShutdownHook {
            sqlite: self.sqlite.clone(),
        });
        StorageBundle::with_lifecycle(
            self.sqlite.events(),
            self.sqlite.bots(),
            self.sqlite.state(),
            Arc::clone(&self.blobs) as Arc<dyn BlobStore>,
            self.sqlite.telemetry(),
            lifecycle,
        )
    }

    /// Flushes buffered telemetry and executes `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub async fn shutdown(&self) -> Result<()> {
        self.sqlite.shutdown().await
    }
}

#[cfg(feature = "fs")]
struct SqliteShutdownHook {
    sqlite: SqliteStorage,
}

#[cfg(feature = "fs")]
#[async_trait]
impl StorageLifecycle for SqliteShutdownHook {
    async fn shutdown(&self) -> Result<()> {
        self.sqlite.shutdown().await
    }
}
