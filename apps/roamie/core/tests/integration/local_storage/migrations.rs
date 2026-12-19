// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, database_path, layout};
use o_machine_roamie_core::storage::StorageError;
use rusqlite::Connection;
use std::fs;

const INITIAL: &str = include_str!("../../../src/storage/migrations/sql/0001_initial.sql");

fn version_one(root: &std::path::Path) -> TestResult<Connection> {
    let path = database_path(root);
    fs::create_dir_all(path.parent().ok_or("database parent")?)?;
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0")?;
    db.execute_batch(INITIAL)?;
    db.pragma_update(None, "application_id", i32::from_be_bytes(*b"ROAM"))?;
    db.pragma_update(None, "user_version", 1)?;
    db.execute_batch(
        "PRAGMA wal_checkpoint(TRUNCATE);
        INSERT INTO retired_credentials(pairing_id) VALUES (zeroblob(16));",
    )?;
    Ok(db)
}

#[test]
fn upgrade_captures_uncheckpointed_writes_once() -> TestResult {
    let root = tempfile::tempdir()?;
    let writer = version_one(root.path())?;
    let path = database_path(root.path());
    assert!(path.with_extension("sqlite3-wal").metadata()?.len() > 0);
    let directories = layout(root.path())?;
    LocalStore::open(&directories)?.verify_integrity()?;
    LocalStore::open(&directories)?.verify_integrity()?;
    assert_eq!(
        writer.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
        2
    );
    let backups: Vec<_> = fs::read_dir(path.parent().ok_or("parent")?)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|file| file.path().extension().is_some_and(|ext| ext == "backup"))
        .collect();
    assert_eq!(backups.len(), 1);
    let snapshot = Connection::open(backups[0].path())?;
    assert_eq!(
        snapshot.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
        1
    );
    assert_eq!(
        snapshot.query_row("SELECT count(*) FROM retired_credentials", [], |r| r
            .get::<_, u32>(0))?,
        1
    );
    Ok(())
}

#[test]
fn failed_ddl_rolls_back_the_whole_upgrade() -> TestResult {
    let root = tempfile::tempdir()?;
    let original = version_one(root.path())?;
    original.execute_batch("CREATE TABLE media_cache (collision TEXT)")?;
    assert!(LocalStore::open(&layout(root.path())?).is_err());
    assert_eq!(
        original.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
        1
    );
    assert!(
        !original
            .prepare("SELECT 1 FROM sqlite_schema WHERE name='preferences'")?
            .exists([])?
    );
    original.execute_batch("DROP TABLE media_cache")?;
    LocalStore::open(&layout(root.path())?)?.verify_integrity()?;
    Ok(())
}

#[test]
fn refuses_foreign_newer_and_corrupt_files_without_reset() -> TestResult {
    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let path = database_path(root.path());
    fs::create_dir_all(path.parent().ok_or("database parent")?)?;
    let foreign = Connection::open(&path)?;
    foreign.execute_batch("CREATE TABLE other_application (value INTEGER)")?;
    assert!(matches!(
        LocalStore::open(&directories),
        Err(StorageError::ForeignDatabase)
    ));
    foreign.pragma_update(None, "application_id", i32::from_be_bytes(*b"ROAM"))?;
    foreign.pragma_update(None, "user_version", 900)?;
    assert!(matches!(
        LocalStore::open(&directories),
        Err(StorageError::UpgradeRequired)
    ));
    assert_eq!(
        foreign.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
        900
    );
    drop(foreign);
    fs::write(&path, b"incomplete sqlite header")?;
    assert!(matches!(
        LocalStore::open(&directories),
        Err(StorageError::Corrupt)
    ));
    assert_eq!(fs::read(&path)?, b"incomplete sqlite header");
    Ok(())
}

#[test]
fn version_one_values_remain_readable_and_retry_without_losing_priority() -> TestResult {
    use o_machine_roamie_core::contract::identifiers::LocalMessageId;
    use proto::wire::DataClientFrame;

    // Fixed serialized input. Re-encoding a current Rust value here would hide wire drift.
    let root = tempfile::tempdir()?;
    let original = version_one(root.path())?;
    let id = super::identity(3)?;
    original.execute(
        r#"INSERT INTO pairings(pairing_id, machine_id, source_id, display_name, planes, cursor)
           VALUES (X'01010101010101010101010101010101', ?1, ?2, 'Legacy',
                   '{"data":true,"control":false,"extension":false}', X'0000000000000005')"#,
        [
            id.channel.machine_id.as_str(),
            id.channel.source_id.as_str(),
        ],
    )?;
    original.execute_batch(r#"
        INSERT INTO history(pairing_id, event_id, projection)
        SELECT pairing_id, cursor,
        '{"event_id":"5","local_message_id":null,"reply_to":null,"role":"assistant",
          "parts":[{"kind":"text","text":"earlier"}],"created_at_ms":43,"interrupted":false}'
        FROM pairings;
        INSERT INTO outbox(pairing_id, local_id, intent, delivery, attempts)
        SELECT pairing_id, X'0000000000000000000000000000000C',
        '{"priority":"urgent","local_message_id":"12","content":{"text":"follow up","attachments":[]},"reply_to":"5"}',
        '{"state":"sending"}', 1 FROM pairings;
    "#)?;
    drop(original);
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = store.pairings()?.pop().ok_or("missing upgraded channel")?;
    let mut session = store.restore_session(&pairing, &id, super::online(), 2)?;
    assert_eq!(session.chat()?.messages().len(), 1);
    let retry = store.transition(&mut session, |chat| {
        chat.prepare_delivery(LocalMessageId::new(12)?, &id)
    })?;
    assert!(matches!(
        retry.frame,
        DataClientFrame::Send {
            priority: proto::Priority::Urgent,
            reply_to: Some(5),
            idempotency_key, ..
        } if idempotency_key == LocalMessageId::new(12)?.idempotency_key()
    ));
    assert_eq!(retry.attempt.attempt_number.get(), 2);
    Ok(())
}
