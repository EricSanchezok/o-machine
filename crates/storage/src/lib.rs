// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Feature-gated persistence backends implementing O-Machine's five microkernel storage boundaries
//! (`EventStore`, `BotStore`, `StateStore`, `BlobStore`, `Telemetry`).
//!
//! Backends live in horizontal, feature-gated submodules (`in_memory`, `sqlite`, `fs`, and future
//! `postgres`, `s3`) unified by [`StorageBundle`] and shared SHA-256 content addressing in
//! [`digest`].

mod bundle;
pub mod digest;
mod secret;

#[cfg(feature = "fs")]
pub mod fs;
#[cfg(feature = "in-memory")]
pub mod in_memory;
#[cfg(feature = "sqlite")]
pub mod sqlite;

pub use bundle::StorageBundle;
pub use digest::{BLOB_ID_PREFIX, content_blob_id, sha256_bytes, sha256_hex};
pub use secret::SecretStoreQuota;

#[cfg(feature = "fs")]
pub use fs::{FsBlobCas, FsSecretStore, MASTER_KEY_PREFIX, SecretMasterKey};
#[cfg(feature = "in-memory")]
pub use in_memory::InMemoryStorage;
#[cfg(feature = "sqlite")]
pub use sqlite::{
    BackgroundMigrationConfig, BackgroundMigrationJob, BackgroundMigrationRecord,
    BackgroundMigrationRunner, BackgroundMigrationStatus, BackgroundRunSummary, BatchStep,
    DEFAULT_READ_POOL_SIZE, MigrationOutcome, SchemaVersionState, SqliteConfig, SqliteDb,
    SqliteHealthSummary, SqliteStorage, SqliteSyncMode, TARGET_SCHEMA_VERSION, backup_sqlite_file,
    inspect_sqlite_db,
};
#[cfg(all(feature = "sqlite", feature = "fs"))]
pub use sqlite::{SqliteFsBlobStore, SqliteFsConfig, SqliteFsStorage};
