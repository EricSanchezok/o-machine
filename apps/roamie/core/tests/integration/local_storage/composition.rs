// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, database_path, identity, input, layout, online, register};
use crate::harness::DeviceVault;
use o_machine_roamie_core::{
    RoamieError,
    contract::identifiers::{ChannelEventId, LocalMessageId},
    storage::StorageError,
};
use proto::BotId;
use rusqlite::Connection;

#[test]
fn launch_and_compositions_follow_the_exact_pairing_not_the_sort_order() -> TestResult {
    let root = tempfile::tempdir()?;
    let paths = layout(root.path())?;
    let mut store = LocalStore::open(&paths)?;
    let second = register(&mut store, &identity(2)?)?;
    let first = register(&mut store, &identity(1)?)?;
    assert!(store.launch_pairing()?.is_none());
    store.remember_activation(&first)?;
    store.remember_activation(&second)?;
    store.forget_activation(&first)?;
    let bot = BotId::new("bot_editor")?;
    let main = store.open_composition(&second, None)?;
    let thread = store.open_composition(&second, Some(&bot))?;
    let quote = Some(ChannelEventId::new(21)?);
    let saved = store.save_composition(&second, None, main.revision, "Friday".into(), quote)?;
    let bot_saved = store.save_composition(
        &second,
        Some(&bot),
        thread.revision,
        "横图单独放一页".into(),
        None,
    )?;
    assert!(
        store
            .open_composition(&first, Some(&bot))?
            .content
            .text
            .is_empty()
    );
    assert!(
        store
            .open_composition(&first, None)?
            .content
            .text
            .is_empty()
    );
    assert!(
        store
            .save_composition(&second, Some(&bot), bot_saved, "invalid".into(), quote)
            .is_err()
    );
    drop(store);

    let mut store = LocalStore::open(&paths)?;
    assert!(store.launch_pairing()?.as_ref() == Some(&second));
    let restored = store.open_composition(&second, None)?;
    assert_eq!(restored.revision, saved);
    assert_eq!(restored.reply_to, quote);
    assert_eq!(restored.content.text, "Friday");
    assert_eq!(
        store.open_composition(&second, Some(&bot))?.content.text,
        "横图单独放一页"
    );
    assert!(matches!(
        store.remove_pairing(&second, &DeviceVault::default())?,
        o_machine_roamie_core::storage::RemovalStatus::Complete
    ));
    let replacement = register(&mut store, &identity(2)?)?;
    assert_ne!(second.instance_id(), replacement.instance_id());
    assert!(store.launch_pairing()?.is_none());
    assert!(
        store
            .open_composition(&replacement, Some(&bot))?
            .content
            .text
            .is_empty()
    );
    assert!(
        store
            .open_composition(&replacement, None)?
            .content
            .text
            .is_empty()
    );
    assert!(
        store
            .save_composition(&replacement, None, saved, "stale".into(), None)
            .is_err()
    );
    assert!(store.remember_activation(&second).is_err());
    Ok(())
}

#[test]
fn outbox_commit_consumes_only_the_submitted_revision() -> TestResult {
    let root = tempfile::tempdir()?;
    let paths = layout(root.path())?;
    let mut store = LocalStore::open(&paths)?;
    let id = identity(1)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    let mut other = LocalStore::open(&paths)?;
    let empty = store.open_composition(&pairing, None)?;
    let first = store.save_composition(&pairing, None, empty.revision, "First".into(), None)?;
    let latest = other.save_composition(&pairing, None, first, "Friday".into(), None)?;
    assert!(matches!(
        store.enqueue_composition(&mut session, first, &[], &[]),
        Err(StorageError::Domain(RoamieError::StaleOperation))
    ));
    store.transition(&mut session, |chat| {
        chat.enqueue_message(input(LocalMessageId::new(99)?), &id)
    })?;
    assert_eq!(
        other.open_composition(&pairing, None)?.content.text,
        "Friday"
    );
    store.enqueue_composition(&mut session, latest, &[], &[])?;
    assert!(
        other
            .save_composition(&pairing, None, latest, "late save".into(), None)
            .is_err()
    );
    drop(store);
    drop(other);
    let mut store = LocalStore::open(&paths)?;
    let recovered = store.restore_session(&pairing, &id, online(), 10)?;
    let pending = recovered.chat()?.snapshot().chat.outbox;
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[1].message.local_message_id, latest);
    assert_eq!(pending[1].message.content.text, "Friday");
    let fresh = store.open_composition(&pairing, None)?;
    assert!(fresh.content.text.is_empty());
    assert_ne!(fresh.revision, latest);
    Ok(())
}

#[test]
fn a_failed_queue_write_preserves_the_editor() -> TestResult {
    let root = tempfile::tempdir()?;
    let paths = layout(root.path())?;
    let mut store = LocalStore::open(&paths)?;
    let id = identity(1)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    let empty = store.open_composition(&pairing, None)?;
    let key = store.save_composition(&pairing, None, empty.revision, "Keep me".into(), None)?;
    let db = Connection::open(database_path(root.path()))?;
    db.execute_batch(
        "CREATE TRIGGER fail_write BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT, 'full'); END;",
    )?;
    assert!(
        store
            .enqueue_composition(&mut session, key, &[], &[])
            .is_err()
    );
    drop(store);
    let mut store = LocalStore::open(&paths)?;
    let restored = store.open_composition(&pairing, None)?;
    assert_eq!(restored.content.text, "Keep me");
    assert_eq!(restored.revision, key);
    assert!(
        store
            .restore_session(&pairing, &id, online(), 10)?
            .chat()?
            .snapshot()
            .chat
            .outbox
            .is_empty()
    );
    Ok(())
}
