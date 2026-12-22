// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private SQLite connection with a bounded lock wait for app and extension writers.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use super::{Pairing, StorageError, StorageResult, migrations};
use crate::layout::RoamieLayout;

pub struct LocalStore {
    pub(super) connection: Connection,
    pub(super) media_directory: PathBuf,
    pub(super) media_lock_path: PathBuf,
}

impl LocalStore {
    /// The host supplies resolved sandbox paths. No permission or environment probing.
    pub fn open(layout: &RoamieLayout) -> StorageResult<Self> {
        let directory = layout.data_directory().join("roamie");
        private_directory(&directory)?;
        let path = directory.join("roamie.sqlite3");
        ensure_private_file(&path)?;
        let mut connection = open_connection(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        connection.execute_batch("PRAGMA secure_delete = ON")?;
        migrations::initialize(&mut connection, &path)?;
        let mode: String = connection.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::Unavailable);
        }
        connection.execute_batch("PRAGMA synchronous = FULL; PRAGMA temp_store = MEMORY;")?;
        Ok(Self {
            connection,
            media_directory: layout.cache_directory().join("roamie"),
            // Keep the coordination file outside the evictable directory.
            media_lock_path: directory.join("media.lock"),
        })
    }

    /// Use the same snapshot for existence and data. A missing pairing must not
    /// turn into an empty page when another connection removes it mid-query.
    pub(super) fn pairing_snapshot(&self, pairing: &Pairing) -> StorageResult<Transaction<'_>> {
        let snapshot = self.connection.unchecked_transaction()?;
        pairing.require_current(&snapshot)?;
        Ok(snapshot)
    }

    pub(super) fn write(&mut self) -> StorageResult<Transaction<'_>> {
        Ok(self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    /// Run on an idle storage worker with free disk space. The first call on a
    /// legacy database rewrites it once to enable incremental compaction. Later
    /// calls release at most 256 pages. Return the remaining number of free pages.
    pub fn reclaim_unused_space(&mut self) -> StorageResult<u32> {
        let mode: i32 = self
            .connection
            .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        if mode == 0 {
            self.connection
                .execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")?;
        } else if mode == 2 {
            // This pragma yields a row per page. A single step would reclaim just one.
            let mut statement = self.connection.prepare("PRAGMA incremental_vacuum(256)")?;
            let mut rows = statement.query([])?;
            while rows.next()?.is_some() {}
        }
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(PASSIVE)")?;
        Ok(self
            .connection
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))?)
    }

    /// Full-file maintenance check. Normal session recovery reads just the requested window.
    pub fn verify_integrity(&self) -> StorageResult<()> {
        migrations::verify_integrity(&self.connection)
    }
}

pub(super) fn private_directory(directory: &Path) -> StorageResult<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(directory)?;
    if !fs::symlink_metadata(directory)?.is_dir() {
        return Err(StorageError::Unavailable);
    }
    Ok(())
}

pub(super) fn ensure_private_file(path: &Path) -> StorageResult<()> {
    match create_private_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_file() {
                Ok(())
            } else {
                Err(StorageError::Unavailable)
            }
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn create_private_file(path: &Path) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    options.write(true).create_new(true).open(path)?;
    Ok(())
}

pub(super) fn open_connection(path: &Path, access: OpenFlags) -> StorageResult<Connection> {
    let connection = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    connection.busy_timeout(Duration::from_secs(3))?;
    connection.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA foreign_keys = ON;")?;
    Ok(connection)
}
