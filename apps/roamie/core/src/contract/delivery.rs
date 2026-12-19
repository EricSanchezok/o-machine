// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An immutable send intent survives repeated attempts and delayed receipts.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

use super::{
    chat::MessageDraft,
    identifiers::{ChannelEventId, LocalMessageId},
    machine::{ChannelIdentity, SessionId},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingMessage {
    #[serde(default = "proto::Priority::high")]
    pub priority: proto::Priority,
    pub local_message_id: LocalMessageId,
    pub content: MessageDraft,
    pub reply_to: Option<ChannelEventId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MessageDeliveryState {
    Queued,
    Sending,
    OutcomeUnknown,
    Rejected,
    Acknowledged { event_id: ChannelEventId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    pub message: OutgoingMessage,
    pub delivery: MessageDeliveryState,
    pub attempts: u32,
    /// A replay can establish persistence even when the original acknowledgment was lost.
    pub observed_event_id: Option<ChannelEventId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageEnqueueReceipt {
    pub session_id: SessionId,
    pub local_message_id: LocalMessageId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryAttempt {
    pub session_id: SessionId,
    pub local_message_id: LocalMessageId,
    pub attempt_number: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryFailure {
    /// The transport lost the receipt. The cloud may already own the message.
    OutcomeUnknown,
    /// A definitive refusal of this message. Use `OutcomeUnknown` if any earlier attempt
    /// might still have been accepted.
    Rejected,
}

/// The transport consumes the frame and retains the attempt for local failure reporting.
#[derive(PartialEq, Eq)]
pub struct PreparedDelivery {
    pub attempt: DeliveryAttempt,
    pub frame: proto::wire::DataClientFrame,
}

impl std::fmt::Debug for PreparedDelivery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedDelivery")
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

/// Minimal recovery facts supplied by the local storage owner. This is independent of its disk schema.
/// The synchronized cursor is meaningful only alongside the committed channel cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelRecovery {
    pub channel: ChannelIdentity,
    pub last_synchronized_event_id: Option<ChannelEventId>,
    pub outbox: Vec<OutboxEntry>,
}
