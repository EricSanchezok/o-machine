// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Orthogonal wire frames for the Data, Control, and Extension planes.

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::capability::CapabilityGroup;
use crate::control::ControlServiceSpec;
use crate::event::{Event, Part, Priority, Source};
use crate::hook::{HookInput, HookMeta, HookOutput};
use crate::signal::{Signal, SignalChannel, SignalFilter, SignalSpec};
use crate::skill::RemoteSkillSpec;
use crate::{Map, Value};

/// Negotiated Extension Plane protocol version during the `v0.x` stabilization phase.
pub const EXTENSION_PROTOCOL_VERSION: &str = "om-ext/0-alpha";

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
    /// Optional parent Extension Plane `ControlInvoke::call_id` propagated across cross-extension
    /// RPC hops for instant cycle detection, hop enforcement, and distributed call tracing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<String>,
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

/// Initial handshake payload submitted by a local extension or remote device node on `WS /v1/extension`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRegistration {
    /// Protocol version requested by the extension (currently [`EXTENSION_PROTOCOL_VERSION`]).
    #[serde(default = "default_extension_protocol_version")]
    pub protocol_version: String,
    /// Authoritative [`Source`] identity (must match the bearer token's bound `source_id`).
    pub source: Source,
    /// Upcall #1: initial capability groups exposed by this extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_groups: Vec<CapabilityGroup>,
    /// Upcall #2: initial ephemeral remote skills mounted by this extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<RemoteSkillSpec>,
    /// Upcall #3: synchronous boundary hooks mounted by this extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookMeta>,
    /// Upcall #4: optional asynchronous [`SignalFilter`] subscription on the unified Signal Bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_filter: Option<SignalFilter>,
    /// Optional declarative custom signal specs emitted by this extension (`signal.list`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signal_specs: Vec<SignalSpec>,
    /// Upcall #5: non-reserved Control Plane `<namespace>.*` services (with optional action schemas)
    /// provided by this extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_services: Vec<ControlServiceSpec>,
}

impl ExtensionRegistration {
    /// Creates an empty [`ExtensionRegistration`] targeting [`EXTENSION_PROTOCOL_VERSION`] for `source`.
    #[must_use]
    pub fn new(source: Source) -> Self {
        Self {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            source,
            capability_groups: Vec::new(),
            skills: Vec::new(),
            hooks: Vec::new(),
            signal_filter: None,
            signal_specs: Vec::new(),
            control_services: Vec::new(),
        }
    }

    /// Declares initial [`CapabilityGroup`]s exposed by this extension.
    #[must_use]
    pub fn with_capability_groups(mut self, groups: Vec<CapabilityGroup>) -> Self {
        self.capability_groups = groups;
        self
    }

    /// Declares initial ephemeral [`RemoteSkillSpec`] trees mounted by this extension.
    #[must_use]
    pub fn with_skills(mut self, skills: Vec<RemoteSkillSpec>) -> Self {
        self.skills = skills;
        self
    }

    /// Declares synchronous boundary [`HookMeta`] registrations exposed by this extension.
    #[must_use]
    pub fn with_hooks(mut self, hooks: Vec<HookMeta>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Declares an initial asynchronous [`SignalFilter`] subscription.
    #[must_use]
    pub fn with_signal_filter(mut self, filter: SignalFilter) -> Self {
        self.signal_filter = Some(filter);
        self
    }

    /// Declares custom [`SignalSpec`] descriptors emitted by this extension (`signal.list`).
    #[must_use]
    pub fn with_signal_specs(mut self, specs: Vec<SignalSpec>) -> Self {
        self.signal_specs = specs;
        self
    }

    /// Declares Control Plane `<namespace>.*` services (with optional action specs) served by this extension.
    #[must_use]
    pub fn with_control_services(mut self, services: Vec<ControlServiceSpec>) -> Self {
        self.control_services = services;
        self
    }

    /// Shorthand declaring minimal Control Plane `<namespace>.*` prefixes without action schemas.
    #[must_use]
    pub fn with_control_namespaces(mut self, namespaces: Vec<String>) -> Self {
        self.control_services = namespaces
            .into_iter()
            .map(ControlServiceSpec::new)
            .collect();
        self
    }
}

fn default_extension_protocol_version() -> String {
    EXTENSION_PROTOCOL_VERSION.to_owned()
}

/// Extension Plane extension-to-server frame (`WS /v1/extension`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtensionClientFrame {
    /// Initial registration handshake declaring protocol version, identity, and Upcall slots.
    Register(ExtensionRegistration),

    /// Upcall #1: atomically replaces this session's registered capability groups without reconnecting.
    CapabilitiesSync { groups: Vec<CapabilityGroup> },
    /// Upcall #2: atomically replaces this session's mounted ephemeral remote skills without reconnecting.
    SkillsSync { skills: Vec<RemoteSkillSpec> },
    /// Upcall #1: liveness heartbeat resetting the sliding `capability_idle_timeout` watchdog.
    CapabilityProgress {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Upcall #1: execution result for a previously dispatched `ExtensionServerFrame::CapabilityInvoke`.
    CapabilityResult {
        call_id: String,
        parts: Vec<Part>,
        #[serde(default)]
        is_error: bool,
    },

    /// Upcall #2: liveness heartbeat extending a `BeforeCapability` hook with `allow_heartbeat == true`.
    HookProgress {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Upcall #2: synchronous outcome for a previously dispatched `ExtensionServerFrame::HookInvoke`.
    HookResult {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<HookOutput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    /// Upcall #4: dynamically updates or clears (`None`) this session's [`SignalFilter`].
    SignalSubscribe {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<SignalFilter>,
    },

    /// Upcall #4: structured JSON response for a previously dispatched `ExtensionServerFrame::ControlInvoke`.
    ControlResult {
        call_id: String,
        ok: bool,
        #[serde(default)]
        payload: Value,
    },
}

/// Extension Plane server-to-extension frame (`WS /v1/extension`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtensionServerFrame {
    /// Confirms successful handshake, negotiated protocol version, and monotonic session `epoch`.
    Registered {
        protocol_version: String,
        epoch: u64,
    },
    /// Graceful supervisor/server shutdown notice instructing the extension to exit cleanly
    /// without reconnecting (allowing final state/secret flushes before token revocation).
    Shutdown { reason: String },

    /// Upcall #1: dispatches a capability invocation to the extension.
    CapabilityInvoke {
        call_id: String,
        actor: Actor,
        group: String,
        name: String,
        args: Value,
    },
    /// Upcall #1: cancels an in-flight capability `call_id` according to its `InterruptPolicy`.
    CapabilityCancel { call_id: String },

    /// Upcall #2: dispatches a synchronous boundary hook invocation to the extension.
    HookInvoke {
        call_id: String,
        hook_id: String,
        input: HookInput,
    },
    /// Upcall #2: cancels an in-flight hook `call_id` on turn abort, preemption, or timeout.
    HookCancel { call_id: String },

    /// Upcall #4: delivers an asynchronous [`Signal`] matching this session's [`SignalFilter`].
    Signal { signal: Signal },
    /// Upcall #4: notifies the subscriber that `skipped` ring entries on `channel` were dropped due to slow consumption.
    SignalLagged {
        channel: SignalChannel,
        skipped: u64,
    },

    /// Upcall #4: dispatches an authenticated `<namespace>.<action>` Control Plane RPC to the extension.
    ControlInvoke {
        call_id: String,
        actor: Actor,
        namespace: String,
        action: String,
        payload: Value,
    },
    /// Upcall #4: cancels an in-flight Control Plane RPC `call_id`.
    ControlCancel { call_id: String },
}

/// Control Plane non-exclusive signal stream client-to-server frame (`WS /v1/signal`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SignalClientFrame {
    /// Starts or replaces the live [`SignalFilter`] on this non-exclusive stream.
    Subscribe { filter: SignalFilter },
}

/// Control Plane non-exclusive signal stream server-to-client frame (`WS /v1/signal`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SignalServerFrame {
    /// Confirms that `filter` is now active on this stream.
    Subscribed { filter: SignalFilter },
    /// Delivers a kernel fact, custom signal, or ephemeral stream frame matching the active filter.
    Signal { signal: Signal },
    /// Notifies the client that `skipped` ring entries on `channel` were overwritten due to slow reads.
    Lagged {
        channel: SignalChannel,
        skipped: u64,
    },
    /// Structured protocol or authorization error emitted prior to closing the socket.
    Error { code: String, message: String },
}
