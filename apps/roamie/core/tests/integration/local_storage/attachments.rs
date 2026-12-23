// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, Pairing, TestResult, database_path, identity, layout, online, register};
use o_machine_roamie_core::{
    contract::{
        attachments::{AttachmentPage, AttachmentQuery},
        machine::SessionId,
    },
    storage::StorageError,
};
use proto::{
    BlobId,
    attachment::AttachmentCategory,
    event::{AssistantTurn, Event, EventKind, EventStream, Part},
};
use rusqlite::Connection;

fn message(id: &SessionId, number: u64, parts: Vec<Part>) -> Event {
    Event {
        id: number,
        stream: EventStream::Channel(id.channel.source_id.clone()),
        source: None,
        kind: EventKind::User { parts },
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at: 42,
    }
}

fn attachment(name: &str, mime: &str) -> Part {
    Part::blob(
        BlobId::from_content(b"same bytes"),
        mime,
        Some(name.to_owned()),
    )
}

fn read(
    store: &mut LocalStore,
    pairing: &Pairing,
    query: &AttachmentQuery,
    limit: usize,
) -> TestResult<AttachmentPage> {
    let Some(page) = store.index_and_read_attachments(pairing, query, limit)? else {
        return Err("unexpected pending backfill".into());
    };
    Ok(page)
}

#[test]
fn keyset_pages_preserve_duplicate_positions_and_search_only_the_containing_message() -> TestResult
{
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let sibling = register(&mut store, &identity(2)?)?;
    let mut session = store.restore_session(&pairing, &id, online(), 1)?;
    let mut older = message(&id, 4, vec![]);
    older.kind = EventKind::Assistant(AssistantTurn {
        parts: vec![attachment("Minutes.PDF", "application/pdf")],
        reasoning: vec![],
        calls: vec![],
    });
    let newest = message(
        &id,
        u64::MAX,
        vec![
            Part::text("云南 夏天 50%_"),
            attachment("Cover.PNG", "image/png"),
            Part::text("in July"),
            attachment("Cover.PNG", "image/png"),
            attachment("rain.wav", "audio/wav"),
        ],
    );
    store.commit_history_page(&mut session, None, vec![older, newest], false, &id)?;
    let session = store.restore_session(&pairing, &id, online(), 1)?;
    assert_eq!(session.chat()?.messages().len(), 1);
    let query = AttachmentQuery::default();
    let mut positions = vec![];
    let mut next = query.clone();
    for _ in 0..4 {
        let page = read(&mut store, &pairing, &next, 1)?;
        let item = page.items.first().ok_or("lost an attachment")?;
        positions.push((item.position.event_id.get(), item.position.part_index));
        next.after = page.next;
    }
    assert_eq!(
        positions,
        vec![(u64::MAX, 1), (u64::MAX, 3), (u64::MAX, 4), (4, 0)]
    );
    assert!(next.after.is_none());
    for (term, category, count) in [
        ("  云南 ", None, 3),
        ("50%_", None, 3),
        ("100%_", None, 0),
        ("JULY", Some(AttachmentCategory::Photo), 2),
        ("cover.png", None, 2),
        ("COVER", Some(AttachmentCategory::Other), 0),
        ("", Some(AttachmentCategory::Other), 1),
        ("minutes", Some(AttachmentCategory::Document), 1),
    ] {
        let filtered = AttachmentQuery {
            search: term.into(),
            category,
            after: None,
        };
        let page = read(&mut store, &pairing, &filtered, 10)?;
        assert_eq!(page.items.len(), count, "{term}");
        assert!(page.next.is_none());
    }
    assert!(read(&mut store, &sibling, &query, 10)?.items.is_empty());
    assert!(matches!(
        store.index_and_read_attachments(&pairing, &query, 0),
        Err(StorageError::InvalidWindow)
    ));
    assert!(matches!(
        store.index_and_read_attachments(
            &pairing,
            &AttachmentQuery {
                search: "x".repeat(257),
                ..query
            },
            1
        ),
        Err(StorageError::InvalidWindow)
    ));
    assert_eq!(session.chat()?.messages().len(), 1);
    Ok(())
}

#[test]
fn index_failure_rolls_back_the_page_and_cascade_removal_cannot_leak_into_a_new_pairing()
-> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 20)?;
    let page = vec![message(
        &id,
        30,
        vec![attachment("draft.md", "text/markdown")],
    )];
    let db = Connection::open(database_path(root.path()))?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON; CREATE TRIGGER fail_file BEFORE INSERT ON message_attachments
        BEGIN SELECT RAISE(ABORT, 'disk fault'); END;",
    )?;
    assert!(
        store
            .commit_history_page(&mut session, None, page.clone(), false, &id)
            .is_err()
    );
    assert!(store.history(&pairing, None, 10)?.messages.is_empty());
    assert!(
        read(&mut store, &pairing, &AttachmentQuery::default(), 10)?
            .items
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER fail_file")?;
    store.commit_history_page(&mut session, None, page, false, &id)?;
    assert_eq!(
        read(&mut store, &pairing, &AttachmentQuery::default(), 10)?
            .items
            .len(),
        1
    );
    db.execute("DELETE FROM pairings", [])?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM message_attachments", [], |row| row
            .get::<_, u32>(0))?,
        0
    );
    let next = register(&mut store, &id)?;
    assert!(matches!(
        store.index_and_read_attachments(&pairing, &AttachmentQuery::default(), 10),
        Err(StorageError::PairingRemoved)
    ));
    assert!(
        read(&mut store, &next, &AttachmentQuery::default(), 10)?
            .items
            .is_empty()
    );
    Ok(())
}

#[test]
fn v7_backfill_survives_restart_and_continues_past_the_live_window() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    let page = (1..=150)
        .map(|n| {
            message(
                &id,
                n,
                vec![attachment(&format!("page-{n}.txt"), "text/plain")],
            )
        })
        .collect();
    store.commit_history_page(&mut session, None, page, false, &id)?;
    drop(store);
    let db = Connection::open(database_path(root.path()))?;
    // Reconstruct the v7 database from a populated device. Remove every
    // post-v7 table before replaying the real forward-only migrations.
    db.execute_batch(
        "DROP TABLE answer_choices;
         DROP TABLE message_attachments;
         DROP TABLE attachment_sources;
         DROP TABLE attachment_backfill;
         PRAGMA user_version=7;",
    )?;
    let mut store = LocalStore::open(&dirs)?;
    let newest = read(&mut store, &pairing, &AttachmentQuery::default(), 10)?;
    assert_eq!(newest.items[0].position.event_id.get(), 150);
    let query = AttachmentQuery {
        search: "page-1.txt".into(),
        ..Default::default()
    };
    assert!(
        store
            .index_and_read_attachments(&pairing, &query, 10)?
            .is_none()
    );
    drop(store);
    let mut store = LocalStore::open(&dirs)?;
    let oldest = read(&mut store, &pairing, &query, 10)?;
    assert_eq!(oldest.items.len(), 1);
    assert_eq!(oldest.items[0].position.event_id.get(), 1);
    assert_eq!(
        db.query_row("SELECT count(*) FROM attachment_backfill", [], |row| row
            .get::<_, u32>(0))?,
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM message_attachments", [], |row| row
            .get::<_, u32>(0))?,
        150
    );
    Ok(())
}

#[test]
fn a_live_attachment_waits_for_the_confirmed_cursor_then_appears_once() -> TestResult {
    use o_machine_roamie_core::contract::{
        blob::{MessageAttachment, UploadedBlob},
        identifiers::LocalMessageId,
    };
    use proto::wire::DataServerFrame;
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    let local = LocalMessageId::new(42)?;
    let mut input = super::input(local);
    input.draft.attachments.push(MessageAttachment::Uploaded {
        blob: UploadedBlob {
            blob_id: BlobId::from_content(b"same bytes"),
            mime: "application/pdf".into(),
            name: Some("visit.pdf".into()),
        },
    });
    store.transition(&mut session, |chat| chat.enqueue_message(input, &id))?;
    store.transition(&mut session, |chat| chat.prepare_delivery(local, &id))?;
    let mut event = message(
        &id,
        9,
        vec![
            Part::text("offline from mobile"),
            attachment("visit.pdf", "application/pdf"),
        ],
    );
    event.idempotency_key = Some(local.idempotency_key());
    store.transition(&mut session, |chat| {
        chat.apply_data_frame(
            DataServerFrame::Event {
                event: event.clone(),
            },
            &id,
        )
    })?;
    let query = AttachmentQuery::default();
    assert!(read(&mut store, &pairing, &query, 10)?.items.is_empty());
    store.commit_history_page(&mut session, None, vec![event], false, &id)?;
    assert_eq!(read(&mut store, &pairing, &query, 10)?.items.len(), 1);
    Ok(())
}

#[test]
fn draft_reuse_resolves_only_matching_history_and_preserves_mixed_order_after_restart() -> TestResult
{
    use o_machine_roamie_core::{
        contract::{
            attachments::HistoryAttachment, blob::MessageAttachment, identifiers::LocalAttachmentId,
        },
        storage::StagedAttachment,
    };
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 1)?;
    let source = message(
        &id,
        15,
        vec![
            Part::text("specs"),
            attachment("test.pdf", "application/pdf"),
            attachment("ring.wav", "audio/wav"),
        ],
    );
    store.commit_history_page(&mut session, None, vec![source], false, &id)?;
    let page = read(&mut store, &pairing, &AttachmentQuery::default(), 10)?;
    let mut selected = page
        .items
        .iter()
        .zip([0, 2])
        .map(|(item, draft_index)| HistoryAttachment {
            draft_index,
            position: item.position,
            blob_id: item.blob.blob_id.clone(),
        })
        .collect::<Vec<_>>();
    let revision = store.open_composition(&pairing, None)?.revision;
    let file = StagedAttachment {
        local_message_id: revision,
        attachment_id: LocalAttachmentId::new(99)?,
        mime: "text/plain".into(),
        name: Some("local.txt".into()),
        content: b"new".to_vec(),
    };
    let staged = std::slice::from_ref(&file);
    let mut forged = selected[0].clone();
    forged.blob_id = BlobId::from_content(b"other");
    assert!(
        store
            .enqueue_composition(&mut session, revision, staged, &[forged])
            .is_err()
    );
    let mut text = selected[0].clone();
    text.position.part_index = 0;
    assert!(
        store
            .enqueue_composition(&mut session, revision, staged, &[text])
            .is_err()
    );
    selected.reverse();
    assert!(
        store
            .enqueue_composition(&mut session, revision, staged, &selected)
            .is_err()
    );
    selected.reverse();
    assert_eq!(session.chat()?.outbox_entries().len(), 0);
    let other_id = identity(2)?;
    let other = register(&mut store, &other_id)?;
    let mut sibling = store.restore_session(&other, &other_id, online(), 1)?;
    let other_draft = store.open_composition(&other, None)?;
    assert!(
        store
            .enqueue_composition(&mut sibling, other_draft.revision, &[], &selected[..1])
            .is_err()
    );
    store.enqueue_composition(&mut session, revision, staged, &selected)?;
    drop(store);
    let mut store = LocalStore::open(&dirs)?;
    let restored = store.restore_session(&pairing, &id, online(), 1)?;
    let entry = restored
        .chat()?
        .outbox_entries()
        .next()
        .ok_or("missing draft")?;
    assert!(
        entry.message.content.attachments
            == vec![
                MessageAttachment::Uploaded {
                    blob: page.items[0].blob.clone()
                },
                MessageAttachment::Staged {
                    attachment_id: file.attachment_id
                },
                MessageAttachment::Uploaded {
                    blob: page.items[1].blob.clone()
                },
            ]
    );
    Ok(())
}

#[test]
fn a_draft_limits_local_and_history_attachments_together_without_consuming_the_revision()
-> TestResult {
    use o_machine_roamie_core::{
        RoamieError,
        contract::{attachments::HistoryAttachment, identifiers::LocalAttachmentId},
        storage::StagedAttachment,
    };
    let root = tempfile::tempdir()?;
    let id = identity(1)?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    let event = message(&id, 15, vec![attachment("brief.pdf", "application/pdf")]);
    store.commit_history_page(&mut session, None, vec![event], false, &id)?;
    let page = read(&mut store, &pairing, &AttachmentQuery::default(), 1)?;
    let item = &page.items[0];
    let revision = store.open_composition(&pairing, None)?.revision;
    let files = (1..=9)
        .map(|number| {
            Ok(StagedAttachment {
                local_message_id: revision,
                attachment_id: LocalAttachmentId::new(number)?,
                mime: "text/plain".into(),
                name: Some(format!("{number}.txt")),
                content: vec![42],
            })
        })
        .collect::<TestResult<Vec<_>>>()?;
    let history = [HistoryAttachment {
        draft_index: 0,
        position: item.position,
        blob_id: item.blob.blob_id.clone(),
    }];
    for (uploads, references) in [(&files[..], &[][..]), (&files[..8], &history[..])] {
        assert!(matches!(
            store.enqueue_composition(&mut session, revision, uploads, references),
            Err(StorageError::Domain(RoamieError::InvalidAttachment))
        ));
        assert_eq!(session.chat()?.outbox_entries().len(), 0);
        assert_eq!(store.open_composition(&pairing, None)?.revision, revision);
    }
    store.enqueue_composition(&mut session, revision, &files[..7], &history)?;
    assert_eq!(session.chat()?.outbox_entries().len(), 1);
    Ok(())
}
