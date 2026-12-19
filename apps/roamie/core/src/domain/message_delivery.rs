// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Prepare repeatable wire sends. A local receipt, an Ack and an observed User event are separate facts.

use std::{collections::BTreeSet, num::NonZeroU32};

use proto::{Priority, event::Part, wire::DataClientFrame};

use super::ChatSession;
use crate::{
    Result, RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        chat::{MessageDraft, SendMessageInput},
        delivery::{
            DeliveryAttempt, DeliveryFailure, MessageDeliveryState, MessageEnqueueReceipt,
            OutboxEntry, OutgoingMessage, PreparedDelivery,
        },
        identifiers::{ChannelEventId, LocalAttachmentId, LocalMessageId},
        machine::SessionId,
    },
};

impl MessageDraft {
    pub(super) fn validate_submission(&self) -> Result<()> {
        if self.text.trim().is_empty() && self.attachments.is_empty() {
            return Err(RoamieError::EmptyMessage);
        }
        let mut staged = BTreeSet::new();
        for attachment in &self.attachments {
            match attachment {
                MessageAttachment::Staged { attachment_id } if !staged.insert(attachment_id) => {
                    return Err(RoamieError::InvalidAttachment);
                }
                MessageAttachment::Uploaded { blob } if blob.mime.trim().is_empty() => {
                    return Err(RoamieError::InvalidAttachment);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl ChatSession {
    /// Accept a message into this projection. The storage adapter owns the durable enqueue transaction.
    pub fn enqueue_message(
        &mut self,
        input: SendMessageInput,
        session_id: &SessionId,
    ) -> Result<MessageEnqueueReceipt> {
        self.require_current(session_id)?;
        self.environment.require_writable_channel()?;
        let SendMessageInput {
            local_message_id,
            draft,
            reply_to,
        } = input;
        if self.outbox.contains_key(&local_message_id)
            || self.local_events.contains_key(&local_message_id)
        {
            return Err(RoamieError::DuplicateMessage);
        }
        if reply_to
            .as_ref()
            .is_some_and(|target| target.channel != session_id.channel)
        {
            return Err(RoamieError::ChannelMismatch);
        }
        draft.validate_submission()?;
        self.outbox.insert(
            local_message_id,
            OutboxEntry {
                message: OutgoingMessage {
                    local_message_id,
                    content: draft,
                    reply_to: reply_to.map(|target| target.event_id),
                },
                delivery: MessageDeliveryState::Queued,
                attempts: 0,
                observed_event_id: None,
            },
        );
        self.changed();
        Ok(MessageEnqueueReceipt {
            session_id: session_id.clone(),
            local_message_id,
        })
    }

    /// Resolve a staged attachment exactly once before the first send.
    pub fn attach_uploaded_blob(
        &mut self,
        message_id: LocalMessageId,
        attachment_id: LocalAttachmentId,
        blob: UploadedBlob,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        if blob.mime.trim().is_empty() {
            return Err(RoamieError::InvalidAttachment);
        }
        let entry = self
            .outbox
            .get_mut(&message_id)
            .ok_or(RoamieError::MessageNotFound)?;
        if entry.delivery != MessageDeliveryState::Queued {
            return Err(RoamieError::InvalidTransition);
        }
        let slot = entry.message.content.attachments.iter_mut()
            .find(|attachment| {
                matches!(
                    attachment,
                    MessageAttachment::Staged { attachment_id: staged_id } if *staged_id == attachment_id
                )
            })
            .ok_or(RoamieError::InvalidAttachment)?;
        *slot = MessageAttachment::Uploaded { blob };
        self.changed();
        Ok(())
    }

    /// Only a queued or definitively refused message can be discarded. Uncertain sends
    /// may already be in the cloud and must retain their original retry identity.
    pub fn discard_unsent_message(
        &mut self,
        message_id: LocalMessageId,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        let entry = self
            .outbox
            .get(&message_id)
            .ok_or(RoamieError::MessageNotFound)?;
        if !matches!(
            entry.delivery,
            MessageDeliveryState::Queued | MessageDeliveryState::Rejected
        ) || entry.observed_event_id.is_some()
        {
            return Err(RoamieError::InvalidTransition);
        }
        self.outbox.shift_remove(&message_id);
        self.stop_waiting_for(message_id);
        self.changed();
        Ok(())
    }

    /// The same immutable payload and key are used on every transport attempt.
    pub fn prepare_delivery(
        &mut self,
        message_id: LocalMessageId,
        session_id: &SessionId,
    ) -> Result<PreparedDelivery> {
        self.require_current(session_id)?;
        self.environment.require_delivery_connection()?;
        let entry = self
            .outbox
            .get_mut(&message_id)
            .ok_or(RoamieError::MessageNotFound)?;
        if !matches!(
            entry.delivery,
            MessageDeliveryState::Queued | MessageDeliveryState::OutcomeUnknown
        ) {
            return Err(RoamieError::InvalidTransition);
        }
        let draft = &entry.message.content;
        let mut parts = Vec::with_capacity(1 + draft.attachments.len());
        if !draft.text.trim().is_empty() {
            parts.push(Part::text(draft.text.clone()));
        }
        for attachment in &draft.attachments {
            let MessageAttachment::Uploaded { blob } = attachment else {
                return Err(RoamieError::InvalidAttachment);
            };
            parts.push(Part::blob(
                blob.blob_id.clone(),
                blob.mime.clone(),
                blob.name.clone(),
            ));
        }
        let attempt_number = entry
            .attempts
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .ok_or(RoamieError::CounterExhausted)?;
        let frame = DataClientFrame::Send {
            idempotency_key: message_id.idempotency_key(),
            parts,
            priority: Priority::High,
            reply_to: entry.message.reply_to.map(ChannelEventId::get),
            meta: proto::Map::new(),
        };
        entry.delivery = MessageDeliveryState::Sending;
        entry.attempts = attempt_number.get();
        self.changed();
        Ok(PreparedDelivery {
            attempt: DeliveryAttempt {
                session_id: session_id.clone(),
                local_message_id: message_id,
                attempt_number,
            },
            frame,
        })
    }

    pub fn record_delivery_failure(
        &mut self,
        attempt: &DeliveryAttempt,
        failure: DeliveryFailure,
    ) -> Result<()> {
        self.require_active(&attempt.session_id)?;
        let entry = self
            .outbox
            .get_mut(&attempt.local_message_id)
            .ok_or(RoamieError::StaleOperation)?;
        if entry.attempts != attempt.attempt_number.get()
            || entry.delivery != MessageDeliveryState::Sending
        {
            return Err(RoamieError::StaleOperation);
        }
        entry.delivery = match failure {
            DeliveryFailure::OutcomeUnknown => MessageDeliveryState::OutcomeUnknown,
            DeliveryFailure::Rejected => MessageDeliveryState::Rejected,
        };
        if failure == DeliveryFailure::Rejected {
            self.stop_waiting_for(attempt.local_message_id);
        }
        self.changed();
        Ok(())
    }

    pub(super) fn acknowledge_delivery(
        &mut self,
        key: &str,
        event_id: ChannelEventId,
    ) -> Result<()> {
        let Some(message_id) = LocalMessageId::from_key(key) else {
            return Ok(());
        };
        self.check_event_binding(message_id, event_id)?;
        let Some(entry) = self.outbox.get_mut(&message_id) else {
            return Ok(());
        };
        if entry.attempts == 0 {
            return Err(RoamieError::ConflictingEvent);
        }
        if matches!(entry.delivery, MessageDeliveryState::Acknowledged { .. }) {
            return Ok(());
        }
        entry.delivery = MessageDeliveryState::Acknowledged { event_id };
        if self.messages.contains_key(&event_id) {
            self.pending_event_owners.remove(&event_id);
            self.outbox.shift_remove(&message_id);
        } else {
            entry.observed_event_id = None;
            self.pending_event_owners.insert(event_id, message_id);
        }
        self.local_events.insert(message_id, event_id);
        self.progress.last_seen_event_id = self.progress.last_seen_event_id.max(Some(event_id));
        self.changed();
        Ok(())
    }

    pub(super) fn check_event_binding(
        &self,
        message_id: LocalMessageId,
        event_id: ChannelEventId,
    ) -> Result<()> {
        if self
            .local_events
            .get(&message_id)
            .is_some_and(|known| *known != event_id)
            || self
                .messages
                .get(&event_id)
                .is_some_and(|event| event.local_message_id != Some(message_id))
            || self
                .pending_event_owners
                .get(&event_id)
                .is_some_and(|id| *id != message_id)
        {
            return Err(RoamieError::ConflictingEvent);
        }
        Ok(())
    }
}
