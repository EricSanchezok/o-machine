// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{contract::identifiers::LocalMessageId, storage::StorageError};
use proto::BlobId;
use rusqlite::Connection;
use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{
    LocalStore, TestResult, assert_database_integrity, database_path, identity, input, layout,
    online, register,
};

fn cache_path(root: &Path) -> PathBuf {
    root.join("cache/roamie/media.sqlite3")
}

#[test]
fn downloads_do_not_grow_the_durable_database_and_survive_reopen() -> TestResult {
    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let mut store = LocalStore::open(&directories)?;
    let pairing = register(&mut store, &identity(1)?)?;
    let blob = BlobId::new("blob:file")?;
    let durable = Connection::open(database_path(root.path()))?;
    let page_count = || durable.query_row("PRAGMA page_count", [], |row| row.get::<_, u32>(0));
    let initial_pages = page_count()?;
    let bytes = vec![5; 2 * 1024 * 1024];
    store.cache_media(&pairing, &blob, &bytes, bytes.len())?;
    assert_eq!(page_count()?, initial_pages);
    assert!(
        !durable
            .prepare("SELECT 1 FROM sqlite_schema WHERE name='media_cache'")?
            .exists([])?
    );
    drop(store);
    let mut store = LocalStore::open(&directories)?;
    assert_eq!(
        store.cached_media(&pairing, &blob)?.as_deref(),
        Some(bytes.as_slice())
    );
    let path = cache_path(root.path());
    let full = path.metadata()?.len();
    assert_eq!(store.clear_media_cache(&pairing)?, 1);
    assert!(path.metadata()?.len() < full);
    assert_eq!(store.cached_media(&pairing, &blob)?, None);
    Ok(())
}

#[test]
fn system_eviction_and_corruption_are_local_cache_misses() -> TestResult {
    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let mut store = LocalStore::open(&directories)?;
    let id = identity(1)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    store.transition(&mut session, |chat| {
        chat.enqueue_message(input(LocalMessageId::new(1)?), &id)
    })?;
    let blob = BlobId::new("blob:file")?;
    store.cache_media(&pairing, &blob, b"first", 10)?;
    fs::remove_dir_all(directories.cache_directory())?;
    assert!(store.cached_media(&pairing, &blob)?.is_none());
    store.cache_media(&pairing, &blob, b"second", 10)?;
    fs::write(cache_path(root.path()), b"interrupted cache file")?;
    let mut peer = LocalStore::open(&directories)?;
    assert!(peer.cached_media(&pairing, &blob)?.is_none());
    peer.cache_media(&pairing, &blob, b"third", 10)?;
    assert_eq!(
        store.cached_media(&pairing, &blob)?,
        Some(b"third".to_vec())
    );
    assert_eq!(
        store
            .restore_session(&pairing, &id, online(), 10)?
            .chat()?
            .outbox_entries()
            .len(),
        1
    );
    assert_database_integrity(root.path())?;
    Ok(())
}

#[test]
fn incompatible_cache_cannot_disable_sessions_or_be_silently_reset() -> TestResult {
    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let path = cache_path(root.path());
    fs::create_dir_all(path.parent().ok_or("parent")?)?;
    let foreign = Connection::open(&path)?;
    foreign.execute_batch(
        "CREATE TABLE other_data(value TEXT); INSERT INTO other_data VALUES ('preserve')",
    )?;
    let mut store = LocalStore::open(&directories)?;
    let id = identity(1)?;
    let pairing = register(&mut store, &id)?;
    let blob = BlobId::new("blob:x")?;
    assert_eq!(
        store.cache_media(&pairing, &blob, b"item", 10),
        Err(StorageError::ForeignDatabase)
    );
    foreign.pragma_update(None, "application_id", i32::from_be_bytes(*b"RMED"))?;
    foreign.pragma_update(None, "user_version", 999)?;
    assert_eq!(
        store.cached_media(&pairing, &blob),
        Err(StorageError::UpgradeRequired)
    );
    assert_eq!(
        foreign.query_row("SELECT value FROM other_data", [], |row| row
            .get::<_, String>(0))?,
        "preserve"
    );
    store.restore_session(&pairing, &id, online(), 10)?;
    Ok(())
}

#[test]
fn eviction_and_writes_are_independent_of_other_pairings_and_primary_writer() -> TestResult {
    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let first = register(&mut store, &identity(1)?)?;
    let second = register(&mut store, &identity(2)?)?;
    let blob = BlobId::new("blob:one")?;
    let other = BlobId::new("blob:two")?;
    let primary = Connection::open(database_path(root.path()))?;
    primary.execute_batch("BEGIN IMMEDIATE")?;
    store.cache_media(&first, &blob, b"abc", 3)?;
    store.cache_media(&second, &blob, b"xyz", 3)?;
    store.cache_media(&first, &other, b"123", 3)?;
    assert_eq!(store.cached_media(&first, &blob)?, None);
    assert_eq!(store.cached_media(&second, &blob)?, Some(b"xyz".to_vec()));
    assert_eq!(store.clear_media_cache(&first)?, 1);
    primary.execute_batch("ROLLBACK")?;
    Ok(())
}

#[test]
fn repair_waits_for_other_cache_users_and_preserves_unrelated_files() -> TestResult {
    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let mut store = LocalStore::open(&directories)?;
    let pairing = register(&mut store, &identity(1)?)?;
    let blob = BlobId::new("blob:shared")?;
    store.cache_media(&pairing, &blob, b"media", 10)?;
    let path = cache_path(root.path());
    let neighbor = path.with_file_name("another-file");
    fs::write(&neighbor, b"preserve")?;
    fs::write(&path, b"interrupted cache")?;
    let peer = fs::File::open(directories.data_directory().join("roamie/media.lock"))?;
    peer.try_lock_shared()?;
    assert_eq!(store.cached_media(&pairing, &blob), Err(StorageError::Busy));
    assert_eq!(fs::read(&path)?, b"interrupted cache");
    drop(peer);
    assert_eq!(store.cached_media(&pairing, &blob)?, None);
    assert_eq!(fs::read(&neighbor)?, b"preserve");
    Ok(())
}

#[cfg(unix)]
#[test]
fn cache_repair_refuses_a_symlink_to_another_file() -> TestResult {
    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = register(&mut store, &identity(2)?)?;
    let path = cache_path(root.path());
    fs::create_dir_all(path.parent().ok_or("parent")?)?;
    let target = root.path().join("protected");
    fs::write(&target, b"preserve")?;
    std::os::unix::fs::symlink(&target, &path)?;
    assert_eq!(
        store.cached_media(&pairing, &BlobId::new("blob:test")?),
        Err(StorageError::Unavailable)
    );
    assert!(path.is_symlink());
    assert_eq!(fs::read(target)?, b"preserve");
    Ok(())
}

#[test]
fn cache_reports_only_current_payloads_for_the_selected_pairing() -> TestResult {
    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let first = register(&mut store, &identity(1)?)?;
    let second = register(&mut store, &identity(2)?)?;
    let image = BlobId::new("blob:image")?;
    let audio = BlobId::new("blob:audio")?;
    assert_eq!(store.media_cache_bytes(&first)?, 0);
    store.cache_media(&first, &image, b"one", 12)?;
    store.cache_media(&first, &audio, b"two", 12)?;
    store.cache_media(&second, &image, b"other", 12)?;
    assert_eq!(store.media_cache_bytes(&first)?, 6);
    store.cache_media(&first, &image, b"longer", 8)?;
    assert_eq!(store.media_cache_bytes(&first)?, 6);
    assert!(store.cached_media(&first, &audio)?.is_none());
    assert_eq!(store.clear_media_cache(&first)?, 1);
    assert_eq!(store.media_cache_bytes(&first)?, 0);
    assert_eq!(store.media_cache_bytes(&second)?, 5);
    Ok(())
}

#[test]
fn v1_cache_upgrade_keeps_originals_and_detects_corrupted_payloads() -> TestResult {
    let root = tempfile::tempdir()?;
    let directories = layout(root.path())?;
    let mut store = LocalStore::open(&directories)?;
    let pairing = register(&mut store, &identity(1)?)?;
    let data = b"verified original";
    let blob = BlobId::from_content(data);
    store.cache_media(&pairing, &blob, data, 100)?;
    let db = Connection::open(cache_path(root.path()))?;
    install_legacy_cache(&db)?;
    db.execute_batch("DROP INDEX media_eviction_order;")?;
    assert_eq!(store.cached_media(&pairing, &blob)?, Some(data.to_vec()));
    db.execute(
        "UPDATE media_cache SET content=X'4142' WHERE rendition='original'",
        [],
    )?;
    assert_eq!(store.cached_media(&pairing, &blob)?, None);
    Ok(())
}

fn install_legacy_cache(db: &Connection) -> TestResult {
    db.execute_batch("ALTER TABLE media_cache RENAME TO before_upgrade;
        DROP INDEX media_eviction_order;
        CREATE TABLE media_cache(sequence INTEGER PRIMARY KEY,pairing_id BLOB NOT NULL,blob_id TEXT NOT NULL,content BLOB NOT NULL, UNIQUE(pairing_id,blob_id)) STRICT;
        CREATE INDEX media_eviction_order ON media_cache(pairing_id,sequence);
        INSERT INTO media_cache SELECT sequence,pairing_id,blob_id,content FROM before_upgrade;
        DROP TABLE before_upgrade;
        PRAGMA user_version=1;")?;
    Ok(())
}

#[test]
fn clearing_and_unpairing_do_not_need_space_for_a_new_copy_of_a_legacy_cache() -> TestResult {
    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let first = register(&mut store, &identity(1)?)?;
    let second = register(&mut store, &identity(2)?)?;
    let data = vec![14; 256 * 1024];
    let blob = BlobId::from_content(&data);
    for pairing in [&first, &second] {
        store.cache_media(pairing, &blob, &data, data.len())?;
    }
    let db = Connection::open(cache_path(root.path()))?;
    install_legacy_cache(&db)?;
    assert_eq!(store.media_cache_bytes(&first)?, data.len() as u64);
    assert_eq!(store.clear_media_cache(&first)?, 1);
    assert_eq!(store.media_cache_bytes(&second)?, data.len() as u64);
    assert!(matches!(
        store.remove_pairing(&second, &crate::harness::DeviceVault::default())?,
        o_machine_roamie_core::storage::RemovalStatus::Complete
    ));
    assert_eq!(
        db.query_row("SELECT count(*) FROM media_cache", [], |row| row
            .get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?,
        1
    );
    Ok(())
}
