// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party federated O-Machine contact extension.

pub mod contract;
pub mod env;

#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
mod service;
#[cfg(feature = "host")]
pub mod store;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

pub use contract::{
    CLIENT_OPERATIONS, CONTACT_CONTROL_NAMESPACE, CONTACT_EXTENSION_ID, CONTACT_FOREGROUND_GROUP,
    CONTACT_GROUP, CONTACT_MEMORY_GROUP, ContactError, FOREGROUND_PROFILE_ID, Result,
    SIGNAL_MESSAGE_RECEIVED, TOOL_FOREGROUND_CONTACTS_LIST, TOOL_FOREGROUND_CONVERSATION_READ,
    TOOL_FOREGROUND_INVITE_ACCEPT, TOOL_FOREGROUND_INVITE_CREATE, TOOL_FOREGROUND_MESSAGE_SEND,
    TOOL_FOREGROUND_MESSAGE_STATUS, TOOL_MEMORY_RECALL, TOOL_REPLY,
};
#[cfg(feature = "host")]
pub use handler::ContactManager;
#[cfg(feature = "host")]
pub use service::ContactRuntimeConfig;
#[cfg(feature = "host")]
pub use store::{
    InboundInsertOutcome, InvitationRedemptionOutcome, OutboundDeliveryStatus,
    OutboundMessageSummary, OutboundQueueOutcome, QueuedOutboundMessage, SqliteContactStore,
};
