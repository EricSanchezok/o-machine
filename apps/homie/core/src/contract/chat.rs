// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Chat timeline contracts mirrored from `Timeline::Channel(source_id)` to the `panel` chat view.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Author role of a rendered chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatMessageRole {
    /// Message submitted by the local user.
    User,
    /// Explicit response delivered by Foreground via `send`.
    Assistant,
    /// Local system notice (connection / status boundary).
    System,
}

/// Renderable content segment inside a [`ChatMessage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ChatPart {
    /// Markdown or plain text body rendered via `streamdown`.
    Text {
        /// UTF-8 Markdown content.
        text: String,
    },
    /// Media or file attachment referencing `BlobStore` (resolved via `blob.presign` tickets).
    Attachment {
        /// Content-addressed blob identifier.
        blob_id: String,
        /// MIME content type.
        mime: String,
        /// Optional filename label.
        name: Option<String>,
        /// Optional short-lived presigned URL for native rendering.
        presigned_url: Option<String>,
    },
}

/// Single persisted or optimistic chat entry shown in `ChatView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    /// Stable event or optimistic message key.
    pub id: String,
    /// Message author role.
    pub role: ChatMessageRole,
    /// Ordered content parts.
    pub parts: Vec<ChatPart>,
    /// Unix epoch timestamp in milliseconds.
    #[ts(type = "number")]
    pub timestamp_ms: i64,
    /// `true` while awaiting `DataServerFrame::Ack`.
    pub pending: bool,
}

/// Ephemeral live Foreground telemetry displayed while a turn is active.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct StreamPreview {
    /// Whether a Foreground turn is currently streaming.
    pub active: bool,
    /// Optional ephemeral reasoning summary snippet.
    pub reasoning_text: String,
    /// Optional ephemeral streamed text preview.
    pub text_preview: String,
}

/// Read-only chat state snapshot pushed to `apps/homie/web`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSnapshot {
    /// Ordered user-visible channel messages.
    pub messages: Vec<ChatMessage>,
    /// Live ephemeral streaming telemetry.
    pub stream: StreamPreview,
    /// Whether older messages remain available on `oms` for cursor pagination.
    pub has_more_history: bool,
}

/// Payload submitted by the `panel` composer to send a user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageInput {
    /// UTF-8 message body.
    pub text: String,
    /// Optional local file paths to upload via `BlobsApi::upload`.
    pub attachment_paths: Vec<String>,
    /// Send with `Priority::Urgent` (barge-in preemption) instead of default `Priority::High`.
    pub urgent: bool,
}
