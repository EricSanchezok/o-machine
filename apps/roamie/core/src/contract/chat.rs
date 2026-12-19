// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mobile drafts, channel-visible history and independent Foreground activity.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{
    blob::{MessageAttachment, UploadedBlob},
    connection::SynchronizationState,
    delivery::OutboxEntry,
    identifiers::{ChannelEventId, LocalMessageId, TurnId},
    machine::ChannelIdentity,
};

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageDraft {
    pub text: String,
    pub attachments: Vec<MessageAttachment>,
}

impl fmt::Debug for MessageDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MessageDraft")
            .field("attachment_count", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageReference {
    pub channel: ChannelIdentity,
    pub event_id: ChannelEventId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendMessageInput {
    #[serde(default = "proto::Priority::high")]
    pub priority: proto::Priority,
    pub local_message_id: LocalMessageId,
    pub draft: MessageDraft,
    pub reply_to: Option<MessageReference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatMessageRole {
    User,
    Assistant,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatPart {
    Text {
        text: String,
    },
    Blob {
        blob: UploadedBlob,
    },
    /// Unknown structured content is visible as an attachment without exposing its raw payload.
    Unsupported,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub event_id: ChannelEventId,
    pub local_message_id: Option<LocalMessageId>,
    pub reply_to: Option<ChannelEventId>,
    pub role: ChatMessageRole,
    pub parts: Vec<ChatPart>,
    pub created_at_ms: i64,
    pub interrupted: bool,
}

impl fmt::Debug for ChatMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChatMessage")
            .field("event_id", &self.event_id)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrajectoryState {
    pub turn_id: TurnId,
    pub trigger_event_ids: Vec<ChannelEventId>,
    /// The turn also includes an input outside the visible channel.
    #[serde(default)]
    pub has_other_triggers: bool,
    pub rebase_count: u32,
    pub failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryProgress {
    pub last_seen_event_id: Option<ChannelEventId>,
    pub last_synchronized_event_id: Option<ChannelEventId>,
    pub oldest_loaded_event_id: Option<ChannelEventId>,
    pub synchronization: SynchronizationState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSnapshot {
    pub history: HistoryProgress,
    #[serde(default)]
    pub delivery_requires_reconnect: bool,
    /// Ascending cloud event order. A local echo replaces its optimistic row.
    pub messages: Vec<ChatMessage>,
    /// Delivery bookkeeping can outlive the optimistic row until acknowledgment.
    pub outbox: Vec<OutboxEntry>,
    pub active_trajectories: Vec<TrajectoryState>,
}

impl ChatSnapshot {
    /// Optimistic rows whose corresponding cloud events are absent from this window.
    pub fn visible_pending_messages(&self) -> impl Iterator<Item = &OutboxEntry> {
        self.outbox.iter().filter(|entry| {
            entry.observed_event_id.is_none_or(|id| {
                self.messages
                    .binary_search_by_key(&id, |message| message.event_id)
                    .is_err()
            })
        })
    }
}
