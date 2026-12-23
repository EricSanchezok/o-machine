// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read-only Control queries never feed the Data reducer, speech or the durable cursor.

use super::{RuntimeError, RuntimeResult, SessionHandle};
use crate::{
    RoamieError,
    contract::{
        attachments::{AttachmentPage, AttachmentQuery},
        chat::{ChatMessage, MessageReference},
        identifiers::ChannelEventId,
        machine::{ChannelIdentity, SessionId},
    },
    storage::{AttachmentRead, StorageError},
};
use proto::control::EventGetRequest;

/// A directory entry is usable only by the session that discovered it.
#[derive(Debug, Clone)]
pub struct ReadOnlyChannel {
    owner: SessionId,
    channel: ChannelIdentity,
    pub online: bool,
    pub last_event_id: Option<ChannelEventId>,
    pub last_event_at_ms: Option<i64>,
}

impl ReadOnlyChannel {
    pub const fn identity(&self) -> &ChannelIdentity {
        &self.channel
    }
}

#[derive(Debug)]
pub struct ReadOnlyPage {
    pub channel: ChannelIdentity,
    pub messages: Vec<ChatMessage>,
    /// Exclusive cursor, present only when the server reports older events.
    pub next_before: Option<ChannelEventId>,
}

impl SessionHandle {
    /// Read the current pairing's committed files without changing the live
    /// conversation window. Let the worker service incoming events and switch
    /// sessions between bounded legacy batches.
    pub async fn attachments(
        &self,
        query: AttachmentQuery,
        limit: usize,
    ) -> RuntimeResult<AttachmentPage> {
        loop {
            let request = query.clone();
            let read = self
                .call(move |session, resources| {
                    session
                        .stored
                        .chat()?
                        .environment()
                        .require_authenticated()?;
                    Ok(resources
                        .store
                        .read_attachments(&session.pairing, &request, limit)?)
                })
                .await?;
            match read {
                AttachmentRead::Ready(page) => return Ok(page),
                AttachmentRead::Indexing => tokio::task::yield_now().await,
            }
        }
    }

    /// An exact lookup never changes the loaded window or authorizes playback.
    pub async fn quoted_message(
        &self,
        target: MessageReference,
    ) -> RuntimeResult<Option<ChatMessage>> {
        if target.channel != self.id.channel {
            return Err(RoamieError::ChannelMismatch.into());
        }
        let id = target.event_id;
        let (local, synchronized) = self
            .call(move |session, resources| {
                let chat = session.stored.chat()?;
                chat.environment().require_authenticated()?;
                let message = match chat.loaded_message(id) {
                    Some(row) => Some(row.clone()),
                    None => resources.store.stored_message(&session.pairing, id)?,
                };
                Ok((
                    message,
                    Some(id) <= chat.history_progress().last_synchronized_event_id,
                ))
            })
            .await?;
        if local.is_some() || synchronized {
            return Ok(local);
        }
        // A live reply can arrive before its target's Sync page.
        let source = target.channel.source_id;
        self.control(move |client| async move {
            let response = client
                .timeline()
                .event_get(&EventGetRequest {
                    timeline: format!("channel:{source}"),
                    event_id: id.get(),
                    around: 0,
                })
                .await?;
            let Some(event) = response.event else {
                return Ok(None);
            };
            if event.id != id.get() {
                return Err(RuntimeError::Protocol);
            }
            Ok(Some(ChatMessage::from_channel_event(&source, event)?))
        })
        .await
    }

    /// Discover other device ledgers without opening another Data socket.
    pub async fn other_channels(&self) -> RuntimeResult<Vec<ReadOnlyChannel>> {
        let owner = self.id.clone();
        self.control(move |client| async move {
            client
                .timeline()
                .channels(Some(500))
                .await?
                .into_iter()
                .filter(|entry| entry.source_id != owner.channel.source_id)
                .map(|entry| {
                    Ok(ReadOnlyChannel {
                        owner: owner.clone(),
                        channel: ChannelIdentity {
                            machine_id: owner.channel.machine_id.clone(),
                            source_id: entry.source_id,
                        },
                        online: entry.online,
                        last_event_id: entry.last_event_id.map(ChannelEventId::new).transpose()?,
                        last_event_at_ms: entry.last_event_at_ms,
                    })
                })
                .collect()
        })
        .await
    }

    pub async fn read_only_page(
        &self,
        channel: &ReadOnlyChannel,
        before: Option<ChannelEventId>,
        limit: usize,
    ) -> RuntimeResult<ReadOnlyPage> {
        if channel.owner != self.id {
            return Err(RoamieError::StaleSession.into());
        }
        if !(1..=1000).contains(&limit) {
            return Err(StorageError::InvalidWindow.into());
        }
        let channel = channel.identity().clone();
        self.control(move |client| async move {
            let timeline = format!("channel:{}", channel.source_id);
            let page = client
                .timeline()
                .events_before(&timeline, before.map(ChannelEventId::get), Some(limit))
                .await?;
            if page.events.len() > limit || (page.has_more && page.events.is_empty()) {
                return Err(RoamieError::InvalidHistoryPage.into());
            }
            let mut messages = Vec::with_capacity(page.events.len());
            let mut previous = None;
            for event in page.events {
                let message = ChatMessage::from_channel_event(&channel.source_id, event)?;
                if Some(message.event_id) <= previous
                    || before.is_some_and(|end| message.event_id >= end)
                {
                    return Err(RoamieError::InvalidHistoryPage.into());
                }
                previous = Some(message.event_id);
                messages.push(message);
            }
            let next_before = messages
                .first()
                .filter(|_| page.has_more)
                .map(|row| row.event_id);
            Ok(ReadOnlyPage {
                channel,
                messages,
                next_before,
            })
        })
        .await
    }
}
