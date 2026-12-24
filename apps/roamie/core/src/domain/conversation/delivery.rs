// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Prepare repeatable wire sends. A local receipt, an Ack and an observed User event are separate facts.

use std::{collections::BTreeSet, num::NonZeroU32};

use proto::{event::Part, wire::DataClientFrame};

use super::super::{ChatSession, Projection};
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
        voice::VoiceEffect,
    },
};

impl MessageDraft {
    /// Admission applies to new drafts only. Older pending deliveries must
    /// still recover and retry with the original attachment order.
    pub(crate) fn check_attachment_count(count: usize) -> Result<()> {
        const MAX_DRAFT_ATTACHMENTS: usize = 8;
        if count > MAX_DRAFT_ATTACHMENTS {
            return Err(RoamieError::InvalidAttachment);
        }
        Ok(())
    }

    pub(crate) fn resolved_parts(&self) -> Result<Vec<Part>> {
        let mut parts = Vec::with_capacity(1 + self.attachments.len());
        if !self.text.trim().is_empty() {
            parts.push(Part::text(self.text.clone()));
        }
        for attachment in &self.attachments {
            let MessageAttachment::Uploaded { blob } = attachment else {
                return Err(RoamieError::InvalidAttachment);
            };
            parts.push(Part::blob(
                blob.blob_id.clone(),
                blob.mime.clone(),
                blob.name.clone(),
            ));
        }
        Ok(parts)
    }

    pub(crate) fn validate_submission(&self) -> Result<()> {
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
            priority,
            local_message_id,
            draft,
            reply_to,
        } = input;
        if self.conversation.outbox.contains_key(&local_message_id)
            || self.conversation.event_id(local_message_id).is_some()
        {
            return Err(RoamieError::DuplicateMessage);
        }
        if reply_to
            .as_ref()
            .is_some_and(|target| target.channel != session_id.channel)
        {
            return Err(RoamieError::ChannelMismatch);
        }
        MessageDraft::check_attachment_count(draft.attachments.len())?;
        draft.validate_submission()?;
        self.conversation.outbox.insert(
            local_message_id,
            OutboxEntry {
                message: OutgoingMessage {
                    priority,
                    local_message_id,
                    content: draft,
                    reply_to: reply_to.map(|target| target.event_id),
                },
                delivery: MessageDeliveryState::Queued,
                attempts: 0,
                observed_event_id: None,
            },
        );
        self.advance_revision(Projection::Conversation);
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
            .conversation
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
        self.advance_revision(Projection::Conversation);
        Ok(())
    }

    /// Only a queued or definitively refused message can be discarded. Uncertain sends
    /// may already be in the cloud and must retain their original retry identity.
    pub fn discard_unsent_message(
        &mut self,
        message_id: LocalMessageId,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        self.require_active(session_id)?;
        let entry = self
            .conversation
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
        self.conversation.outbox.shift_remove(&message_id);
        self.advance_revision(Projection::Conversation);
        Ok(self.stop_waiting_for(message_id))
    }

    /// The same immutable payload and key are used on every transport attempt.
    pub fn prepare_delivery(
        &mut self,
        message_id: LocalMessageId,
        session_id: &SessionId,
    ) -> Result<PreparedDelivery> {
        self.require_current(session_id)?;
        self.environment.require_delivery_connection()?;
        if self.conversation.reconnect_required {
            return Err(RoamieError::DeliveryReconciliationRequired);
        }
        let entry = self
            .conversation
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
        let parts = draft.resolved_parts()?;
        let attempt_number = entry
            .attempts
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .ok_or(RoamieError::CounterExhausted)?;
        let frame = DataClientFrame::Send {
            idempotency_key: message_id.idempotency_key(),
            parts,
            priority: entry.message.priority,
            reply_to: entry.message.reply_to.map(ChannelEventId::get),
            meta: proto::Map::new(),
        };
        entry.delivery = MessageDeliveryState::Sending;
        entry.attempts = attempt_number.get();
        self.advance_revision(Projection::Conversation);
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
    ) -> Result<Option<VoiceEffect>> {
        self.require_active(&attempt.session_id)?;
        let entry = self
            .conversation
            .outbox
            .get_mut(&attempt.local_message_id)
            .ok_or(RoamieError::StaleOperation)?;
        if entry.attempts != attempt.attempt_number.get()
            || entry.delivery != MessageDeliveryState::Sending
        {
            return Err(RoamieError::StaleOperation);
        }
        let refused = failure == DeliveryFailure::Rejected
            && entry.attempts == 1
            && entry.observed_event_id.is_none();
        entry.delivery = if refused {
            MessageDeliveryState::Rejected
        } else {
            self.conversation.has_unresolved_attempt = true;
            MessageDeliveryState::OutcomeUnknown
        };
        self.advance_revision(Projection::Conversation);
        Ok(if refused {
            self.stop_waiting_for(attempt.local_message_id)
        } else {
            None
        })
    }

    /// A turn-zero error carries no idempotency key. Only an isolated, first-send
    /// validation failure can establish refusal. Fence the connection after ambiguity.
    pub(super) fn handle_data_error(
        &mut self,
        code: &str,
        retryable: bool,
    ) -> Result<Option<VoiceEffect>> {
        let mut in_flight = self
            .conversation
            .outbox
            .values_mut()
            .filter(|entry| entry.delivery == MessageDeliveryState::Sending);
        let Some(first) = in_flight.next() else {
            return Err(RoamieError::UnattributedDataError);
        };
        let local_id = first.message.local_message_id;
        let refused = !retryable
            && code == "invalid_argument"
            && !self.conversation.has_unresolved_attempt
            && first.attempts == 1
            && first.observed_event_id.is_none()
            && in_flight.next().is_none();
        if refused {
            first.delivery = MessageDeliveryState::Rejected;
        } else {
            self.conversation.mark_in_flight_unknown();
            self.conversation.reconnect_required = true;
        }
        self.advance_revision(Projection::Conversation);
        Ok(if refused {
            self.stop_waiting_for(local_id)
        } else {
            None
        })
    }

    pub(super) fn acknowledge_delivery(
        &mut self,
        key: &str,
        event_id: ChannelEventId,
    ) -> Result<bool> {
        let Some(message_id) = LocalMessageId::from_key(key) else {
            return Ok(false);
        };
        self.conversation
            .bindings
            .validate(event_id, Some(message_id))?;
        if self
            .conversation
            .message(event_id)
            .is_some_and(|row| row.local_message_id != Some(message_id))
        {
            return Err(RoamieError::ConflictingEvent);
        }
        let Some(entry) = self.conversation.outbox.get_mut(&message_id) else {
            return Ok(false);
        };
        if entry.attempts == 0 {
            return Err(RoamieError::ConflictingEvent);
        }
        if matches!(entry.delivery, MessageDeliveryState::Acknowledged { .. }) {
            return Ok(false);
        }
        // A recovered echo may be older than the visible window. Only a committed
        // observation lets the receipt retire it without reloading that row.
        let synchronized_echo = entry.observed_event_id == Some(event_id)
            && Some(event_id) <= self.conversation.progress.last_synchronized_event_id;
        entry.delivery = MessageDeliveryState::Acknowledged { event_id };
        if synchronized_echo || self.conversation.messages.contains_key(&event_id) {
            self.conversation.outbox.shift_remove(&message_id);
        } else {
            entry.observed_event_id = None;
            self.conversation
                .bindings
                .bind_unloaded(message_id, event_id);
        }
        self.conversation.record_observation(event_id);
        self.advance_revision(Projection::Conversation);
        Ok(true)
    }
}
