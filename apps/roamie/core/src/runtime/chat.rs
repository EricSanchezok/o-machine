// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sync has no request ID and a turn-zero error has no delivery key. Keep one
//! outstanding channel request. Attachment HTTP requests use independent slots.

use super::{RuntimeError, RuntimeResult, SessionHandle, session::Session, worker::Resources};
use crate::{
    RoamieError,
    contract::{
        blob::MessageAttachment,
        chat::SendMessageInput,
        connection::SynchronizationState,
        delivery::{MessageDeliveryState, MessageEnqueueReceipt},
        identifiers::{ChannelEventId, LocalMessageId},
    },
    storage::StagedAttachment,
};
use proto::wire::{DataClientFrame, DataServerFrame};
use tokio::time::Instant;

enum Request {
    Sync {
        since: Option<ChannelEventId>,
        observed: Option<ChannelEventId>,
    },
    Send(LocalMessageId),
}

pub(super) struct PendingRequest {
    request: Request,
    pub deadline: Instant,
}

impl Session {
    pub(super) fn schedule_channel(&mut self, resources: &mut Resources) -> RuntimeResult<()> {
        let chat = self.stored.chat()?;
        if chat.delivery_requires_reconnect() {
            return Err(RoamieError::DeliveryReconciliationRequired.into());
        }
        let history = chat.history_progress();
        let since = history.last_synchronized_event_id;
        let observed = history.last_seen_event_id;
        if history.synchronization == SynchronizationState::Current {
            self.schedule_uploads(resources)?;
        }
        if self.pending.is_some() {
            return Ok(());
        }
        let (request, frame) =
            if history.synchronization != SynchronizationState::Current || observed > since {
                (
                    Request::Sync { since, observed },
                    DataClientFrame::Sync {
                        since_id: since.map_or(0, ChannelEventId::get),
                        limit: resources.config.sync_page_size,
                    },
                )
            } else {
                let next = self.stored.chat()?.outbox_entries().find(|entry| {
                    matches!(
                        entry.delivery,
                        MessageDeliveryState::Queued | MessageDeliveryState::OutcomeUnknown
                    )
                });
                let Some(entry) = next else {
                    return Ok(());
                };
                if entry
                    .message
                    .content
                    .attachments
                    .iter()
                    .any(|a| matches!(a, MessageAttachment::Staged { .. }))
                {
                    return Ok(());
                }
                let id = entry.message.local_message_id;
                let delivery = resources
                    .store
                    .transition(&mut self.stored, |chat| chat.prepare_delivery(id, &self.id))?;
                (Request::Send(id), delivery.frame)
            };
        self.transport
            .as_ref()
            .ok_or(RuntimeError::Interrupted)?
            .send(frame)?;
        self.pending = Some(PendingRequest {
            request,
            deadline: Instant::now() + resources.config.response_timeout,
        });
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        frame: DataServerFrame,
        resources: &mut Resources,
    ) -> RuntimeResult<()> {
        if let Some(PendingRequest {
            request: Request::Sync { since, observed },
            ..
        }) = &self.pending
            && let DataServerFrame::Sync { events, has_more } = frame
        {
            // Live events received after dispatch can legitimately be ahead of this page.
            let end = events
                .last()
                .map(|event| event.id)
                .or(since.map(ChannelEventId::get));
            if !has_more && end < observed.map(ChannelEventId::get) {
                return Err(RoamieError::InvalidHistoryPage.into());
            }
            resources.store.commit_history_page(
                &mut self.stored,
                *since,
                events,
                has_more,
                &self.id,
            )?;
            self.pending = None;
            // A successful replay alone cannot clear the retry budget for a send
            // whose outcome remains unknown on every new connection.
            if !has_more
                && !self
                    .stored
                    .chat()?
                    .outbox_entries()
                    .any(|entry| entry.delivery == MessageDeliveryState::OutcomeUnknown)
            {
                self.recovery = super::selection::RecoveryState::default();
            }
            let window = resources.config.history_window;
            resources.store.transition(&mut self.stored, |chat| {
                chat.trim_synchronized_history(window, &self.id)
            })?;
            return Ok(());
        }
        let effect = resources.store.transition(&mut self.stored, |chat| {
            chat.apply_data_frame(frame, &self.id)
        })?;
        self.emit_voice_effect(resources, effect);
        if let Some(PendingRequest {
            request: Request::Send(id),
            ..
        }) = &self.pending
            && !self.stored.chat()?.outbox_entries().any(|entry| {
                entry.message.local_message_id == *id
                    && entry.delivery == MessageDeliveryState::Sending
            })
        {
            self.pending = None;
        }
        Ok(())
    }
}

impl SessionHandle {
    /// Return only after the outbox and every supplied attachment have committed.
    pub async fn enqueue(
        &self,
        input: SendMessageInput,
        media: Vec<StagedAttachment>,
    ) -> RuntimeResult<MessageEnqueueReceipt> {
        self.call(move |session, resources| {
            if !media.is_empty() && !session.pairing.profile().planes.control {
                return Err(RuntimeError::PermissionDenied);
            }
            // This entry point knows the full draft, so a mismatched set can
            // fail without invalidating an otherwise healthy working copy.
            let mut required = input
                .draft
                .attachments
                .iter()
                .filter_map(|part| match part {
                    MessageAttachment::Staged { attachment_id } => Some(*attachment_id),
                    MessageAttachment::Uploaded { .. } => None,
                })
                .collect::<std::collections::BTreeSet<_>>();
            if media.iter().any(|part| {
                part.local_message_id != input.local_message_id
                    || !required.remove(&part.attachment_id)
            }) || !required.is_empty()
            {
                return Err(RoamieError::InvalidAttachment.into());
            }
            session.admit_outbox(|stored, id| {
                Ok(resources
                    .store
                    .transition_with_media(stored, &media, |chat| {
                        chat.enqueue_message(input, id)
                    })?)
            })
        })
        .await
    }

    pub async fn discard_unsent(&self, id: LocalMessageId) -> RuntimeResult<()> {
        self.call(move |session, resources| {
            let effect = resources.store.transition(&mut session.stored, |chat| {
                chat.discard_unsent_message(id, &session.id)
            })?;
            session.emit_voice_effect(resources, effect);
            session.uploads.discard(id);
            Ok(())
        })
        .await
    }

    /// Hydrate a bounded older page without changing the cloud cursor.
    pub async fn load_earlier(
        &self,
        before: impl Into<Option<ChannelEventId>>,
        limit: usize,
    ) -> RuntimeResult<usize> {
        let before = before.into();
        self.call(move |session, resources| {
            let page = resources.store.history(&session.pairing, before, limit)?;
            let count = page.messages.len();
            resources.store.transition(&mut session.stored, |chat| {
                chat.hydrate_cached_history(page, &session.id)
            })?;
            Ok(count)
        })
        .await
    }
}
