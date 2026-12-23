// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        chat::MessageReference,
        delivery::{DeliveryFailure, MessageDeliveryState},
        identifiers::{ChannelEventId, LocalAttachmentId, LocalMessageId},
    },
};
use proto::{BlobId, Priority, SourceId, event::Part, wire::DataClientFrame};

use super::fixtures::{TestResult, ack, echo, live, online, replay, send, session};

#[test]
fn empty_duplicate_and_cross_channel_messages_are_atomic_rejections() -> TestResult {
    let (mut chat, id) = session()?;
    let local_id = LocalMessageId::new(1)?;
    let before = chat.snapshot();
    assert_eq!(
        chat.enqueue_message(send(local_id, "  \n"), &id),
        Err(RoamieError::EmptyMessage)
    );
    let mut draft = send(local_id, "hello");
    let mut sibling = id.channel.clone();
    sibling.source_id = SourceId::new("desktop:home")?;
    draft.reply_to = Some(MessageReference {
        channel: sibling,
        event_id: ChannelEventId::new(5)?,
    });
    assert_eq!(
        chat.enqueue_message(draft, &id),
        Err(RoamieError::ChannelMismatch)
    );
    assert_eq!(chat.snapshot(), before);
    chat.enqueue_message(send(local_id, "first"), &id)?;
    let queued = chat.snapshot();
    assert_eq!(
        chat.enqueue_message(send(local_id, "second"), &id),
        Err(RoamieError::DuplicateMessage)
    );
    assert_eq!(chat.snapshot(), queued);
    Ok(())
}

#[test]
fn resolving_attachments_freezes_the_wire_payload_across_retries() -> TestResult {
    let (mut chat, id) = session()?;
    let local_id = LocalMessageId::new(2)?;
    let attachment_id = LocalAttachmentId::new(7)?;
    let mut input = send(local_id, "caption");
    input.reply_to = Some(MessageReference {
        channel: id.channel.clone(),
        event_id: ChannelEventId::new(3)?,
    });
    input
        .draft
        .attachments
        .push(MessageAttachment::Staged { attachment_id });
    let mut invalid = input.clone();
    invalid
        .draft
        .attachments
        .push(MessageAttachment::Staged { attachment_id });
    assert_eq!(
        chat.enqueue_message(invalid, &id),
        Err(RoamieError::InvalidAttachment)
    );
    chat.enqueue_message(input, &id)?;
    let queued = chat.snapshot();
    assert_eq!(
        chat.prepare_delivery(local_id, &id),
        Err(RoamieError::InvalidAttachment)
    );
    assert_eq!(chat.snapshot(), queued);
    let blob = UploadedBlob {
        blob_id: BlobId::new("blob:1")?,
        mime: "image/png".into(),
        name: Some("private.png".into()),
    };
    chat.attach_uploaded_blob(local_id, attachment_id, blob.clone(), &id)?;
    let first = chat.prepare_delivery(local_id, &id)?;
    assert_eq!(
        first.frame,
        DataClientFrame::Send {
            idempotency_key: local_id.idempotency_key(),
            priority: Priority::High,
            parts: vec![
                Part::text("caption"),
                Part::blob(blob.blob_id.clone(), "image/png", blob.name.clone())
            ],
            reply_to: Some(3),
            meta: proto::Map::new(),
        }
    );
    assert_eq!(
        chat.prepare_delivery(local_id, &id),
        Err(RoamieError::InvalidTransition)
    );
    chat.record_delivery_failure(&first.attempt, DeliveryFailure::OutcomeUnknown)?;
    assert_eq!(
        chat.discard_unsent_message(local_id, &id),
        Err(RoamieError::InvalidTransition)
    );
    assert_eq!(
        chat.attach_uploaded_blob(local_id, attachment_id, blob, &id),
        Err(RoamieError::InvalidTransition)
    );
    let retry = chat.prepare_delivery(local_id, &id)?;
    assert_eq!(retry.frame, first.frame);
    assert_eq!(retry.attempt.attempt_number.get(), 2);
    assert_eq!(
        chat.record_delivery_failure(&first.attempt, DeliveryFailure::Rejected),
        Err(RoamieError::StaleOperation)
    );
    chat.apply_data_frame(ack(local_id, 4), &id)?;
    assert_eq!(
        chat.record_delivery_failure(&retry.attempt, DeliveryFailure::Rejected),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(
        chat.discard_unsent_message(local_id, &id),
        Err(RoamieError::InvalidTransition)
    );
    Ok(())
}

#[test]
fn queued_items_stay_in_creation_order_and_can_be_cancelled_before_send() -> TestResult {
    let (mut chat, id) = session()?;
    for key in [9, 3, 4] {
        chat.enqueue_message(send(LocalMessageId::new(key)?, "same"), &id)?;
    }
    chat.discard_unsent_message(LocalMessageId::new(3)?, &id)?;
    let pending: Vec<_> = chat
        .snapshot()
        .chat
        .visible_pending_messages()
        .map(|entry| entry.message.local_message_id.get())
        .collect();
    assert_eq!(pending, [9, 4]);
    Ok(())
}

#[test]
fn replayed_input_without_ack_is_visible_once_and_can_be_reconciled() -> TestResult {
    let (mut chat, id) = session()?;
    let local_id = LocalMessageId::new(15)?;
    chat.enqueue_message(send(local_id, "text"), &id)?;
    let first = chat.prepare_delivery(local_id, &id)?;
    let next = id.successor(id.channel.clone())?;
    chat.reconnect(next.clone(), online())?;
    assert_eq!(
        chat.record_delivery_failure(&first.attempt, DeliveryFailure::Rejected),
        Err(RoamieError::StaleSession)
    );
    let event = echo(&next, 51, local_id);
    chat.apply_data_frame(replay(vec![event.clone()]), &next)?;
    let snapshot = chat.snapshot().chat;
    assert_eq!(snapshot.messages.len(), 1);
    assert_eq!(snapshot.visible_pending_messages().count(), 0);
    assert_eq!(
        snapshot.outbox[0].delivery,
        MessageDeliveryState::OutcomeUnknown
    );
    assert_eq!(chat.prepare_delivery(local_id, &next)?.frame, first.frame);
    chat.apply_data_frame(ack(local_id, 51), &next)?;
    let confirmed = chat.snapshot();
    assert!(confirmed.chat.outbox.is_empty());
    chat.apply_data_frame(live(event), &next)?;
    chat.apply_data_frame(ack(local_id, 51), &next)?;
    assert_eq!(chat.snapshot(), confirmed);
    assert_eq!(
        chat.enqueue_message(send(local_id, "again"), &next),
        Err(RoamieError::DuplicateMessage)
    );
    Ok(())
}

#[test]
fn all_ack_live_and_replay_permutations_converge_without_duplicates() -> TestResult {
    let local_id = LocalMessageId::new(33)?;
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let (mut chat, id) = session()?;
        chat.enqueue_message(send(local_id, "private input"), &id)?;
        chat.prepare_delivery(local_id, &id)?;
        let user = echo(&id, 77, local_id);
        let frames = [ack(local_id, 77), live(user.clone()), replay(vec![user])];
        for position in order {
            let frame = &frames[position];
            chat.apply_data_frame(frame.clone(), &id)?;
            let current = chat.snapshot();
            assert_eq!(
                current.chat.visible_pending_messages().count() + current.chat.messages.len(),
                1
            );
            chat.apply_data_frame(frame.clone(), &id)?;
            assert_eq!(chat.snapshot(), current);
        }
        let result = chat.snapshot().chat;
        assert!(result.outbox.is_empty());
        assert_eq!(result.messages[0].local_message_id, Some(local_id));
        assert_eq!(result.history.last_synchronized_event_id, None);
    }
    Ok(())
}

#[test]
fn conflicting_receipts_never_reassign_an_event_or_local_id() -> TestResult {
    let (mut chat, id) = session()?;
    let first = LocalMessageId::new(3)?;
    let second = LocalMessageId::new(4)?;
    for message in [first, second] {
        chat.enqueue_message(send(message, "hello"), &id)?;
        chat.prepare_delivery(message, &id)?;
    }
    chat.apply_data_frame(ack(first, 9), &id)?;
    let snapshot = chat.snapshot();
    for invalid in [
        ack(second, 9),
        ack(first, 10),
        live(echo(&id, 9, second)),
        live(echo(&id, 10, first)),
    ] {
        assert_eq!(
            chat.apply_data_frame(invalid, &id),
            Err(RoamieError::ConflictingEvent)
        );
        assert_eq!(chat.snapshot(), snapshot);
    }
    Ok(())
}

#[test]
fn definitive_refusal_stops_automatic_retry_and_allows_explicit_discard() -> TestResult {
    let (mut chat, id) = session()?;
    let local_id = LocalMessageId::new(7)?;
    chat.enqueue_message(send(local_id, "message"), &id)?;
    let delivery = chat.prepare_delivery(local_id, &id)?;
    chat.record_delivery_failure(&delivery.attempt, DeliveryFailure::Rejected)?;
    assert_eq!(
        chat.prepare_delivery(local_id, &id),
        Err(RoamieError::InvalidTransition)
    );
    assert_eq!(
        chat.snapshot().chat.outbox[0].delivery,
        MessageDeliveryState::Rejected
    );
    chat.discard_unsent_message(local_id, &id)?;
    assert!(chat.recovery_state().outbox.is_empty());
    Ok(())
}

#[test]
fn a_new_attachment_limit_never_invalidates_a_previously_queued_delivery() -> TestResult {
    let (mut chat, id) = session()?;
    let local = LocalMessageId::new(92)?;
    let mut message = send(local, "before upgrade");
    let file = MessageAttachment::Uploaded {
        blob: UploadedBlob {
            blob_id: BlobId::from_content(b"sample"),
            mime: "text/plain".into(),
            name: None,
        },
    };
    message.draft.attachments = vec![file.clone(); 9];
    assert_eq!(
        chat.enqueue_message(message.clone(), &id),
        Err(RoamieError::InvalidAttachment)
    );
    message.draft.attachments.pop();
    chat.enqueue_message(message, &id)?;
    let mut state = chat.recovery_state();
    state.outbox[0].message.content.attachments.push(file);
    let next = id.successor(id.channel.clone())?;
    let recovered = o_machine_roamie_core::ChatSession::recover(state, next, online())?;
    assert_eq!(
        recovered.snapshot().chat.outbox[0]
            .message
            .content
            .attachments
            .len(),
        9
    );
    Ok(())
}
