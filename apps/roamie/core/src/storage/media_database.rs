// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only the cache database may be rebuilt. Every operation opens the current
//! file so a process resuming after OS eviction cannot keep an unlinked copy.

use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{
    fs::{self, File, TryLockError},
    path::Path,
};

use super::{
    LocalStore, StorageError, StorageResult,
    database::{ensure_private_file, open_connection, private_directory},
    migrations::verify_integrity,
};

const APPLICATION_ID: i32 = i32::from_be_bytes(*b"RMED");
const SCHEMA_VERSION: i32 = 2;
const SCHEMA: &str = include_str!("media_schema.sql");

/// Both versions have `pairing_id` and `content`. Accounting and deletion
/// need no rendition index and must work without space for an upgrade.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CacheAccess {
    Renditions,
    Maintenance,
}

impl LocalStore {
    /// SQLite coordinates ordinary readers and writers. Only replacement of a
    /// corrupt file needs exclusive access to the file and its sidecars.
    pub(super) fn with_media_database<T>(
        &self,
        access: CacheAccess,
        mut action: impl FnMut(&mut Connection) -> StorageResult<T>,
    ) -> StorageResult<T> {
        private_directory(&self.media_directory)?;
        let path = self.media_directory.join("media.sqlite3");
        ensure_private_file(&self.media_lock_path)?;
        let guard = File::options()
            .read(true)
            .write(true)
            .open(&self.media_lock_path)?;
        guard.try_lock_shared().map_err(lock_error)?;
        let mut run = || action(&mut open_media_database(&path, access)?);
        match run() {
            Err(StorageError::Corrupt) => {}
            result => return result,
        }

        guard.unlock()?;
        guard.try_lock().map_err(lock_error)?;
        // A primary pairing check can also report corruption. Confirm that the
        // cache itself is broken under the exclusive guard before removing files.
        match open_media_database(&path, access).and_then(|database| verify_integrity(&database)) {
            Err(StorageError::Corrupt) => discard_broken_cache(&path)?,
            result => result?,
        }
        run()
    }
}

fn lock_error(error: TryLockError) -> StorageError {
    match error {
        TryLockError::WouldBlock => StorageError::Busy,
        TryLockError::Error(error) => error.into(),
    }
}

fn open_media_database(path: &Path, access: CacheAccess) -> StorageResult<Connection> {
    ensure_private_file(path)?;
    let mut database = open_connection(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    database.execute_batch("PRAGMA secure_delete = ON")?;
    if !initialized(&database, access)? {
        // Shrink the disposable file at commit. Only complete, replaceable blobs live here.
        database.execute_batch("PRAGMA auto_vacuum = FULL")?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !initialized(&transaction, access)? {
            let version: i32 =
                transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version == 1 {
                transaction.execute_batch(
                    "ALTER TABLE media_cache RENAME TO originals; DROP INDEX IF EXISTS media_eviction_order;",
                )?;
            }
            transaction.execute_batch(SCHEMA)?;
            if version == 1 {
                transaction.execute_batch(
                    "INSERT INTO media_cache(sequence,pairing_id,blob_id,rendition,content)
                    SELECT sequence,pairing_id,blob_id,'original',content FROM originals;
                    DROP TABLE originals;",
                )?;
            }
            transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        transaction.commit()?;
    }
    Ok(database)
}

fn initialized(database: &Connection, access: CacheAccess) -> StorageResult<bool> {
    let (application, version, populated, has_media): (i32, i32, bool, bool) = database.query_row(
        "SELECT application_id, user_version, EXISTS(SELECT 1 FROM sqlite_schema),
            EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='media_cache')
         FROM pragma_application_id, pragma_user_version",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    if (application, version, populated) == (0, 0, false) {
        return Ok(false);
    }
    if application != APPLICATION_ID {
        return Err(StorageError::ForeignDatabase);
    }
    if version > SCHEMA_VERSION {
        return Err(StorageError::UpgradeRequired);
    }
    if version == 1 && has_media {
        return Ok(access == CacheAccess::Maintenance);
    }
    if version != SCHEMA_VERSION || !has_media {
        return Err(StorageError::Corrupt);
    }
    Ok(true)
}

fn discard_broken_cache(path: &Path) -> StorageResult<()> {
    for suffix in ["-journal", "-shm", "-wal", ""] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match fs::remove_file(file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            result => result?,
        }
    }
    Ok(())
}
