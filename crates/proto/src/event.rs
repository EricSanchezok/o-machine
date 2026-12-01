// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Immutable tape events, multimodal parts, and model turn structures.

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::capability::CapabilityCall;
use crate::id::{BlobId, JobId, SourceId};
use crate::{Map, Value};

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

/// Identity and routing metadata of an external endpoint, channel, trigger, or node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Authenticated endpoint or account identifier (e.g. `"cli:mac"`, `"feishu:work"`).
    pub id: SourceId,
    /// Endpoint category (e.g. `"cli"`, `"im"`, `"voice"`, `"cron"`, `"node"`, `"plugin"`).
    pub kind: String,
    /// Fine-grained routing or context attributes (e.g. `chat_id`, `thread_id`, window focus).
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
    /// External human, channel, trigger, or `steer` input.
    User { parts: Vec<Part> },
    /// Structured assistant reasoning, message parts, and capability calls.
    Assistant(AssistantTurn),
    /// Output returned from executing a `CapabilityCall`.
    CapabilityResult {
        call_id: String,
        parts: Vec<Part>,
        #[serde(default)]
        is_error: bool,
    },
}

/// Immutable fact persisted on the authoritative cloud `EventStore` tape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Globally monotonic primary-key cursor assigned by `EventStore`.
    pub id: u64,
    /// `None` for the foreground main timeline; `Some(job_id)` for a background job sub-tape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<JobId>,
    /// Associated external channel (`None` for internal background sub-tape steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// Event payload.
    pub kind: EventKind,
    /// `true` if generation was preempted mid-stream before natural completion.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
}
