// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, assert_database_integrity, database_path, layout};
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
    drop(LocalStore::open(&directories)?);
    assert_database_integrity(root.path())?;
    drop(LocalStore::open(&directories)?);
    assert_database_integrity(root.path())?;
    assert_eq!(
        writer.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
        9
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
    drop(LocalStore::open(&layout(root.path())?)?);
    assert_database_integrity(root.path())?;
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

#[test]
fn upgrade_discards_v2_downloads_but_preserves_staged_work_and_snapshot() -> TestResult {
    use o_machine_roamie_core::contract::identifiers::{LocalAttachmentId, LocalMessageId};
    use proto::BlobId;

    let root = tempfile::tempdir()?;
    let id = super::identity(7)?;
    let old = version_one(root.path())?;
    old.execute_batch(include_str!(
        "../../../src/storage/migrations/sql/0002_preferences_and_cache.sql"
    ))?;
    old.pragma_update(None, "user_version", 2)?;
    old.execute(
        r#"INSERT INTO pairings(pairing_id, machine_id, source_id, display_name, planes)
           VALUES (X'01010101010101010101010101010101', ?1, ?2, 'Legacy',
                   '{"data":true,"control":false,"extension":false}')"#,
        [
            id.channel.machine_id.as_str(),
            id.channel.source_id.as_str(),
        ],
    )?;
    old.execute_batch(r#"
        INSERT INTO media_cache(pairing_id,blob_id,content)
            SELECT pairing_id, 'blob:old', zeroblob(2097152) FROM pairings;
        INSERT INTO outbox(pairing_id,local_id,intent,delivery,attempts)
            SELECT pairing_id, X'00000000000000000000000000000001',
            '{"local_message_id":"1","priority":"high","reply_to":null,
              "content":{"text":"","attachments":[{"state":"staged","attachment_id":"2"}]}}',
            '{"state":"queued"}', 0 FROM pairings;
        INSERT INTO staged_attachments(pairing_id,local_id,attachment_id,mime,content)
            SELECT pairing_id,local_id,X'00000000000000000000000000000002','audio/aac',X'010203' FROM outbox;
        PRAGMA wal_checkpoint(TRUNCATE);
    "#)?;
    drop(old);
    let path = database_path(root.path());
    let old_bytes = path.metadata()?.len();
    let directories = layout(root.path())?;
    let mut store = LocalStore::open(&directories)?;
    let pairing = store.pairings()?.pop().ok_or("missing pairing")?;
    assert_eq!(
        store.cached_media(&pairing, &BlobId::new("blob:old")?)?,
        None
    );
    assert_eq!(store.reclaim_unused_space()?, 0);
    drop(store);
    assert!(path.metadata()?.len() < old_bytes);
    let db = Connection::open(&path)?;
    assert_eq!(
        db.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i32>(0))?,
        2
    );
    assert!(
        !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='media_cache'")?
            .exists([])?
    );
    let backup = fs::read_dir(path.parent().ok_or("parent")?)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|entry| entry.path().extension().is_some_and(|ext| ext == "backup"))
        .ok_or("missing pre-upgrade snapshot")?;
    let snapshot = Connection::open(backup.path())?;
    assert_eq!(
        snapshot.query_row("SELECT length(content) FROM media_cache", [], |row| row
            .get::<_, u32>(0))?,
        2_097_152
    );
    let mut reopened = LocalStore::open(&directories)?;
    let pending = reopened.restore_session(&pairing, &id, super::online(), 5)?;
    assert_eq!(pending.chat()?.outbox_entries().len(), 1);
    let audio = reopened
        .staged_attachment(
            &pairing,
            LocalMessageId::new(1)?,
            LocalAttachmentId::new(2)?,
        )?
        .ok_or("missing staged bytes")?;
    assert_eq!(audio.content, [1, 2, 3]);
    Ok(())
}

#[test]
fn idle_maintenance_reclaims_a_bounded_batch_on_new_databases() -> TestResult {
    use o_machine_roamie_core::{
        contract::{
            blob::MessageAttachment,
            identifiers::{LocalAttachmentId, LocalMessageId},
        },
        storage::StagedAttachment,
    };
    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let id = super::identity(1)?;
    let pairing = super::register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, super::online(), 10)?;
    let local = LocalMessageId::new(1)?;
    let attachment_id = LocalAttachmentId::new(2)?;
    let mut draft = super::input(local);
    draft
        .draft
        .attachments
        .push(MessageAttachment::Staged { attachment_id });
    let media = StagedAttachment {
        local_message_id: local,
        attachment_id,
        mime: "audio/aac".into(),
        name: None,
        content: vec![1; 3 * 1024 * 1024],
    };
    store.transition_with_media(&mut session, &[media], |chat| {
        chat.enqueue_message(draft, &id)
    })?;
    store.transition(&mut session, |chat| chat.discard_unsent_message(local, &id))?;
    let db = Connection::open(database_path(root.path()))?;
    let before: u32 = db.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    assert!(before > 256);
    let remaining = store.reclaim_unused_space()?;
    assert_eq!(before - remaining, 256);
    assert_database_integrity(root.path())?;
    Ok(())
}

#[test]
fn version_five_preserves_the_selected_machine_and_each_private_draft() -> TestResult {
    verify_mobile_upgrade(5)
}

#[test]
fn version_six_preserves_the_progress_pin_and_offline_access() -> TestResult {
    verify_mobile_upgrade(6)
}

fn verify_mobile_upgrade(version: i64) -> TestResult {
    let root = tempfile::tempdir()?;
    let db = version_one(root.path())?;
    for migration in [
        include_str!("../../../src/storage/migrations/sql/0002_preferences_and_cache.sql"),
        include_str!("../../../src/storage/migrations/sql/0003_disposable_media.sql"),
        include_str!("../../../src/storage/migrations/sql/0004_pairing_routes.sql"),
        include_str!("../../../src/storage/migrations/sql/0005_mobile_state.sql"),
    ] {
        db.execute_batch(migration)?;
    }
    let id = super::identity(3)?;
    db.execute(
        r#"INSERT INTO pairings(pairing_id,machine_id,source_id,display_name,planes)
           VALUES(X'01010101010101010101010101010101',?1,?2,'Atelier',
                  '{"data":true,"control":true,"extension":false}')"#,
        [
            id.channel.machine_id.as_str(),
            id.channel.source_id.as_str(),
        ],
    )?;
    db.execute_batch(
        r#"
        INSERT INTO launch_selection SELECT 1,pairing_id FROM pairings;
        INSERT INTO compositions SELECT pairing_id,'',X'00000000000000000000000000000001',
          '{"text":"Friday","attachments":[]}',NULL,0 FROM pairings;
        INSERT INTO compositions SELECT pairing_id,'bot_editor',X'00000000000000000000000000000002',
          '{"text":"横图单独放一页","attachments":[]}',NULL,1 FROM pairings;
        PRAGMA user_version=5;"#,
    )?;
    if version == 6 {
        db.execute_batch(include_str!(
            "../../../src/storage/migrations/sql/0006_progress.sql"
        ))?;
        db.execute_batch("INSERT INTO progress_pin SELECT 1, zeroblob(16), pairing_id, NULL, 1, 2, 0 FROM pairings;
                          PRAGMA user_version=6;")?;
    }
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = store.launch_pairing()?.ok_or("lost activation")?;
    assert_eq!(pairing.channel(), &id.channel);
    assert!(pairing.blocked_outbox_count().is_none());
    assert_eq!(
        db.query_row("SELECT count(*) FROM pairing_denials", [], |row| row
            .get::<_, i64>(0))?,
        0
    );
    let chat = store.open_composition(&pairing, None)?;
    let bot = store.open_composition(&pairing, Some(&proto::BotId::new("bot_editor")?))?;
    assert_eq!(chat.content.text, "Friday");
    assert_eq!(bot.content.text, "横图单独放一页");
    assert!(bot.awaiting_receipt);
    assert_eq!(
        db.query_row("SELECT count(*) FROM progress_pin", [], |row| row
            .get::<_, i64>(0))?,
        i64::from(version == 6)
    );
    let backup = fs::read_dir(database_path(root.path()).parent().ok_or("parent")?)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|item| item.path().extension().is_some_and(|ext| ext == "backup"))
        .ok_or("no backup")?;
    let previous = Connection::open(backup.path())?;
    assert_eq!(
        previous.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
        version
    );
    assert_eq!(
        previous.query_row("SELECT count(*) FROM compositions", [], |row| row
            .get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn a_current_database_without_the_attachment_index_is_rejected_at_open() -> TestResult {
    for table in [
        "attachment_sources",
        "message_attachments",
        "attachment_backfill",
    ] {
        let root = tempfile::tempdir()?;
        let directories = layout(root.path())?;
        drop(LocalStore::open(&directories)?);
        let db = Connection::open(database_path(root.path()))?;
        db.execute_batch(&format!("DROP TABLE {table}"))?;
        assert!(
            matches!(LocalStore::open(&directories), Err(StorageError::Corrupt)),
            "{table}"
        );
    }
    Ok(())
}
