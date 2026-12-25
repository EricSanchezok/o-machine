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
    Presentation {
        document_id: proto::BlobId,
    },
    /// Unknown structured content is visible as an attachment without exposing its raw payload.
    Unsupported,
}

impl From<proto::event::Part> for ChatPart {
    fn from(part: proto::event::Part) -> Self {
        use proto::event::Part;
        match part {
            Part::Text { text } => Self::Text { text },
            Part::Blob { id, mime, name } => Self::Blob {
                blob: UploadedBlob {
                    blob_id: id,
                    mime,
                    name,
                },
            },
            Part::Data { .. } => om_ext_ui::contract::document_id(&part)
                .map_or(Self::Unsupported, |document_id| Self::Presentation {
                    document_id,
                }),
        }
    }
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

/// A speculative result can still be discarded before it takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStep {
    Running,
    Staged,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrajectoryState {
    pub turn_id: TurnId,
    pub trigger_event_ids: Vec<ChannelEventId>,
    /// The turn also includes an input outside the visible channel.
    #[serde(default)]
    pub has_other_triggers: bool,
    /// Capability phases in first observation order for this attempt only.
    #[serde(default)]
    pub steps: Vec<ExecutionStep>,
    #[serde(default)]
    pub steps_truncated: bool,
    pub rebase_count: u32,
    pub failed: bool,
}

/// A page starts just before the contiguous tail. An empty tail after
/// eviction needs the newest page, with no upper bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierPage {
    pub before: Option<ChannelEventId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryProgress {
    pub last_seen_event_id: Option<ChannelEventId>,
    pub last_synchronized_event_id: Option<ChannelEventId>,
    pub oldest_loaded_event_id: Option<ChannelEventId>,
    #[serde(default)]
    pub earlier_page: Option<EarlierPage>,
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

/// One visible row borrows the snapshot. No extra transcript or media copies.
#[derive(Debug)]
pub enum RowContent<'a> {
    Channel(&'a ChatMessage),
    Pending(&'a OutboxEntry),
}

#[derive(Debug)]
pub struct QuotedMessage<'a> {
    pub target: MessageReference,
    /// The referenced event may be outside the current window.
    pub loaded: Option<&'a ChatMessage>,
}

#[derive(Debug)]
pub struct ConversationRow<'a> {
    pub content: RowContent<'a>,
    pub quote: Option<QuotedMessage<'a>>,
    /// Several inputs can point to the same turn. Use its ID for targeted actions.
    pub trajectories: Vec<&'a TrajectoryState>,
}

impl TrajectoryState {
    pub(crate) fn allows_targeted_cancel(&self) -> bool {
        !self.has_other_triggers && !self.failed && !self.trigger_event_ids.is_empty()
    }
}

impl super::events::SessionSnapshot {
    /// Presentation hint only. The runtime checks the current turn again at dispatch.
    pub fn can_cancel_turn(&self, turn_id: TurnId) -> bool {
        self.environment.planes.control
            && self.environment.require_delivery_connection().is_ok()
            && self
                .chat
                .active_trajectories
                .iter()
                .any(|turn| turn.turn_id == turn_id && turn.allows_targeted_cancel())
    }

    /// Join visible messages with their reply targets and active turns in one pass.
    /// Turns whose triggers are outside the window remain in `active_trajectories`.
    pub fn conversation_rows(&self) -> impl Iterator<Item = ConversationRow<'_>> {
        let mut by_trigger = std::collections::BTreeMap::<_, Vec<_>>::new();
        for turn in &self.chat.active_trajectories {
            for event_id in &turn.trigger_event_ids {
                by_trigger.entry(*event_id).or_default().push(turn);
            }
        }
        self.chat
            .messages
            .iter()
            .map(RowContent::Channel)
            .chain(
                self.chat
                    .visible_pending_messages()
                    .map(RowContent::Pending),
            )
            .map(move |content| {
                let (reply_to, trajectories) = match content {
                    RowContent::Channel(message) => (
                        message.reply_to,
                        by_trigger.remove(&message.event_id).unwrap_or_default(),
                    ),
                    RowContent::Pending(entry) => (entry.message.reply_to, Vec::new()),
                };
                let quote = reply_to.map(|event_id| QuotedMessage {
                    target: MessageReference {
                        channel: self.version.session_id.channel.clone(),
                        event_id,
                    },
                    loaded: self.chat.message(event_id),
                });
                ConversationRow {
                    content,
                    quote,
                    trajectories,
                }
            })
    }
}

impl ChatSnapshot {
    fn message(&self, event_id: ChannelEventId) -> Option<&ChatMessage> {
        let index = self
            .messages
            .binary_search_by_key(&event_id, |message| message.event_id)
            .ok()?;
        self.messages.get(index)
    }

    /// Optimistic rows whose corresponding cloud events are absent from this window.
    pub fn visible_pending_messages(&self) -> impl Iterator<Item = &OutboxEntry> {
        self.outbox.iter().filter(|entry| {
            entry
                .observed_event_id
                .is_none_or(|id| self.message(id).is_none())
        })
    }
}
