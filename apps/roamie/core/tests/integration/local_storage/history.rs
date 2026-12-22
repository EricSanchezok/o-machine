// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, database_path, identity, input, layout, online, register};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        bot::BotActivity,
        identifiers::{ChannelEventId, LocalMessageId},
        machine::SessionId,
        voice::VoiceInputFormat,
    },
    storage::{Preferences, StorageError},
};
use proto::{
    event::{Event, EventKind, EventStream, Part},
    wire::DataServerFrame,
};
use rusqlite::Connection;

fn event(id: &SessionId, number: u64, local: Option<LocalMessageId>) -> Event {
    Event {
        id: number,
        stream: EventStream::Channel(id.channel.source_id.clone()),
        source: None,
        kind: EventKind::User {
            parts: vec![Part::text("offline from mobile")],
        },
        interrupted: false,
        idempotency_key: local.map(LocalMessageId::idempotency_key),
        reply_to: None,
        created_at: 42,
    }
}

#[test]
fn rollback_keeps_the_cursor_queue_and_page_together() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let local = LocalMessageId::new(1)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    store.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    store.transition(&mut session, |chat| chat.prepare_delivery(local, &id))?;
    store.transition(&mut session, |chat| {
        chat.apply_data_frame(
            DataServerFrame::Ack {
                idempotency_key: local.idempotency_key(),
                event_id: 4,
            },
            &id,
        )
    })?;
    let faults = Connection::open(database_path(root.path()))?;
    faults.execute_batch(
        "CREATE TRIGGER fail_retirement BEFORE DELETE ON outbox
        BEGIN SELECT RAISE(ABORT, 'reject retirement'); END;",
    )?;
    let page = vec![event(&id, 2, None), event(&id, 4, Some(local))];
    assert!(
        store
            .commit_history_page(&mut session, None, page.clone(), false, &id)
            .is_err()
    );
    assert_eq!(
        session
            .chat()?
            .history_progress()
            .last_synchronized_event_id,
        None
    );
    assert_eq!(session.chat()?.messages().len(), 0);
    let reloaded = store.restore_session(&pairing, &id, online(), 10)?;
    assert_eq!(reloaded.chat()?.outbox_entries().len(), 1);
    assert!(store.history(&pairing, None, 10)?.messages.is_empty());
    faults.execute_batch("DROP TRIGGER fail_retirement")?;
    store.commit_history_page(&mut session, None, page, false, &id)?;
    let restored = store.restore_session(&pairing, &id, online(), 10)?;
    assert_eq!(restored.chat()?.messages().len(), 2);
    assert_eq!(
        restored
            .chat()?
            .history_progress()
            .last_synchronized_event_id,
        Some(ChannelEventId::new(4)?)
    );
    assert_eq!(restored.chat()?.outbox_entries().len(), 0);
    Ok(())
}

#[test]
fn live_echo_survives_restart_without_advancing_the_cursor_or_duplicating_replay() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let local = LocalMessageId::new(42)?;
    let mut session = store.restore_session(&pairing, &id, online(), 1)?;
    store.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    store.transition(&mut session, |chat| chat.prepare_delivery(local, &id))?;
    let echo = event(&id, 9, Some(local));
    for frame in [
        DataServerFrame::Event {
            event: echo.clone(),
        },
        DataServerFrame::Ack {
            idempotency_key: local.idempotency_key(),
            event_id: 9,
        },
    ] {
        store.transition(&mut session, |chat| chat.apply_data_frame(frame, &id))?;
    }
    drop(store);
    let mut store = LocalStore::open(&dirs)?;
    let next = id.successor(id.channel.clone())?;
    let mut session = store.restore_session(&pairing, &next, online(), 1)?;
    assert!(store.history(&pairing, None, 10)?.messages.is_empty());
    assert_eq!(session.chat()?.messages().len(), 1);
    assert_eq!(session.chat()?.outbox_entries().len(), 0);
    assert_eq!(
        session
            .chat()?
            .history_progress()
            .last_synchronized_event_id,
        None
    );
    assert_eq!(
        store.commit_history_page(
            &mut session,
            None,
            vec![event(&next, 11, None)],
            false,
            &next
        ),
        Err(StorageError::Domain(RoamieError::InvalidHistoryPage))
    );
    let page = vec![event(&next, 2, None), echo, event(&next, 11, None)];
    store.commit_history_page(&mut session, None, page, false, &next)?;
    assert_eq!(session.chat()?.messages().len(), 3);
    let mut narrow = store.restore_session(&pairing, &next, online(), 1)?;
    assert_eq!(narrow.chat()?.messages().len(), 1);
    assert_eq!(
        store.transition(&mut narrow, |chat| chat
            .enqueue_message(input(local), &next)),
        Err(StorageError::Domain(RoamieError::DuplicateMessage))
    );
    Ok(())
}

#[test]
fn full_width_pagination_and_machine_scopes_are_independent() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let other_id = identity(2)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let other = register(&mut store, &other_id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 2)?;
    let ids = [1, u64::MAX / 2, u64::MAX / 2 + 1, u64::MAX];
    let events = ids.map(|number| event(&id, number, None)).to_vec();
    store.commit_history_page(&mut session, None, events, false, &id)?;
    let mut restored = store.restore_session(&pairing, &id, online(), 2)?;
    let newest = restored.chat()?.history_progress();
    let cursor = newest.earlier_page.ok_or("missing paging boundary")?;
    assert_eq!(cursor.before, Some(ChannelEventId::new(ids[2])?));
    let older = store.history(&pairing, cursor.before, 2)?;
    assert!(!older.has_earlier);
    store.transition(&mut restored, |chat| {
        chat.hydrate_cached_history(older, &id)
    })?;
    assert!(restored.chat()?.history_progress().earlier_page.is_none());
    assert!(store.history(&pairing, None, 3)?.has_earlier);
    assert!(!store.history(&pairing, None, 4)?.has_earlier);
    assert_eq!(
        restored
            .chat()?
            .messages()
            .map(|message| message.event_id.get())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        restored
            .chat()?
            .history_progress()
            .last_synchronized_event_id,
        Some(ChannelEventId::new(u64::MAX)?)
    );
    assert!(store.history(&other, None, 2)?.messages.is_empty());
    assert!(matches!(
        store.restore_session(&other, &id, online(), 10),
        Err(StorageError::Domain(RoamieError::ChannelMismatch))
    ));
    assert!(matches!(
        store.history(&pairing, None, 0),
        Err(StorageError::InvalidWindow)
    ));

    let prefs = Preferences {
        voice_input_format: VoiceInputFormat::Dictation,
    };
    store.set_preferences(&pairing, prefs)?;
    let activity: BotActivity = serde_json::from_str(
        r#"{"bot_id":"bot:1","name":"Search","status":"running","updated_at_ms":1}"#,
    )?;
    store.replace_bot_activity(&pairing, std::slice::from_ref(&activity))?;
    drop(store);
    let store = LocalStore::open(&dirs)?;
    assert_eq!(store.preferences(&pairing)?, Some(prefs));
    assert_eq!(store.bot_activity(&pairing)?, [activity]);
    assert_eq!(store.preferences(&other)?, None);
    assert!(store.bot_activity(&other)?.is_empty());
    Ok(())
}

#[test]
fn late_ack_retires_a_synchronized_echo_outside_the_restored_window() -> TestResult {
    let root = tempfile::tempdir()?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = register(&mut store, &id)?;
    let local = LocalMessageId::new(42)?;
    let mut session = store.restore_session(&pairing, &id, online(), 1)?;
    store.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    store.transition(&mut session, |chat| chat.prepare_delivery(local, &id))?;
    let page = vec![
        event(&id, 3, Some(local)),
        event(&id, 7, None),
        event(&id, 9, None),
    ];
    store.commit_history_page(&mut session, None, page, false, &id)?;
    let next = id.successor(id.channel.clone())?;
    let mut restored = store.restore_session(&pairing, &next, online(), 1)?;
    store.transition(&mut restored, |chat| {
        chat.apply_data_frame(
            DataServerFrame::Ack {
                idempotency_key: local.idempotency_key(),
                event_id: 3,
            },
            &next,
        )
    })?;
    assert_eq!(restored.chat()?.outbox_entries().len(), 0);
    let before = restored.chat()?.history_progress().oldest_loaded_event_id;
    assert_eq!(before, Some(ChannelEventId::new(9)?));
    assert_eq!(
        store.history(&pairing, before, 1)?.messages[0]
            .event_id
            .get(),
        7
    );
    let restored = store.restore_session(&pairing, &next, online(), 1)?;
    assert_eq!(restored.chat()?.outbox_entries().len(), 0);
    Ok(())
}

#[test]
fn missing_observed_row_blocks_recovery_even_outside_the_window() -> TestResult {
    let root = tempfile::tempdir()?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = register(&mut store, &id)?;
    let local = LocalMessageId::new(7)?;
    let mut session = store.restore_session(&pairing, &id, online(), 1)?;
    store.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    store.transition(&mut session, |chat| chat.prepare_delivery(local, &id))?;
    let page = vec![event(&id, 1, Some(local)), event(&id, 2, None)];
    store.commit_history_page(&mut session, None, page, false, &id)?;
    let faults = Connection::open(database_path(root.path()))?;
    faults.execute("DELETE FROM history WHERE local_id IS NOT NULL", [])?;
    assert!(matches!(
        store.restore_session(&pairing, &id, online(), 1),
        Err(StorageError::Corrupt)
    ));
    Ok(())
}
