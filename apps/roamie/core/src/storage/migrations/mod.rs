// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Never rewrite a recognized file in place without first backing up its committed pages.

use rusqlite::{
    Connection, OpenFlags, TransactionBehavior,
    backup::{Backup, StepResult},
};
use std::{fs, path::Path};

use super::{
    StorageError, StorageResult,
    codec::random_id,
    database::{create_private_file, open_connection},
};

const APPLICATION_ID: i32 = i32::from_be_bytes(*b"ROAM");
const MIGRATIONS: &[&str] = &[
    include_str!("sql/0001_initial.sql"),
    include_str!("sql/0002_preferences_and_cache.sql"),
    include_str!("sql/0003_disposable_media.sql"),
    include_str!("sql/0004_pairing_routes.sql"),
    include_str!("sql/0005_mobile_state.sql"),
    include_str!("sql/0006_progress.sql"),
    include_str!("sql/0007_pairing_denials.sql"),
    include_str!("sql/0008_attachments.sql"),
    include_str!("sql/0009_answer_choices.sql"),
];

pub(super) fn initialize(connection: &mut Connection, path: &Path) -> StorageResult<()> {
    let observed = version(connection)?;
    if observed == MIGRATIONS.len() {
        return validate_schema(connection, observed);
    }
    if observed == 0 {
        connection.execute_batch("PRAGMA auto_vacuum = INCREMENTAL")?;
    }
    // Recheck under the writer lock. A competing process may already have upgraded.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = version(&transaction)?;
    if current > 0 && current < MIGRATIONS.len() {
        validate_schema(&transaction, current)?;
        backup(path, current)?;
    }
    for (index, migration) in MIGRATIONS.iter().enumerate().skip(current) {
        transaction.execute_batch(migration)?;
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        transaction.pragma_update(
            None,
            "user_version",
            i32::try_from(index + 1).map_err(|_| StorageError::Corrupt)?,
        )?;
    }
    validate_schema(&transaction, MIGRATIONS.len())?;
    verify_integrity(&transaction)?;
    transaction.commit()?;
    Ok(())
}

fn version(connection: &Connection) -> StorageResult<usize> {
    let (application, version, populated): (i32, i32, bool) = connection.query_row(
        "SELECT application_id, user_version, EXISTS(SELECT 1 FROM sqlite_schema)
         FROM pragma_application_id, pragma_user_version",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if (application, version, populated) == (0, 0, false) {
        return Ok(0);
    }
    if application != APPLICATION_ID {
        return Err(StorageError::ForeignDatabase);
    }
    let version = usize::try_from(version).map_err(|_| StorageError::Corrupt)?;
    if version == 0 {
        return Err(StorageError::Corrupt);
    }
    if version > MIGRATIONS.len() {
        return Err(StorageError::UpgradeRequired);
    }
    Ok(version)
}

fn validate_schema(connection: &Connection, version: usize) -> StorageResult<()> {
    let mut required = vec![
        "pairings",
        "history",
        "outbox",
        "staged_attachments",
        "retired_credentials",
    ];
    if version >= 2 {
        required.extend(["preferences", "bot_activity"]);
        required.push(if version == 2 {
            "media_cache"
        } else {
            "retired_media"
        });
    }
    if version >= 4 {
        required.extend(["pairing_routes", "pending_enrollments"]);
    }
    if version >= 5 {
        required.extend(["launch_selection", "compositions"]);
    }
    if version >= 6 {
        required.push("progress_pin");
    }
    if version >= 7 {
        required.push("pairing_denials");
    }
    if version >= 8 {
        required.extend([
            "attachment_sources",
            "message_attachments",
            "attachment_backfill",
        ]);
    }
    if version >= 9 {
        required.push("answer_choices");
    }
    let mut query = connection
        .prepare("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)")?;
    for table in required {
        if !query.query_row([table], |row| row.get::<_, bool>(0))? {
            return Err(StorageError::Corrupt);
        }
    }
    Ok(())
}

pub(super) fn verify_integrity(connection: &Connection) -> StorageResult<()> {
    let result: String = connection.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if result != "ok" || connection.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(StorageError::Corrupt);
    }
    Ok(())
}

fn backup(path: &Path, expected: usize) -> StorageResult<()> {
    // The writer lock pins the source while a separate reader includes uncheckpointed WAL pages.
    let source = open_connection(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let suffix = u128::from_be_bytes(random_id()?);
    let destination = path.with_extension(format!("v{expected}-{suffix:032x}.backup"));
    let partial = destination.with_extension("partial");
    create_private_file(&partial)?;
    let result = (|| {
        let mut target = open_connection(&partial, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if !matches!(
            Backup::new(&source, &mut target)?.step(-1)?,
            StepResult::Done
        ) {
            return Err(StorageError::Busy);
        }
        if version(&target)? != expected {
            return Err(StorageError::Corrupt);
        }
        verify_integrity(&target)?;
        drop(target);
        fs::File::open(&partial)?.sync_all()?;
        fs::rename(&partial, &destination)?;
        #[cfg(unix)]
        if let Some(parent) = destination.parent() {
            fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(partial);
    }
    result
}
