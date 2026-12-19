// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private SQLite connection with a bounded lock wait for app and extension writers.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    path::Path,
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use super::{StorageError, StorageResult, migrations};
use crate::layout::RoamieLayout;

pub struct LocalStore {
    pub(super) connection: Connection,
}

impl LocalStore {
    /// The host supplies resolved sandbox paths. No permission or environment probing.
    pub fn open(layout: &RoamieLayout) -> StorageResult<Self> {
        let directory = layout.data_directory().join("roamie");
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.recursive(true).create(&directory)?;
        if !fs::symlink_metadata(&directory)?.is_dir() {
            return Err(StorageError::Unavailable);
        }

        let path = directory.join("roamie.sqlite3");
        match create_private_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&path)?.is_file() {
                    return Err(StorageError::Unavailable);
                }
            }
            Err(error) => return Err(error.into()),
        }
        let mut connection = open_connection(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        migrations::initialize(&mut connection, &path)?;
        let mode: String = connection.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::Unavailable);
        }
        connection.execute_batch(
            "PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;
                                   PRAGMA temp_store = MEMORY; PRAGMA secure_delete = ON;",
        )?;
        Ok(Self { connection })
    }

    pub(super) fn write(&mut self) -> StorageResult<Transaction<'_>> {
        Ok(self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    /// Full-file maintenance check. Normal session recovery reads just the requested window.
    pub fn verify_integrity(&self) -> StorageResult<()> {
        migrations::verify_integrity(&self.connection)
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
