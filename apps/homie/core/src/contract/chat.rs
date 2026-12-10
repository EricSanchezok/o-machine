// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Chat timeline contracts mirrored from `Timeline::Channel(source_id)` to Box 2 (`panel`).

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

/// Execution status of a single Foreground capability/tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatToolStatus {
    /// Tool invocation is currently executing.
    Running,
    /// Tool invocation completed normally.
    Ok,
    /// Tool invocation returned an error result.
    Error,
}

/// One non-`send` Foreground tool invocation recorded during a turn and attached to the
/// resulting assistant reply (empty on pure chat turns with zero tool calls).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatToolCall {
    /// Correlation identifier pairing `CapabilityCall` with `CapabilityResult`.
    pub call_id: String,
    /// Tool/capability name (e.g. `"memory_write"`, `"spawn"`, `"workspace_exec"`).
    pub name: String,
    /// Single-line compact preview of primary argument(s) for collapsed step rows.
    pub args_summary: String,
    /// Pretty-printed bounded JSON arguments shown when expanding a single step.
    pub args_json: String,
    /// Current lifecycle status (`running`, `ok`, `error`).
    pub status: ChatToolStatus,
    /// Optional single-line output/error summary shown on the step row.
    pub output_summary: Option<String>,
    /// Optional bounded full output text shown when expanding a single step.
    pub output_text: Option<String>,
    /// Elapsed execution time in milliseconds once completed.
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
}

/// Single persisted or optimistic chat entry shown in `ChatView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    /// Stable event ID (`ev_<id>`) or optimistic idempotency key.
    pub id: String,
    /// Server-assigned monotonic event ID once committed (`None` while optimistic/pending).
    #[ts(type = "number | null")]
    pub event_id: Option<u64>,
    /// Message author role.
    pub role: ChatMessageRole,
    /// Ordered content parts.
    pub parts: Vec<ChatPart>,
    /// Non-`send` Foreground tool invocations executed for this assistant reply.
    #[serde(default)]
    pub tools: Vec<ChatToolCall>,
    /// Unix epoch timestamp in milliseconds.
    #[ts(type = "number")]
    pub timestamp_ms: i64,
    /// `true` while awaiting `DataServerFrame::Ack`.
    pub pending: bool,
    /// `true` if the turn was interrupted/preempted before natural completion.
    pub interrupted: bool,
}

/// Ephemeral live Foreground telemetry displayed while a turn is actively working.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct StreamPreview {
    /// Whether a Foreground turn is currently executing on `oms`.
    pub active: bool,
    /// `true` during silent post-`send` wrap-up (hides redundant thinking unless a new tool runs).
    pub silent: bool,
    /// Active turn sequence ID reported by `DataServerFrame::Stream`.
    #[ts(type = "number | null")]
    pub turn_id: Option<u64>,
    /// Live internal reasoning/monologue buffer (viewable only if expanded during live thinking).
    pub thinking_text: String,
    /// Ordered non-`send` tool calls running or completed in the current live phase.
    pub steps: Vec<ChatToolCall>,
    /// Most recently active capability name (including `"send"` for Pet delivery posture).
    pub active_capability: Option<String>,
    /// Optional non-fatal stream error diagnostic.
    pub last_error: Option<String>,
}

/// Read-only chat state snapshot pushed to `apps/homie/web`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSnapshot {
    /// Ordered user-visible channel messages (ascending chronological order).
    pub messages: Vec<ChatMessage>,
    /// Live ephemeral streaming telemetry.
    pub stream: StreamPreview,
    /// Whether older persisted messages remain available for `load_history`.
    pub has_more_history: bool,
    /// Oldest loaded server event ID (`before_id` cursor for `load_history`).
    #[ts(type = "number | null")]
    pub oldest_event_id: Option<u64>,
}

/// Payload submitted by the `panel` composer to send a user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageInput {
    /// UTF-8 message body.
    pub text: String,
    /// Optional local file paths to upload via `BlobsApi::upload`.
    #[serde(default)]
    pub attachment_paths: Vec<String>,
    /// Send with `Priority::Urgent` (barge-in preemption) instead of default `Priority::High`.
    #[serde(default)]
    pub urgent: bool,
}

/// Cursor input for paginating older persisted `Timeline::Channel` messages.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistoryInput {
    /// Load messages strictly older than this server `event_id` (`None` fetches latest page).
    #[ts(type = "number | null")]
    pub before_id: Option<u64>,
    /// Optional page size cap (defaults to `50`).
    pub limit: Option<u32>,
}

/// Query input for keyword search across Homie's persisted channel timeline (`event.search`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSearchInput {
    /// Keyword substring to search for.
    pub query: String,
    /// Optional maximum number of matched messages to return (defaults to `25`).
    pub limit: Option<u32>,
}

/// Result returned by `homie_chat_search`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSearchResult {
    /// Matched messages in descending/server order.
    pub matches: Vec<ChatMessage>,
    /// Whether additional matches exist before `next_before_id`.
    pub has_more: bool,
    /// Cursor for continuing search pagination.
    #[ts(type = "number | null")]
    pub next_before_id: Option<u64>,
}
