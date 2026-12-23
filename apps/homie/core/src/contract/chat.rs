// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-IM channel timeline contracts mirrored from `Timeline::Channel(source_id)` to Box 2 (`panel`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Author role of a rendered chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatMessageRole {
    /// Incoming message directed at Foreground or a specialist Bot.
    User,
    /// Explicit response delivered by Foreground (`send`) or a specialist Bot.
    Assistant,
    /// Local system notice (connection / status boundary).
    System,
}

/// Semantic origin category for incoming non-self `User` messages across Chat and Bot timelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessageOriginKind {
    /// Delegated by Foreground (`主脑`).
    Foreground,
    /// Sent by a sibling specialist Bot (`分身`).
    Bot,
    /// Triggered by scheduler / cron (`定时任务`).
    Scheduler,
    /// Sent from an external CLI session (`CLI`).
    Cli,
    /// Sent from another paired control/channel client (`终端`).
    ExternalClient,
    /// Emitted by another host extension (`扩展`).
    Extension,
    /// Emitted by the kernel or runtime system (`系统`).
    System,
}

/// Feather-light origin attribution attached to non-self incoming `User` messages (`None` for the
/// current Homie client's own messages and all assistant/system entries).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MessageOrigin {
    /// Semantic sender category formatted into concise UI copy on the frontend.
    pub kind: MessageOriginKind,
    /// Optional concise disambiguating name (e.g. device label, sibling Bot name, extension ID).
    pub label: Option<String>,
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
    /// A complete interactive answer. Resources are fetched only by the native runtime.
    Presentation {
        /// Content address of the presentation document.
        document_id: String,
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

/// Honest per-message IM delivery & concurrent trajectory processing status for user messages.
///
/// Historical and answered messages settle cleanly to [`ChatDeliveryState::Settled`] so the
/// timeline stays clutter-free like iMessage / Telegram / Feishu.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ChatDeliveryState {
    /// Historical or answered message (renders zero status badges).
    #[default]
    Settled,
    /// Optimistically submitted locally, awaiting `DataServerFrame::Ack`.
    Sending,
    /// Persisted and acknowledged by `oms`, awaiting `TrajectoryBound` pickup.
    Delivered,
    /// Picked up by live Foreground trajectory `turn_id` ("已读 · 处理中"); individually cancellable.
    Processing {
        /// Active Foreground trajectory sequence ID owning this message.
        #[ts(type = "number")]
        turn_id: u64,
    },
    /// Bound trajectory or pre-Ack submission failed without delivering a reply.
    Failed {
        /// Concise failure explanation.
        message: String,
    },
}

/// Coalesced human-facing IM presence across all concurrently active Foreground trajectories.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatPresenceKind {
    /// No active Foreground trajectories.
    #[default]
    Idle,
    /// Foreground is reasoning over one or more incoming messages.
    Thinking,
    /// Foreground is consulting capabilities or extensions in the background.
    Working,
    /// Foreground is composing/delivering an outbound reply.
    Replying,
}

/// Pure-IM aggregate Foreground activity indicator (zero raw tool traces or monologue walls).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatActivity {
    /// Number of concurrently active non-silent Foreground trajectories (`0` when idle).
    pub active_count: u32,
    /// Highest-priority human-friendly presence across active trajectories.
    pub kind: ChatPresenceKind,
    /// Most recent unbound failure (e.g. proactive/heartbeat turn error) if any.
    pub last_error: Option<String>,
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
    /// Optional same-channel causal reply target (`Event::id` on `Timeline::Channel`).
    #[serde(default)]
    #[ts(type = "number | null")]
    pub reply_to: Option<u64>,
    /// Message author role.
    pub role: ChatMessageRole,
    /// Optional non-self origin attribution (`None` for this Homie client and assistant replies).
    #[serde(default)]
    pub origin: Option<MessageOrigin>,
    /// Ordered content parts.
    pub parts: Vec<ChatPart>,
    /// Unix epoch timestamp in milliseconds.
    #[ts(type = "number")]
    pub timestamp_ms: i64,
    /// `true` while awaiting `DataServerFrame::Ack`.
    pub pending: bool,
    /// `true` if the turn was interrupted/preempted before natural completion.
    pub interrupted: bool,
    /// Live IM delivery/processing status for in-flight or failed user messages.
    #[serde(default)]
    pub delivery: ChatDeliveryState,
}

/// Reactive timeline snapshot pushed to `apps/homie/web` on every channel update.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSnapshot {
    /// Chronologically ordered channel messages.
    pub messages: Vec<ChatMessage>,
    /// Pure-IM live Foreground presence across concurrent trajectories.
    pub activity: ChatActivity,
    /// Whether older history pages exist before [`Self::oldest_event_id`].
    pub has_more_history: bool,
    /// Lowest committed event ID currently loaded (pagination cursor).
    #[ts(type = "number | null")]
    pub oldest_event_id: Option<u64>,
}

/// Payload for submitting a user message over `WS /v1/data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageInput {
    /// UTF-8 message text (may be empty if `upload_ids` is non-empty).
    pub text: String,
    /// Optional staged Domain 11 upload IDs (`upl_<seq>`) that must already be in `ready` state.
    #[serde(default)]
    pub upload_ids: Vec<String>,
    /// Submit with `Priority::Urgent` preemption instead of default `Priority::High`.
    #[serde(default)]
    pub urgent: bool,
    /// Optional same-channel `Event::id` being explicitly replied to (`Spec 0029`).
    #[serde(default)]
    #[ts(type = "number | null")]
    pub reply_to: Option<u64>,
}

/// Pagination request for loading older channel messages (`event.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistoryInput {
    /// Exclusive upper bound `Event::id` (`None` fetches the latest page).
    #[ts(type = "number | null")]
    pub before_id: Option<u64>,
    /// Maximum messages to return (`1..=100`, default `50`).
    pub limit: Option<u32>,
}

/// Full-text search request over `Timeline::Channel(source_id)` (`event.search`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSearchInput {
    /// Non-empty search query string.
    pub query: String,
    /// Maximum matches to return (`1..=50`, default `25`).
    pub limit: Option<u32>,
}

/// Search matches returned by `homie_chat_search`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChatSearchResult {
    /// Matching channel messages ordered newest-first.
    pub matches: Vec<ChatMessage>,
    /// Whether additional search results exist before [`Self::next_before_id`].
    pub has_more: bool,
    /// Cursor event ID for fetching older matches.
    #[ts(type = "number | null")]
    pub next_before_id: Option<u64>,
}
