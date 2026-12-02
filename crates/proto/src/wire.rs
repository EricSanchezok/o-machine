// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Orthogonal wire frames for the Data, Control, and Capability planes.

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::capability::CapabilitySpec;
use crate::event::{Event, Part, Source};

/// Data Plane client-to-cloud frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    /// Paginated catch-up request for main-timeline events scoped to this connection's `SourceId`.
    Sync { since_id: u64, limit: u32 },
    /// Idempotent submission of new input parts.
    Send {
        idempotency_key: String,
        parts: Vec<Part>,
        source: Source,
    },
    /// Explicit cancellation of the active foreground turn for this connection's `SourceId`.
    Cancel,
}

/// Transient incremental preview frame within a `ServerFrame::Stream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamFrame {
    /// Incremental visible text slice.
    Text { text: String },
    /// Incremental model reasoning slice.
    Reasoning { text: String },
    /// Turn-scoped failure notification emitted prior to `StreamFrame::End { event_id: None }`
    /// when a foreground turn terminates with an error rather than user cancellation.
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
pub enum ServerFrame {
    /// Receipt confirming idempotent persistence of a `ClientFrame::Send`.
    Ack {
        idempotency_key: String,
        event_id: u64,
    },
    /// Paginated response to `ClientFrame::Sync`.
    Sync { events: Vec<Event>, has_more: bool },
    /// Ephemeral live streaming preview frame (never stored directly in `EventStore`).
    Stream { turn_id: u64, frame: StreamFrame },
    /// Authoritative persisted main-timeline event push.
    Event { event: Event },
}

/// Control Plane structured RPC request (binary uploads/downloads stream raw `BlobData` directly).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    /// Operation name (e.g. `"config.set"`, `"job.dispatch"`, `"usage.summary"`).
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
pub enum CapabilityOutbound {
    /// Dynamic registration of capabilities exposed by this remote node or plugin.
    Register {
        source: Source,
        capabilities: Vec<CapabilitySpec>,
    },
    /// Liveness heartbeat and optional status note for an in-flight `call_id`,
    /// resetting the kernel's sliding `capability_idle_timeout` watchdog.
    InvokeProgress {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Execution result for a previously dispatched `CapabilityInbound::Invoke`.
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
pub enum CapabilityInbound {
    /// Dispatches a capability execution to the remote node.
    Invoke {
        call_id: String,
        name: String,
        args: Value,
    },
    /// Cancels an in-flight capability execution by `call_id`.
    Cancel { call_id: String },
}
