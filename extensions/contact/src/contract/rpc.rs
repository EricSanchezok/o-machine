// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed management and transport payloads for `contact@1.0`.

use proto::{
    ContactAttachment, ContactGatewayIngress, ContactGatewayReceipt, ContactInvitation,
    ContactInvitationLink, ContactInvitationRedemption, ContactInvitationRedemptionReceipt,
    ContactRelationship, MachineId,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Input to `profile.init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileInitRequest {
    /// Local profile name, also used as its stable profile identifier.
    pub name: String,
    /// Optional allowlist of recipient machine identities.
    #[serde(default)]
    pub allowed_contacts: Vec<MachineId>,
    /// Operations granted to this CLI profile.
    #[serde(default = "default_profile_operations")]
    pub allowed_operations: Vec<String>,
}

/// One-time profile initialization result. The credential is shown only once.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInitResponse {
    /// Stable local profile identifier.
    pub profile_id: String,
    /// Random bearer credential for `POST /v1/contact/client`.
    pub credential: String,
    /// Allowed remote Contact client operations.
    pub allowed_operations: Vec<String>,
}

impl fmt::Debug for ProfileInitResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProfileInitResponse")
            .field("profile_id", &self.profile_id)
            .field("credential", &"[REDACTED]")
            .field("allowed_operations", &self.allowed_operations)
            .finish()
    }
}

/// Input to `profile.revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRevokeRequest {
    /// Profile to revoke.
    pub profile_id: String,
}

/// Input to the operator-authorized `profile.operations.set` action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileOperationsSetRequest {
    /// Active local client profile to update.
    pub profile_id: String,
    /// Complete replacement set of operations granted to that profile.
    pub allowed_operations: Vec<String>,
}

/// Input to `invite.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvitationCreateRequest {
    /// Inviter's authorized local client profile.
    pub profile_id: String,
}

/// Signed invitation returned to the local profile once.
pub type InvitationCreateResponse = ContactInvitation;

/// Input to `invite.accept`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvitationAcceptRequest {
    /// Compact invitation link copied from the other O-Machine.
    pub invitation: ContactInvitationLink,
}

/// Input to the bounded, explicit local conversation reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationReadRequest {
    /// Accepted contact whose conversation is being opened.
    pub peer_machine_id: MachineId,
    /// Optional conversation to show; otherwise the newest contact conversation is returned.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Maximum messages returned (`1..=20`).
    #[serde(default = "default_inbox_limit")]
    pub limit: usize,
}

/// Direction of a locally viewed conversation message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationMessageDirection {
    Incoming,
    Outgoing,
}

/// Bounded attachment metadata shown by the explicit local conversation CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationAttachmentSummary {
    pub mime_type: String,
    pub byte_length: usize,
    pub name: Option<String>,
}

/// One message in an explicitly opened local CLI conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationMessageSummary {
    pub message_id: String,
    pub thread_id: String,
    pub direction: ConversationMessageDirection,
    pub created_at_utc: String,
    pub text: String,
    pub attachments: Vec<ConversationAttachmentSummary>,
    pub delivery_status: Option<MessageDeliveryStatus>,
}

/// Input to `policy.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerPolicySetRequest {
    /// Contact's verified machine identity.
    pub machine_id: MachineId,
    /// Relationship classification assigned by this receiver.
    pub relationship: ContactRelationship,
    /// Whether the peer may deliver messages.
    pub allow_messages: bool,
    /// Whether bounded attachments are allowed.
    pub allow_attachments: bool,
    /// Whether this accepted peer may use the local Memory bridge when it is available.
    pub memory_enabled: bool,
    /// Additional capability groups granted to Bots for this accepted contact.
    #[serde(default)]
    pub allowed_capability_groups: Vec<String>,
}

/// Input to `contact.revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactRevokeRequest {
    /// Contact machine identity to block and revoke.
    pub machine_id: MachineId,
}

/// Input to `nickname.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerNicknameSetRequest {
    /// Verified contact identity whose local nickname changes.
    pub machine_id: MachineId,
    /// New receiver-local nickname, or `None` to remove it.
    pub nickname: Option<String>,
}

/// Input to `message.send`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageSendRequest {
    /// Authorized sender-side CLI profile.
    pub profile_id: String,
    /// Accepted recipient's machine identity.
    pub recipient_machine_id: MachineId,
    /// Stable caller-generated ID retained across request retries.
    #[serde(default)]
    pub message_id: Option<String>,
    /// Text body included in each Contact message.
    pub text: String,
    /// Optional inline attachments, validated against the shared MIME and size limits.
    #[serde(default)]
    pub attachments: Vec<ContactAttachment>,
    /// Optional conversation identifier; a new one is generated when absent.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Optional causal message being answered.
    #[serde(default)]
    pub reply_to: Option<String>,
}

/// Durable delivery state of an outbound Contact message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDeliveryStatus {
    /// Recipient Gateway confirmed durable inbox persistence.
    Delivered,
    /// The local O-Machine retained the message for bounded retry.
    Queued,
    /// The recipient refused delivery.
    Rejected,
    /// The signed message expired before delivery.
    Expired,
}

/// Receipt from `message.send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSendResponse {
    /// Message ID used for retry idempotency.
    pub message_id: String,
    /// Current durable delivery state; use `message.status` to inspect the full record.
    pub status: MessageDeliveryStatus,
}

/// Input to the bounded `message.status` query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageStatusRequest {
    /// Message identifier returned by `message.send`.
    pub message_id: String,
}

/// Non-sensitive outbound delivery state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageStatusResponse {
    /// Durable message identifier.
    pub message_id: String,
    /// Recipient machine.
    pub recipient_machine_id: MachineId,
    /// Current durable delivery state.
    pub status: MessageDeliveryStatus,
    /// Number of persisted retries, including failed endpoint identity checks.
    pub attempts: u32,
    /// Signed message expiry in RFC 3339 UTC.
    pub expires_at_utc: String,
}

/// Input to the bounded `inbox.list` view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxListRequest {
    /// Maximum messages returned (`1..=100`).
    #[serde(default = "default_inbox_limit")]
    pub limit: usize,
    /// Optional peer filter.
    #[serde(default)]
    pub peer_machine_id: Option<MachineId>,
}

/// Bounded, non-secret inbox status row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxMessageSummary {
    /// Durable message identifier.
    pub message_id: String,
    /// Verified sender machine identity.
    pub sender_machine_id: MachineId,
    /// Sender profile attribution.
    pub sender_profile_id: String,
    /// Conversation identifier.
    pub thread_id: String,
    /// Receive time in RFC 3339 UTC.
    pub received_at_utc: String,
    /// Processing state (`pending`, `routed`, `rejected`).
    pub status: String,
}

/// Narrow Gateway-to-extension delivery request for a signed peer envelope.
pub type GatewayReceiveRequest = ContactGatewayIngress;
/// Durable-acceptance receipt returned to the Gateway.
pub type GatewayReceiveResponse = ContactGatewayReceipt;

/// Signed invitation redemption handled by the inviter's Gateway.
pub type GatewayInvitationRedemptionRequest = ContactInvitationRedemption;
/// Receipt for a single-use invitation redemption.
pub type GatewayInvitationRedemptionResponse = ContactInvitationRedemptionReceipt;

/// Output from `contacts.list`.
#[allow(clippy::struct_excessive_bools)] // These booleans are independent receiver policy switches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactSummary {
    /// Verified O-Machine identity.
    pub machine_id: MachineId,
    /// Display name from the verified signed identity profile.
    pub display_name: Option<String>,
    /// Receiver-local nickname, never shared with the peer.
    pub local_nickname: Option<String>,
    /// Receiver-assigned relationship level.
    pub relationship: ContactRelationship,
    /// Whether inbound delivery is enabled.
    pub allow_messages: bool,
    /// Whether attachments are permitted.
    pub allow_attachments: bool,
    /// Whether the local owner enabled Memory recall for this accepted contact.
    pub memory_enabled: bool,
    /// Whether the relationship is pending acceptance.
    pub pending: bool,
    /// Owner-selected additional Bot capability groups for this relationship.
    pub allowed_capability_groups: Vec<String>,
}

fn default_profile_operations() -> Vec<String> {
    vec![
        "contacts.list".to_owned(),
        "invite.create".to_owned(),
        "invite.accept".to_owned(),
        "message.send".to_owned(),
        "message.status".to_owned(),
        "inbox.list".to_owned(),
    ]
}

const fn default_inbox_limit() -> usize {
    20
}
