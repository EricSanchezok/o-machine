// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read only the current paired channel. A library scan never mutates the chat viewport.

use proto::attachment::AttachmentCategory;
use proto::control::EventGetRequest;
use proto::event::{Event, EventStream, Part};

use super::{ActiveSession, HomieRuntime};
use crate::contract::{
    AttachmentPage, AttachmentQuery, AttachmentReference, ChatMessage, ConversationAttachment,
};
use crate::error::{HomieError, Result};

const EVENTS_PER_PAGE: usize = 64;

fn event_id(value: &str) -> Result<u64> {
    value
        .parse::<u64>()
        .ok()
        .filter(|&id| id != 0 && id.to_string() == value)
        .ok_or_else(|| HomieError::InvalidArgument("invalid attachment cursor".into()))
}

fn belongs_to_channel(event: &Event, source_id: &str) -> bool {
    matches!(&event.stream, EventStream::Channel(source) if source.as_str() == source_id)
}

fn matches_caption(parts: &[Part], needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut caption = String::new();
    for part in parts {
        if let Part::Text { text } = part {
            if !caption.is_empty() {
                caption.push('\n');
            }
            caption.push_str(&text.to_lowercase());
        }
    }
    caption.contains(needle)
}

impl HomieRuntime {
    pub(super) fn attachment_session(&self, expected: Option<&str>) -> Result<ActiveSession> {
        let session = self.active_session()?;
        if expected.is_some_and(|id| id != session.generation.to_string())
            || !self.shared.is_current_session(session.generation)
        {
            return Err(HomieError::NotConnected);
        }
        if !session.planes.control {
            return Err(HomieError::InvalidArgument(
                "reading attachments requires Control access".into(),
            ));
        }
        Ok(session)
    }

    /// Scan one bounded history page, newest message first, with album parts in message order.
    pub async fn chat_attachments(&self, query: &AttachmentQuery) -> Result<AttachmentPage> {
        let session = self.attachment_session(query.session.as_deref())?;
        let needle = query.search.trim();
        if needle.chars().count() > 256 || needle.contains('\0') {
            return Err(HomieError::InvalidArgument(
                "invalid attachment search".into(),
            ));
        }
        if query.before_id.is_some() && query.session.is_none() {
            return Err(HomieError::InvalidArgument(
                "attachment cursor requires its session".into(),
            ));
        }
        let before = query.before_id.as_deref().map(event_id).transpose()?;
        let timeline = format!("channel:{}", session.source_id);
        let api = session.client.timeline();
        let page = session
            .cancel
            .run_until_cancelled(api.events_before(&timeline, before, Some(EVENTS_PER_PAGE)))
            .await
            .ok_or(HomieError::NotConnected)??;
        let mut result = AttachmentPage {
            session: session.generation.to_string(),
            items: Vec::new(),
            next_before_id: None,
        };
        let needle = needle.to_lowercase();
        let mut previous = before;
        for event in page.events.iter().rev() {
            if !belongs_to_channel(event, &session.source_id)
                || previous.is_some_and(|id| event.id >= id)
                || event.id == 0
            {
                return Err(HomieError::InvalidArgument(
                    "unexpected channel history page".into(),
                ));
            }
            previous = Some(event.id);
            let parts = event.kind.message_parts();
            if !parts.iter().any(|part| matches!(part, Part::Blob { .. })) {
                continue;
            }
            let caption_matches = matches_caption(parts, &needle);
            for (index, part) in parts.iter().enumerate() {
                let Part::Blob { id, mime, name } = part else {
                    continue;
                };
                let category = AttachmentCategory::from_mime(mime);
                if query.category.is_some_and(|filter| filter != category)
                    || (!caption_matches
                        && !name
                            .as_deref()
                            .unwrap_or_default()
                            .to_lowercase()
                            .contains(&needle))
                {
                    continue;
                }
                result.items.push(ConversationAttachment {
                    reference: AttachmentReference {
                        session: result.session.clone(),
                        event_id: event.id.to_string(),
                        part_index: u32::try_from(index).map_err(|_| {
                            HomieError::InvalidArgument("attachment position overflow".into())
                        })?,
                        blob_id: id.to_string(),
                    },
                    created_at_ms: event.created_at,
                    category,
                    name: name.clone(),
                    mime: mime.clone(),
                });
            }
        }
        if page.has_more {
            let oldest = page.events.first().ok_or_else(|| {
                HomieError::InvalidArgument("empty channel history page with continuation".into())
            })?;
            result.next_before_id = Some(oldest.id.to_string());
        }
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        Ok(result)
    }

    /// Revalidate the exact occurrence before reusing or presenting a source.
    pub(super) async fn attachment_event(
        &self,
        reference: &AttachmentReference,
    ) -> Result<(ActiveSession, Event)> {
        let session = self.attachment_session(Some(&reference.session))?;
        let request = EventGetRequest {
            timeline: format!("channel:{}", session.source_id),
            event_id: event_id(&reference.event_id)?,
            around: 0,
        };
        let response = session
            .cancel
            .run_until_cancelled(session.client.timeline().event_get(&request))
            .await
            .ok_or(HomieError::NotConnected)??;
        let event = response
            .event
            .filter(|event| {
                event.id == request.event_id
                    && belongs_to_channel(event, &session.source_id)
                    && matches!(event.kind.message_parts().get(reference.part_index as usize),
                    Some(Part::Blob {id,..}) if id.as_str() == reference.blob_id)
            })
            .ok_or_else(|| HomieError::NotFound("conversation attachment".into()))?;
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        Ok((session, event))
    }

    /// Resolve older messages without appending unrelated history to the conversation.
    pub async fn chat_attachment_source(
        &self,
        reference: &AttachmentReference,
    ) -> Result<ChatMessage> {
        let (session, event) = self.attachment_event(reference).await?;
        let state = self.shared.read_state();
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        Ok(state.chat.project_event(&event).0)
    }
}
