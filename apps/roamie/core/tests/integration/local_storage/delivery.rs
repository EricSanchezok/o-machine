// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{LocalStore, TestResult, database_path, identity, input, layout, online, register};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        delivery::MessageDeliveryState,
        identifiers::{LocalAttachmentId, LocalMessageId},
    },
    storage::{StagedAttachment, StorageError},
};
use proto::BlobId;
use rusqlite::Connection;
use std::{env, process::Command};

#[test]
fn abrupt_exit_preserves_order_and_exact_retry() -> TestResult {
    // Only the isolated child has this sentinel, and it exits without running destructors.
    if env::var_os("OMACHINE_ROAMIE_TEST_CHILD").as_deref() == Some(env::current_dir()?.as_os_str())
    {
        let id = identity(1)?;
        let mut store = LocalStore::open(&layout(&env::current_dir()?)?)?;
        let pairing = register(&mut store, &id)?;
        let mut session = store.restore_session(&pairing, &id, online(), 10)?;
        for value in [u128::MAX, 3] {
            let draft = input(LocalMessageId::new(value)?);
            store.transition(&mut session, |chat| chat.enqueue_message(draft, &id))?;
        }
        store.transition(&mut session, |chat| {
            chat.prepare_delivery(LocalMessageId::new(u128::MAX)?, &id)
        })?;
        std::process::exit(23);
    }
    let root = tempfile::tempdir()?;
    let status = Command::new(env::current_exe()?)
        .current_dir(root.path())
        .env("OMACHINE_ROAMIE_TEST_CHILD", root.path().canonicalize()?)
        .args([
            "--exact",
            "local_storage::delivery::abrupt_exit_preserves_order_and_exact_retry",
        ])
        .status()?;
    assert_eq!(status.code(), Some(23));
    assert!(
        database_path(root.path())
            .with_extension("sqlite3-wal")
            .exists()
    );
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let pairing = store.pairings()?.pop().ok_or("pairing lost")?;
    let first = identity(1)?;
    let id = first.successor(first.channel.clone())?;
    let mut session = store.restore_session(&pairing, &id, online(), 10)?;
    let pending = session.chat()?.snapshot().chat.outbox;
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].message.local_message_id.get(), u128::MAX);
    assert_eq!(pending[0].delivery, MessageDeliveryState::OutcomeUnknown);
    assert_eq!(pending[1].message.local_message_id.get(), 3);
    assert_eq!(pending[1].delivery, MessageDeliveryState::Queued);
    let retry = store.transition(&mut session, |chat| {
        chat.prepare_delivery(pending[0].message.local_message_id, &id)
    })?;
    assert_eq!(retry.attempt.attempt_number.get(), 2);
    let proto::wire::DataClientFrame::Send {
        idempotency_key,
        parts,
        priority,
        ..
    } = retry.frame
    else {
        return Err("missing retry frame".into());
    };
    assert_eq!(
        idempotency_key,
        LocalMessageId::new(u128::MAX)?.idempotency_key()
    );
    assert_eq!(priority, proto::Priority::High);
    assert_eq!(parts, vec![proto::event::Part::text("offline from mobile")]);
    Ok(())
}

#[test]
fn competing_writers_and_aborted_attempts_cannot_publish_a_frame() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let mut foreground = LocalStore::open(&dirs)?;
    let mut extension = LocalStore::open(&dirs)?;
    let id = identity(1)?;
    let pairing = register(&mut foreground, &id)?;
    let mut stale = extension.restore_session(&pairing, &id, online(), 10)?;
    let mut session = foreground.restore_session(&pairing, &id, online(), 10)?;
    let local = LocalMessageId::new(1)?;
    foreground.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    assert_eq!(
        extension.transition(&mut stale, |chat| chat
            .enqueue_message(input(LocalMessageId::new(2)?), &id)),
        Err(StorageError::ReloadRequired)
    );
    assert!(stale.chat().is_err());

    let faults = Connection::open(database_path(root.path()))?;
    faults.execute_batch(
        "CREATE TRIGGER fail_attempt BEFORE UPDATE ON outbox
        BEGIN SELECT RAISE(ABORT,'private trigger payload'); END;",
    )?;
    let error = foreground
        .transition(&mut session, |chat| chat.prepare_delivery(local, &id))
        .err()
        .ok_or("attempt leaked")?;
    assert!(!format!("{error:?} {error}").contains("private"));
    assert!(session.chat().is_err());
    let restored = extension.restore_session(&pairing, &id, online(), 10)?;
    let pending = restored.chat()?.snapshot().chat.outbox;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].attempts, 0);
    assert_eq!(pending[0].delivery, MessageDeliveryState::Queued);
    Ok(())
}

#[test]
fn staged_content_survives_eviction_and_is_released_only_with_the_intent() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let mut store = LocalStore::open(&dirs)?;
    let id = identity(1)?;
    let pairing = register(&mut store, &id)?;
    let mut session = store.restore_session(&pairing, &id, online(), 5)?;
    let local = LocalMessageId::new(12)?;
    let attachment_id = LocalAttachmentId::new(u128::MAX)?;
    let mut draft = input(local);
    draft
        .draft
        .attachments
        .push(MessageAttachment::Staged { attachment_id });
    let media = StagedAttachment {
        local_message_id: local,
        attachment_id,
        mime: "audio/aac".into(),
        name: Some("voice.aac".into()),
        content: vec![1, 2, 3],
    };
    assert_eq!(
        store.transition(&mut session, |chat| chat
            .enqueue_message(draft.clone(), &id)),
        Err(StorageError::Domain(RoamieError::InvalidAttachment))
    );
    let mut session = store.restore_session(&pairing, &id, online(), 5)?;
    assert_eq!(session.chat()?.outbox_entries().len(), 0);
    store.transition_with_media(&mut session, &[media], |chat| {
        chat.enqueue_message(draft, &id)
    })?;
    let first = BlobId::new("blob:first")?;
    let second = BlobId::new("blob:second")?;
    store.cache_media(&pairing, &first, b"aaa", 4)?;
    store.cache_media(&pairing, &second, b"bb", 4)?;
    assert_eq!(store.cached_media(&pairing, &first)?, None);
    assert_eq!(store.cached_media(&pairing, &second)?, Some(b"bb".to_vec()));
    assert_eq!(store.clear_media_cache(&pairing)?, 1);
    drop(store);
    let mut store = LocalStore::open(&dirs)?;
    let audio = store
        .staged_attachment(&pairing, local, attachment_id)?
        .ok_or("missing voice")?;
    assert_eq!(audio.content, [1, 2, 3]);
    let next = id.successor(id.channel.clone())?;
    let mut session = store.restore_session(&pairing, &next, online(), 5)?;
    let uploaded = UploadedBlob {
        blob_id: first,
        mime: audio.mime,
        name: audio.name,
    };
    store.transition(&mut session, |chat| {
        chat.attach_uploaded_blob(local, attachment_id, uploaded, &next)
    })?;
    assert!(
        store
            .staged_attachment(&pairing, local, attachment_id)?
            .is_none()
    );
    let mut restored = store.restore_session(&pairing, &next, online(), 5)?;
    store.transition(&mut restored, |chat| chat.prepare_delivery(local, &next))?;
    Ok(())
}

#[test]
fn malformed_media_never_enters_the_transition_or_interrupts_capture() -> TestResult {
    use o_machine_roamie_core::contract::voice::{VoiceInputFormat, VoiceInteractionMode};

    let root = tempfile::tempdir()?;
    let mut store = LocalStore::open(&layout(root.path())?)?;
    let id = identity(1)?;
    let pairing = register(&mut store, &id)?;
    let mut environment = online();
    environment.device.voice.microphone_permitted = true;
    environment.planes.control = true;
    let mut session = store.restore_session(&pairing, &id, environment, 10)?;
    store.transition(&mut session, |chat| {
        chat.start_voice_capture(
            VoiceInteractionMode::PushToTalk,
            VoiceInputFormat::AudioMessage,
            &id,
        )
    })?;
    let before = session.chat()?.snapshot();
    let local = LocalMessageId::new(91)?;
    let attachment_id = LocalAttachmentId::new(2)?;
    let bytes = |mime: &str, content: Vec<u8>| StagedAttachment {
        local_message_id: local,
        attachment_id,
        mime: mime.into(),
        name: None,
        content,
    };
    for (media, error) in [
        (
            vec![bytes("audio/aac", vec![])],
            StorageError::Domain(RoamieError::InvalidAttachment),
        ),
        (
            vec![bytes("  ", vec![1])],
            StorageError::Domain(RoamieError::InvalidAttachment),
        ),
        (
            vec![bytes("audio", vec![1])],
            StorageError::Domain(RoamieError::InvalidAttachment),
        ),
        (
            vec![bytes("audio/*", vec![1])],
            StorageError::Domain(RoamieError::InvalidAttachment),
        ),
        (
            vec![bytes("audio/aac", vec![1]), bytes("audio/aac", vec![2])],
            StorageError::Domain(RoamieError::InvalidAttachment),
        ),
        (
            vec![bytes(
                "audio/aac",
                vec![0; proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES + 1],
            )],
            StorageError::MediaTooLarge,
        ),
    ] {
        let mut invoked = false;
        let mut draft = input(local);
        draft
            .draft
            .attachments
            .push(MessageAttachment::Staged { attachment_id });
        let result = store.transition_with_media(&mut session, &media, |chat| {
            invoked = true;
            chat.enqueue_message(draft, &id)
        });
        assert_eq!(result, Err(error));
        assert!(!invoked);
        assert_eq!(session.chat()?.snapshot(), before);
    }
    store.transition(&mut session, |chat| chat.enqueue_message(input(local), &id))?;
    assert_eq!(session.chat()?.outbox_entries().len(), 1);
    Ok(())
}
