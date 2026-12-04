// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Orthogonal wire frames for the Data, Control, and Capability planes.

use serde::{Deserialize, Serialize};

use crate::capability::CapabilityGroup;
use crate::event::{Event, Part, Priority, Source};
use crate::{Map, Value};

/// Data Plane client-to-cloud frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DataClientFrame {
    /// Paginated catch-up request for channel-ledger events scoped to this connection's `SourceId`.
    Sync { since_id: u64, limit: u32 },
    /// Idempotent submission of new input parts (defaults to `Priority::High`; pass `Urgent` for barge-in).
    ///
    /// Identity fields (`source.id`, `source.kind`, and server-owned `meta["label"]`) are derived
    /// authoritatively from the authenticated `DataSession`; `meta` carries optional per-message
    /// routing context (e.g. `chat_id`, `thread_id`, `sender_name` from IM bridges).
    Send {
        idempotency_key: String,
        parts: Vec<Part>,
        #[serde(default = "Priority::high")]
        priority: Priority,
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        meta: Map<String, Value>,
    },
    /// Explicit cancellation (`AbortTurn`) of the active foreground turn and queued inputs from this `SourceId`.
    Cancel,
}

/// Transient incremental mind-telemetry frame within a `DataServerFrame::Stream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamFrame {
    /// Incremental Foreground monologue text slice.
    Text { text: String },
    /// Incremental Foreground reasoning slice.
    Reasoning { text: String },
    /// Live notification that Foreground initiated a capability call.
    CapabilityCall {
        call_id: String,
        name: String,
        args: Value,
    },
    /// Live notification carrying the completed output of a Foreground capability call.
    CapabilityResult {
        call_id: String,
        name: String,
        parts: Vec<Part>,
        #[serde(default)]
        is_error: bool,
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

/// Data Plane cloud-to-client frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DataServerFrame {
    /// Receipt confirming idempotent persistence of a `DataClientFrame::Send`.
    Ack {
        idempotency_key: String,
        event_id: u64,
    },
    /// Paginated response to `DataClientFrame::Sync`.
    Sync { events: Vec<Event>, has_more: bool },
    /// Ephemeral live Foreground mind telemetry frame (orthogonal to outbound `send` events).
    Stream { turn_id: u64, frame: StreamFrame },
    /// Authoritative persisted channel `Event` push (e.g. delivered via `send`).
    Event { event: Event },
}

/// Control Plane structured RPC request (binary uploads/downloads stream raw `BlobData` directly).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    /// Operation name (e.g. `"state.set"`, `"bot.spawn"`, `"usage.summary"`).
    pub op: String,
    /// Operation parameters.
    #[serde(default)]
    pub payload: Value,
}

/// Control Plane structured RPC response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlResponse {
    /// `true` when the operation succeeded.
    pub ok: bool,
    /// Result payload on success or structured error detail on failure.
    #[serde(default)]
    pub payload: Value,
}

/// Capability Plane remote-node-to-cloud frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CapabilityNodeFrame {
    /// Dynamic registration of capability groups exposed by this remote node or MCP bridge.
    Register {
        source: Source,
        groups: Vec<CapabilityGroup>,
    },
    /// Liveness heartbeat and optional status note for an in-flight `call_id`,
    /// resetting the kernel's sliding `capability_idle_timeout` watchdog.
    InvokeProgress {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Execution result for a previously dispatched `CapabilityServerFrame::Invoke`.
    InvokeResult {
        call_id: String,
        parts: Vec<Part>,
        #[serde(default)]
        is_error: bool,
    },
}

/// Capability Plane cloud-to-remote-node frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CapabilityServerFrame {
    /// Dispatches a capability execution to the remote node.
    Invoke {
        call_id: String,
        group: String,
        name: String,
        args: Value,
    },
    /// Cancels an in-flight `call_id` according to its `InterruptPolicy`.
    Cancel { call_id: String },
}
