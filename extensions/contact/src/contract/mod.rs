// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Public portable Contact extension contract.

pub mod rpc;

use thiserror::Error;

pub use proto::ContactClientRequest;
pub use rpc::{
    ContactRevokeRequest, ContactSummary, ConversationAttachmentSummary,
    ConversationMessageDirection, ConversationMessageSummary, ConversationReadRequest,
    GatewayInvitationRedemptionRequest, GatewayInvitationRedemptionResponse, GatewayReceiveRequest,
    GatewayReceiveResponse, InboxListRequest, InboxMessageSummary, InvitationAcceptRequest,
    InvitationCreateRequest, InvitationCreateResponse, MessageDeliveryStatus, MessageSendRequest,
    MessageSendResponse, MessageStatusRequest, MessageStatusResponse, PeerNicknameSetRequest,
    PeerPolicySetRequest, ProfileInitRequest, ProfileInitResponse, ProfileOperationsSetRequest,
    ProfileRevokeRequest,
};

/// Canonical extension identifier.
pub const CONTACT_EXTENSION_ID: &str = "contact";
/// Bot-only capability group.
pub const CONTACT_GROUP: &str = "contact";
/// Foreground-only owner actions exposed while the Contact extension is running.
pub const CONTACT_FOREGROUND_GROUP: &str = "contact_foreground";
/// Separate Bot capability group granted only when local Memory consent is enabled.
pub const CONTACT_MEMORY_GROUP: &str = "contact_memory";
/// Internal owner profile used by Foreground-created Contact relationships.
pub const FOREGROUND_PROFILE_ID: &str = "foreground";
/// Bot tool for sending an explicit reply to its bound peer and thread.
pub const TOOL_REPLY: &str = "reply";
/// Foreground tool for listing accepted contacts.
pub const TOOL_FOREGROUND_CONTACTS_LIST: &str = "contacts_list";
/// Foreground tool for creating a one-time invitation link.
pub const TOOL_FOREGROUND_INVITE_CREATE: &str = "invite_create";
/// Foreground tool for accepting a one-time invitation link.
pub const TOOL_FOREGROUND_INVITE_ACCEPT: &str = "invite_accept";
/// Foreground tool for sending an explicit text message.
pub const TOOL_FOREGROUND_MESSAGE_SEND: &str = "message_send";
/// Foreground tool for checking one outbound message's delivery state.
pub const TOOL_FOREGROUND_MESSAGE_STATUS: &str = "message_status";
/// Foreground tool for explicitly reading one accepted contact's recent conversation.
pub const TOOL_FOREGROUND_CONVERSATION_READ: &str = "conversation_read";
/// Bot tool for bounded recall from this O-Machine's curated Memory banks.
pub const TOOL_MEMORY_RECALL: &str = "memory_recall";
/// Contact Control Plane namespace.
pub const CONTACT_CONTROL_NAMESPACE: &str = "contact";
/// Signal topic for bounded contact delivery state.
pub const SIGNAL_MESSAGE_RECEIVED: &str = "contact.message.received";

pub const CONTROL_PROFILE_INIT: &str = "profile.init";
pub const CONTROL_PROFILE_REVOKE: &str = "profile.revoke";
pub const CONTROL_PROFILE_OPERATIONS_SET: &str = "profile.operations.set";
pub const CONTROL_INVITE_CREATE: &str = "invite.create";
pub const CONTROL_INVITE_ACCEPT: &str = "invite.accept";
pub const CONTROL_CONTACTS_LIST: &str = "contacts.list";
pub const CONTROL_POLICY_SET: &str = "policy.set";
pub const CONTROL_CONTACT_REVOKE: &str = "contact.revoke";
pub const CONTROL_INBOX_LIST: &str = "inbox.list";
pub const CONTROL_NICKNAME_SET: &str = "nickname.set";
pub const CONTROL_CLIENT_DISPATCH: &str = "client.dispatch";
pub const CONTROL_GATEWAY_RECEIVE: &str = "gateway.receive";
pub const CONTROL_GATEWAY_REDEEM_INVITATION: &str = "gateway.redeem_invitation";

/// Explicit client actions accepted by a named local profile.
pub const CLIENT_OPERATIONS: &[&str] = &[
    "contacts.list",
    "invite.create",
    "invite.accept",
    "message.send",
    "message.status",
    "inbox.list",
    "conversation.read",
];

/// Default inbox page size.
pub const DEFAULT_INBOX_LIMIT: usize = 20;
/// Maximum inbox page size.
pub const MAX_INBOX_LIMIT: usize = 100;
/// Maximum profile name length.
pub const MAX_PROFILE_NAME_BYTES: usize = 64;
/// Maximum Contact text-part UTF-8 bytes.
pub const MAX_MESSAGE_TEXT_BYTES: usize = 256 * 1024;

/// Contact extension domain errors.
#[derive(Debug, Error)]
pub enum ContactError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("policy denied: {0}")]
    PolicyDenied(String),
    #[error("transport: {0}")]
    Transport(String),
    #[error("storage: {0}")]
    Storage(String),
    #[error("identity verification failed: {0}")]
    Identity(String),
    #[error("internal error: {0}")]
    Internal(String),
}

/// Contact extension result type.
pub type Result<T> = std::result::Result<T, ContactError>;

impl ContactError {
    /// Stable error code suitable for CLI output and protocol responses.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::Unauthorized(_) => "unauthorized",
            Self::NotFound(_) => "not_found",
            Self::PolicyDenied(_) => "policy_denied",
            Self::Transport(_) => "transport_error",
            Self::Storage(_) => "storage_error",
            Self::Identity(_) => "identity_error",
            Self::Internal(_) => "internal_error",
        }
    }
}
