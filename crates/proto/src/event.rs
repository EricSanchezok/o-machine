// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Immutable tape events, four-tier scheduling `Priority`, three-timeline `EventStream` partitions,
//! multimodal `Part`s, and model turn structures.

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::capability::{CapabilityCall, format_capability_error};
use crate::id::{BlobId, BotId, SourceId};
use crate::{Map, Value};

/// Unified four-tier scheduling priority shared across `PriorityInbox` on Foreground and Bots.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Background housekeeping, cron triggers, and low-urgency telemetry notes.
    Low,
    /// Default priority for inter-agent `talk` tasks and routine Bot reports.
    #[default]
    Normal,
    /// Default priority for ordinary human inputs and kernel Bot failure alerts.
    High,
    /// Preemptive priority immediately cancelling the receiver's active step (`PreemptStep`).
    Urgent,
}

impl Priority {
    /// Serde default helper returning [`Priority::High`] for external human `DataClientFrame::Send`.
    #[inline]
    pub const fn high() -> Self {
        Self::High
    }
}

/// Orthogonal `EventStore` timeline partition owning an [`Event`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum EventStream {
    /// Singleton Foreground mind consciousness and tool-orchestration tape.
    #[default]
    Foreground,
    /// Isolated consciousness and tool-execution tape of a specialist `Bot`.
    Bot(BotId),
    /// User-visible conversation ledger of an external endpoint channel (`DataClientFrame::Sync`).
    Channel(SourceId),
}

/// Unified content unit shared across events, contexts, and capability outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// Plain or Markdown UTF-8 text segment.
    Text { text: String },
    /// Reference to a content-addressed binary asset in `BlobStore`.
    Blob {
        id: BlobId,
        mime: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Structured extension payload (interactive cards, approval actions, custom metadata).
    Data { kind: String, payload: Value },
}

impl Part {
    /// Constructs a [`Part::Text`] segment.
    #[inline]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// Constructs a [`Part::Blob`] reference.
    #[inline]
    pub fn blob(id: BlobId, mime: impl Into<String>, name: Option<String>) -> Self {
        Self::Blob {
            id,
            mime: mime.into(),
            name,
        }
    }

    /// Constructs a [`Part::Data`] structured payload.
    #[inline]
    pub fn data(kind: impl Into<String>, payload: Value) -> Self {
        Self::Data {
            kind: kind.into(),
            payload,
        }
    }

    /// Borrows the UTF-8 slice when `self` is [`Part::Text`], or `None` for binary/data parts.
    #[inline]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text.as_str()),
            Self::Blob { .. } | Self::Data { .. } => None,
        }
    }
}

/// Structured execution result returned by a capability invocation, preserving multimodal
/// [`Part`]s and explicit domain-error status end-to-end across local and remote seams.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityOutput {
    /// Output content parts (text, binary blob references, or structured data).
    #[serde(default)]
    pub parts: Vec<Part>,
    /// `true` when the capability returned a semantic/domain error for the calling agent.
    #[serde(default)]
    pub is_error: bool,
}

impl CapabilityOutput {
    /// Constructs a successful [`CapabilityOutput`] carrying `parts`.
    #[inline]
    #[must_use]
    pub const fn ok(parts: Vec<Part>) -> Self {
        Self {
            parts,
            is_error: false,
        }
    }

    /// Constructs a single-text successful [`CapabilityOutput`].
    #[inline]
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::ok(vec![Part::text(text)])
    }

    /// Constructs a semantic error [`CapabilityOutput`] carrying `parts` (`is_error = true`).
    #[inline]
    #[must_use]
    pub const fn error(parts: Vec<Part>) -> Self {
        Self {
            parts,
            is_error: true,
        }
    }

    /// Constructs a single-text semantic error [`CapabilityOutput`] tagged via
    /// [`format_capability_error`].
    #[inline]
    #[must_use]
    pub fn error_text(code: &str, message: impl AsRef<str>) -> Self {
        Self::error(vec![Part::text(format_capability_error(
            code,
            message.as_ref(),
        ))])
    }
}

/// Raw binary payload transferred over the Control Plane and stored in `BlobStore`.
///
/// Intentionally omits `Serialize` and `Deserialize` so binary assets are never
/// accidentally JSON-encoded as integer byte arrays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobData {
    /// Standard IANA MIME media type (e.g. `"image/png"`, `"audio/ogg"`).
    pub mime: String,
    /// Optional original filename.
    pub name: Option<String>,
    /// Reference-counted zero-copy byte buffer.
    pub bytes: Bytes,
}

impl BlobData {
    /// Constructs a binary payload from raw bytes and MIME metadata.
    #[inline]
    pub fn new(mime: impl Into<String>, name: Option<String>, bytes: impl Into<Bytes>) -> Self {
        Self {
            mime: mime.into(),
            name,
            bytes: bytes.into(),
        }
    }
}

/// Identity and routing metadata of an external endpoint, channel, trigger, or sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Authenticated endpoint or actor identifier (e.g. `"cli:mac"`, `"feishu:work"`, `"bot:bot_1"`).
    pub id: SourceId,
    /// Endpoint category (e.g. `"cli"`, `"im"`, `"voice"`, `"cron"`, `"node"`, `"bot"`, `"kernel"`).
    pub kind: String,
    /// Fine-grained routing or context attributes (e.g. `chat_id`, `thread_id`, `bot_name`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

impl Source {
    /// Constructs a [`Source`] with empty extension metadata.
    #[inline]
    pub fn new(id: SourceId, kind: impl Into<String>) -> Self {
        Self {
            id,
            kind: kind.into(),
            meta: Map::new(),
        }
    }
}

/// Model reasoning block and optional cryptographic verification signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    /// Optional human-readable reasoning summary or chain-of-thought text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional provider signature required for multi-turn reasoning continuity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// Single structured step emitted by an `Oracle` model turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantTurn {
    /// Visible output content parts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
    /// Reasoning blocks produced during this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning: Vec<ReasoningBlock>,
    /// Capability invocations requested by the model in this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<CapabilityCall>,
}

/// Discriminated cognitive or action payload shared by `EventStore` and `Context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// External human, channel, trigger, or inter-agent `talk` input (strictly `User` role).
    User { parts: Vec<Part> },
    /// Structured assistant reasoning, message parts, and capability calls generated by this agent.
    Assistant(AssistantTurn),
    /// Output returned from executing a `CapabilityCall`.
    CapabilityResult {
        call_id: String,
        parts: Vec<Part>,
        #[serde(default)]
        is_error: bool,
    },
}

impl EventKind {
    /// Only conversational messages can carry a presentation. Tool output is an observation.
    #[must_use]
    pub fn message_parts(&self) -> &[Part] {
        match self {
            Self::User { parts } => parts,
            Self::Assistant(turn) => &turn.parts,
            Self::CapabilityResult { .. } => &[],
        }
    }
}

/// Immutable fact persisted on the authoritative cloud `EventStore` tape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Globally monotonic primary-key cursor assigned by `EventStore`.
    pub id: u64,
    /// Owning timeline partition (`Foreground`, `Bot(id)`, or `Channel(id)`).
    #[serde(default)]
    pub stream: EventStream,
    /// Associated external channel or actor origin (`None` for purely internal assistant/tool steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// Event payload.
    pub kind: EventKind,
    /// `true` if generation or tool execution was preempted mid-step before natural completion.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// Optional caller-supplied idempotency correlation key persisted on this event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Optional same-channel causal reply target (`Event::id` on the same `EventStream::Channel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
}

/// Projects a raw stored `idempotency_key` onto the public wire [`Event::idempotency_key`].
///
/// On [`EventStream::Foreground`], passive `event.append` namespaces stored keys internally as
/// `"{source_id.len()}:{source_id}:{raw_key}"` to prevent cross-source deduplication collisions;
/// this helper deterministically strips that internal prefix so callers always observe their
/// original key across all three timelines.
#[must_use]
pub fn expose_event_idempotency_key(
    stream: &EventStream,
    source: Option<&Source>,
    stored_key: Option<&str>,
) -> Option<String> {
    let raw = stored_key?;
    if matches!(stream, EventStream::Foreground) {
        if raw.starts_with("kernel:") {
            return None;
        }
        if let Some(src) = source {
            let src_id = src.id.as_str();
            let prefix = format!("{}:{src_id}:", src_id.len());
            if let Some(stripped) = raw.strip_prefix(&prefix) {
                return Some(stripped.to_owned());
            }
        }
    }
    Some(raw.to_owned())
}

/// Input trigger that initiated or was coalesced into a Foreground trajectory.
///
/// Covers every `EventKind::User` input delivered to Foreground's `PriorityInbox`:
/// human channel messages (carrying both `source` and `channel_event_id`), specialist
/// `Bot` reports (`source = Some(bot:...)`, `channel_event_id = None`), and extension or
/// scheduler triggers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrajectoryTrigger {
    /// Originating endpoint, channel, Bot, or extension actor (`None` when anonymous).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// Persisted `Event::id` on `EventStream::Channel(source.id)` when triggered by a
    /// channel ledger message (`None` for non-channel inputs such as Bot `talk` reports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_event_id: Option<u64>,
}

impl TrajectoryTrigger {
    /// Constructs a [`TrajectoryTrigger`] from optional origin metadata and channel ledger event ID.
    #[inline]
    #[must_use]
    pub const fn new(source: Option<Source>, channel_event_id: Option<u64>) -> Self {
        Self {
            source,
            channel_event_id,
        }
    }
}

/// Transient incremental mind-telemetry frame emitted during live Foreground or Bot turns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamFrame {
    /// Binds a live trajectory `turn_id` to one or more `EventKind::User` input triggers and
    /// its pinned committed history version (`v_u`). Emitted on trajectory start and again
    /// whenever a single-conflict arrival is absorbed mid-flight.
    TrajectoryBound {
        triggers: Vec<TrajectoryTrigger>,
        base_version: u64,
    },
    /// Signals that this speculative trajectory was superseded and merged into `into_turn_id`
    /// (immediately followed by `StreamFrame::End { event_id: None }`).
    TrajectoryCoalesced { into_turn_id: u64 },
    /// Signals that this speculative trajectory hit a validation conflict, discarded its
    /// uncommitted speculative draft and staged actions, and restarted on `base_version`.
    TrajectoryRebased { base_version: u64, retry: u32 },
    /// Incremental monologue text slice.
    Text { text: String },
    /// Incremental reasoning slice.
    Reasoning { text: String },
    /// Live notification that the agent initiated a capability call.
    CapabilityCall {
        call_id: String,
        name: String,
        args: Value,
    },
    /// Live notification carrying the completed (or speculatively staged) output of a capability call.
    CapabilityResult {
        call_id: String,
        name: String,
        parts: Vec<Part>,
        #[serde(default)]
        is_error: bool,
        /// `true` when this `Deferrable` capability was buffered in the trajectory's private
        /// staging buffer (`B_u`) rather than released against external state yet.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        staged: bool,
    },
    /// Turn-scoped failure notification emitted prior to `StreamFrame::End { event_id: None }`.
    Error {
        code: String,
        message: String,
        retryable: bool,
    },
    /// Stream termination marker (`Some(id)` anchors a persisted `Event`; `None` closes uncommitted).
    End {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event_id: Option<u64>,
    },
}

impl StreamFrame {
    /// Returns `true` for high-frequency incremental token deltas (`Text` / `Reasoning`) that may
    /// shed under Data Plane session backpressure while reserving reliable slots for lifecycle,
    /// capability, error, and end markers.
    #[inline]
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Text { .. } | Self::Reasoning { .. })
    }
}
