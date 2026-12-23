// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Retain each body once. Quotes, pending rows and shared turns refer to it by ID.

use super::{
    ChannelIdentity, HistoryProgress, SessionEnvironment, SessionId, SnapshotVersion, VoiceSnapshot,
};
use crate::BridgeError;
use o_machine_roamie_core::{
    contract::{avatar, blob, chat, delivery, events},
    storage,
};

mirror_enum!(Priority, proto::Priority, Low, Normal, High, Urgent);
mirror_enum!(ChatMessageRole, chat::ChatMessageRole, User, Assistant);
mirror_enum!(
    ExecutionStep,
    chat::ExecutionStep,
    Running,
    Staged,
    Succeeded,
    Failed
);
mirror_enum!(
    AvatarIntent,
    avatar::AvatarIntent,
    Idle,
    Listening,
    Transcribing,
    Waiting,
    Speaking
);

#[derive(Clone, uniffi::Record)]
pub struct UploadedBlob {
    pub blob_id: String,
    pub mime: String,
    pub name: Option<String>,
}

impl From<blob::UploadedBlob> for UploadedBlob {
    fn from(blob: blob::UploadedBlob) -> Self {
        Self {
            blob_id: blob.blob_id.to_string(),
            mime: blob.mime,
            name: blob.name,
        }
    }
}

impl TryFrom<UploadedBlob> for blob::UploadedBlob {
    type Error = proto::IdError;
    fn try_from(blob: UploadedBlob) -> Result<Self, Self::Error> {
        Ok(Self {
            blob_id: blob.blob_id.try_into()?,
            mime: blob.mime,
            name: blob.name,
        })
    }
}

#[derive(uniffi::Record)]
pub struct StagedAttachment {
    pub local_message_id: String,
    pub attachment_id: String,
    pub mime: String,
    pub name: Option<String>,
    pub content: Vec<u8>,
}

impl TryFrom<StagedAttachment> for storage::StagedAttachment {
    type Error = o_machine_roamie_core::RoamieError;
    fn try_from(part: StagedAttachment) -> Result<Self, Self::Error> {
        Ok(Self {
            local_message_id: part.local_message_id.try_into()?,
            attachment_id: part.attachment_id.try_into()?,
            mime: part.mime,
            name: part.name,
            content: part.content,
        })
    }
}

impl From<storage::StagedAttachment> for StagedAttachment {
    fn from(part: storage::StagedAttachment) -> Self {
        Self {
            local_message_id: part.local_message_id.into(),
            attachment_id: part.attachment_id.into(),
            mime: part.mime,
            name: part.name,
            content: part.content,
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum MessageAttachment {
    Staged { attachment_id: String },
    Uploaded { blob: UploadedBlob },
}

impl TryFrom<MessageAttachment> for blob::MessageAttachment {
    type Error = BridgeError;
    fn try_from(value: MessageAttachment) -> Result<Self, Self::Error> {
        Ok(match value {
            MessageAttachment::Staged { attachment_id } => Self::Staged {
                attachment_id: attachment_id.try_into()?,
            },
            MessageAttachment::Uploaded { blob } => Self::Uploaded {
                blob: blob.try_into()?,
            },
        })
    }
}

impl From<blob::MessageAttachment> for MessageAttachment {
    fn from(value: blob::MessageAttachment) -> Self {
        match value {
            blob::MessageAttachment::Staged { attachment_id } => Self::Staged {
                attachment_id: attachment_id.into(),
            },
            blob::MessageAttachment::Uploaded { blob } => Self::Uploaded { blob: blob.into() },
        }
    }
}

#[derive(Clone, Default, uniffi::Record)]
pub struct MessageDraft {
    pub text: String,
    pub attachments: Vec<MessageAttachment>,
}

impl TryFrom<MessageDraft> for chat::MessageDraft {
    type Error = BridgeError;
    fn try_from(draft: MessageDraft) -> Result<Self, Self::Error> {
        Ok(Self {
            text: draft.text,
            attachments: draft
                .attachments
                .into_iter()
                .map(TryInto::try_into)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl From<chat::MessageDraft> for MessageDraft {
    fn from(draft: chat::MessageDraft) -> Self {
        Self {
            text: draft.text,
            attachments: draft.attachments.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct MessageReference {
    pub channel: ChannelIdentity,
    pub event_id: String,
}

impl TryFrom<MessageReference> for chat::MessageReference {
    type Error = BridgeError;
    fn try_from(reference: MessageReference) -> Result<Self, Self::Error> {
        Ok(Self {
            channel: reference.channel.try_into()?,
            event_id: reference.event_id.try_into()?,
        })
    }
}

#[derive(Clone, uniffi::Record)]
pub struct SendMessageInput {
    pub priority: Priority,
    pub local_message_id: String,
    pub draft: MessageDraft,
    pub reply_to: Option<MessageReference>,
}

impl TryFrom<SendMessageInput> for chat::SendMessageInput {
    type Error = BridgeError;
    fn try_from(input: SendMessageInput) -> Result<Self, Self::Error> {
        Ok(Self {
            priority: input.priority.into(),
            local_message_id: input.local_message_id.try_into()?,
            draft: input.draft.try_into()?,
            reply_to: input.reply_to.map(TryInto::try_into).transpose()?,
        })
    }
}

#[derive(uniffi::Record)]
pub struct MessageEnqueueReceipt {
    pub session_id: SessionId,
    pub local_message_id: String,
}

impl From<delivery::MessageEnqueueReceipt> for MessageEnqueueReceipt {
    fn from(receipt: delivery::MessageEnqueueReceipt) -> Self {
        Self {
            session_id: (&receipt.session_id).into(),
            local_message_id: receipt.local_message_id.into(),
        }
    }
}

#[derive(uniffi::Enum)]
pub enum ChatPart {
    Text { text: String },
    Blob { blob: UploadedBlob },
    Unsupported,
    Presentation { document_id: String },
}

impl From<chat::ChatPart> for ChatPart {
    fn from(part: chat::ChatPart) -> Self {
        match part {
            chat::ChatPart::Text { text } => Self::Text { text },
            chat::ChatPart::Blob { blob } => Self::Blob { blob: blob.into() },
            chat::ChatPart::Unsupported => Self::Unsupported,
            chat::ChatPart::Presentation { document_id } => Self::Presentation {
                document_id: document_id.to_string(),
            },
        }
    }
}

#[derive(uniffi::Record)]
pub struct ChatMessage {
    pub event_id: String,
    pub local_message_id: Option<String>,
    pub reply_to: Option<String>,
    pub role: ChatMessageRole,
    pub parts: Vec<ChatPart>,
    pub created_at_ms: i64,
    pub interrupted: bool,
}

impl From<chat::ChatMessage> for ChatMessage {
    fn from(message: chat::ChatMessage) -> Self {
        Self {
            event_id: message.event_id.into(),
            local_message_id: message.local_message_id.map(Into::into),
            reply_to: message.reply_to.map(Into::into),
            role: message.role.into(),
            parts: message.parts.into_iter().map(Into::into).collect(),
            created_at_ms: message.created_at_ms,
            interrupted: message.interrupted,
        }
    }
}

#[derive(Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MessageDeliveryState {
    Queued,
    Sending,
    OutcomeUnknown,
    Rejected,
    Acknowledged { event_id: String },
}

impl From<delivery::MessageDeliveryState> for MessageDeliveryState {
    fn from(state: delivery::MessageDeliveryState) -> Self {
        use delivery::MessageDeliveryState as State;
        match state {
            State::Queued => Self::Queued,
            State::Sending => Self::Sending,
            State::OutcomeUnknown => Self::OutcomeUnknown,
            State::Rejected => Self::Rejected,
            State::Acknowledged { event_id } => Self::Acknowledged {
                event_id: event_id.into(),
            },
        }
    }
}

#[derive(uniffi::Record)]
pub struct OutboxEntry {
    pub priority: Priority,
    pub local_message_id: String,
    pub content: MessageDraft,
    pub reply_to: Option<String>,
    pub delivery: MessageDeliveryState,
    pub attempts: u32,
    pub observed_event_id: Option<String>,
}

impl From<delivery::OutboxEntry> for OutboxEntry {
    fn from(entry: delivery::OutboxEntry) -> Self {
        let message = entry.message;
        Self {
            priority: message.priority.into(),
            local_message_id: message.local_message_id.into(),
            content: message.content.into(),
            reply_to: message.reply_to.map(Into::into),
            delivery: entry.delivery.into(),
            attempts: entry.attempts,
            observed_event_id: entry.observed_event_id.map(Into::into),
        }
    }
}

#[derive(uniffi::Enum)]
pub enum RowContent {
    Channel { event_id: String },
    Pending { local_message_id: String },
}

#[derive(uniffi::Record)]
pub struct QuotedMessage {
    pub target: MessageReference,
    pub loaded: bool,
}

#[derive(uniffi::Record)]
pub struct ConversationRow {
    pub content: RowContent,
    pub quote: Option<QuotedMessage>,
    pub turn_ids: Vec<String>,
}

impl From<chat::ConversationRow<'_>> for ConversationRow {
    fn from(row: chat::ConversationRow<'_>) -> Self {
        Self {
            content: match row.content {
                chat::RowContent::Channel(message) => RowContent::Channel {
                    event_id: message.event_id.into(),
                },
                chat::RowContent::Pending(entry) => RowContent::Pending {
                    local_message_id: entry.message.local_message_id.into(),
                },
            },
            quote: row.quote.map(|quote| QuotedMessage {
                target: MessageReference {
                    channel: (&quote.target.channel).into(),
                    event_id: quote.target.event_id.into(),
                },
                loaded: quote.loaded.is_some(),
            }),
            turn_ids: row
                .trajectories
                .into_iter()
                .map(|turn| turn.turn_id.into())
                .collect(),
        }
    }
}

#[derive(uniffi::Record)]
pub struct TrajectoryState {
    pub turn_id: String,
    pub trigger_event_ids: Vec<String>,
    pub has_other_triggers: bool,
    pub steps: Vec<ExecutionStep>,
    pub steps_truncated: bool,
    pub rebase_count: u32,
    pub failed: bool,
}

#[derive(uniffi::Record)]
pub struct ChatSnapshot {
    pub history: HistoryProgress,
    pub delivery_requires_reconnect: bool,
    pub messages: Vec<ChatMessage>,
    pub outbox: Vec<OutboxEntry>,
    pub active_trajectories: Vec<TrajectoryState>,
    pub cancellable_turn_ids: Vec<String>,
    pub rows: Vec<ConversationRow>,
}

#[derive(uniffi::Record)]
pub struct SessionSnapshot {
    pub version: SnapshotVersion,
    pub environment: SessionEnvironment,
    pub chat: ChatSnapshot,
    pub voice: VoiceSnapshot,
    pub avatar: AvatarIntent,
}

// The UniFFI snapshot and the mobile home projection must offer the same targets.
pub(crate) fn cancellable_turn_ids(snapshot: &events::SessionSnapshot) -> Vec<String> {
    snapshot
        .chat
        .active_trajectories
        .iter()
        .filter(|turn| snapshot.can_cancel_turn(turn.turn_id))
        .map(|turn| turn.turn_id.into())
        .collect()
}

impl From<events::SessionSnapshot> for SessionSnapshot {
    fn from(snapshot: events::SessionSnapshot) -> Self {
        let rows = snapshot.conversation_rows().map(Into::into).collect();
        let cancellable_turn_ids = cancellable_turn_ids(&snapshot);
        let active_trajectories = snapshot
            .chat
            .active_trajectories
            .iter()
            .map(|turn| TrajectoryState {
                turn_id: turn.turn_id.into(),
                trigger_event_ids: turn
                    .trigger_event_ids
                    .iter()
                    .copied()
                    .map(Into::into)
                    .collect(),
                has_other_triggers: turn.has_other_triggers,
                steps: turn.steps.iter().copied().map(Into::into).collect(),
                steps_truncated: turn.steps_truncated,
                rebase_count: turn.rebase_count,
                failed: turn.failed,
            })
            .collect();
        Self {
            version: snapshot.version.into(),
            environment: snapshot.environment.into(),
            voice: snapshot.voice.into(),
            avatar: snapshot.avatar.into(),
            chat: ChatSnapshot {
                rows,
                active_trajectories,
                cancellable_turn_ids,
                history: snapshot.chat.history.into(),
                delivery_requires_reconnect: snapshot.chat.delivery_requires_reconnect,
                messages: snapshot.chat.messages.into_iter().map(Into::into).collect(),
                outbox: snapshot.chat.outbox.into_iter().map(Into::into).collect(),
            },
        }
    }
}
