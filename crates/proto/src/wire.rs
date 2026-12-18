// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Orthogonal wire frames for the Data, Control, and Extension planes.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::capability::{CapabilityGroup, InvocationChannel};
use crate::contract::ExtensionFeature;
use crate::control::ControlServiceSpec;
use crate::event::{Event, Part, Priority, Source, StreamFrame};
use crate::hook::{HookInput, HookMeta, HookOutput};
use crate::signal::{Signal, SignalChannel, SignalFilter, SignalSpec};
use crate::skill::RemoteSkillSpec;
use crate::{Map, Value};

/// Negotiated Extension Plane major framing protocol line (`"om-ext/1"`).
pub const EXTENSION_PROTOCOL_VERSION: &str = "om-ext/1";

/// Current monotonic integer Extension Plane ABI level advertised by this kernel/SDK generation.
// Source: Fuchsia FIDL Platform Versioning — https://fuchsia.dev/fuchsia-src/contribute/evolution/fidl-versioning
// Derived: monotonic integer `api_level` compatibility window eliminates single-string ABI cliffs.
pub const EXTENSION_API_LEVEL: u32 = 1;

/// Oldest Extension Plane `api_level` still accepted by this host/kernel generation.
pub const MIN_SUPPORTED_EXTENSION_API_LEVEL: u32 = 1;

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_invocation_channel(channel: &InvocationChannel) -> bool {
    channel.is_direct_tool()
}

/// Returns `true` when `api_level` falls within `[MIN_SUPPORTED_EXTENSION_API_LEVEL, EXTENSION_API_LEVEL]`.
#[inline]
#[must_use]
pub const fn is_supported_extension_api_level(api_level: u32) -> bool {
    api_level >= MIN_SUPPORTED_EXTENSION_API_LEVEL && api_level <= EXTENSION_API_LEVEL
}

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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<u64>,
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        meta: Map<String, Value>,
    },
    /// Explicit cancellation (`AbortTurn`) of the active foreground turn and queued inputs from this `SourceId`.
    Cancel,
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
#[serde(deny_unknown_fields)]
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
    /// Optional parent custom signal ID propagated across `Signal -> Control -> Signal` hops so
    /// causal `signal_max_hops` limits cannot be bypassed via synchronous Control RPC bridges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_signal_id: Option<String>,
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
    /// Protocol framing line requested by the extension (currently [`EXTENSION_PROTOCOL_VERSION`]).
    #[serde(default = "default_extension_protocol_version")]
    pub protocol_version: String,
    /// Monotonic Extension Plane ABI level targeted by this extension (defaults to [`EXTENSION_API_LEVEL`]).
    #[serde(default = "default_extension_api_level")]
    pub api_level: u32,
    /// Optional additive Extension Plane feature flags supported/requested by this extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub features: BTreeSet<String>,
    /// Authoritative [`Source`] identity (must match the bearer token's bound `source_id`).
    pub source: Source,
    /// Optional human-readable display name reported by the connecting extension/node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional concise human-readable summary reported by the connecting extension/node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional `SemVer` or build version string reported by the connecting extension/node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional host platform target (`<os>-<arch>`, e.g. `"macos-aarch64"`, `"linux-x86_64"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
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
    /// Creates an empty [`ExtensionRegistration`] targeting [`EXTENSION_PROTOCOL_VERSION`] and
    /// [`EXTENSION_API_LEVEL`] for `source`.
    #[must_use]
    pub fn new(source: Source) -> Self {
        Self {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            api_level: EXTENSION_API_LEVEL,
            features: ExtensionFeature::supported_wire_names(),
            source,
            name: None,
            description: None,
            version: None,
            platform: None,
            capability_groups: Vec::new(),
            skills: Vec::new(),
            hooks: Vec::new(),
            signal_filter: None,
            signal_specs: Vec::new(),
            control_services: Vec::new(),
        }
    }

    /// Overrides the requested Extension Plane `api_level`.
    #[must_use]
    pub const fn with_api_level(mut self, api_level: u32) -> Self {
        self.api_level = api_level;
        self
    }

    /// Overrides the advertised optional Extension Plane `features` set.
    #[must_use]
    pub fn with_features(mut self, features: BTreeSet<String>) -> Self {
        self.features = features;
        self
    }

    /// Declares an optional human-readable display name for this extension/node.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Declares an optional concise summary for this extension/node.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Declares an optional version string for this extension/node.
    #[must_use]
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    /// Declares an optional `<os>-<arch>` host platform target for this extension/node.
    #[must_use]
    pub fn with_platform(mut self, platform: impl Into<String>) -> Self {
        self.platform = Some(platform.into());
        self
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
    pub fn with_control_services<I, S>(mut self, services: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<ControlServiceSpec>,
    {
        self.control_services = services.into_iter().map(Into::into).collect();
        self
    }
}

fn default_extension_protocol_version() -> String {
    EXTENSION_PROTOCOL_VERSION.to_owned()
}

const fn default_extension_api_level() -> u32 {
    EXTENSION_API_LEVEL
}

/// Extension Plane extension-to-server frame (`WS /v1/extension`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtensionClientFrame {
    /// Initial registration handshake declaring protocol version, identity, and Upcall slots.
    Register(Box<ExtensionRegistration>),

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

    /// Upcall #3: liveness heartbeat extending a `BeforeCapability` hook with `allow_heartbeat == true`.
    HookProgress {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Upcall #3: synchronous outcome for a previously dispatched `ExtensionServerFrame::HookInvoke`.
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

    /// Upcall #5: structured JSON response for a previously dispatched `ExtensionServerFrame::ControlInvoke`.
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
    /// Confirms successful handshake, negotiated protocol version, `api_level`, feature
    /// intersection, and monotonic session `epoch`.
    Registered {
        protocol_version: String,
        #[serde(default = "default_extension_api_level")]
        api_level: u32,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        features: BTreeSet<String>,
        epoch: u64,
    },
    /// Graceful supervisor/server shutdown notice instructing the extension to exit cleanly
    /// without reconnecting (allowing final state/secret flushes before token revocation).
    Shutdown { reason: String },
    /// Host-managed declarative configuration advanced to monotonic `revision`; extension should
    /// pull the latest decrypted snapshot via `"ext.config.self"` (zero secrets on WS wire).
    ConfigChanged { revision: u64 },

    /// Upcall #1: dispatches a capability invocation to the extension.
    CapabilityInvoke {
        call_id: String,
        actor: Actor,
        group: String,
        name: String,
        args: Value,
        /// Authoritative read-only `Bot.labels` snapshot when invoked by a specialist `Bot`
        /// (always empty for `Actor::Foreground`).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        bot_labels: BTreeMap<String, String>,
        /// Execution channel through which this invocation arrived (`DirectTool` or `CliBridge`).
        #[serde(default, skip_serializing_if = "is_default_invocation_channel")]
        invocation_channel: InvocationChannel,
    },
    /// Upcall #1: cancels an in-flight capability `call_id` according to its `InterruptPolicy`.
    CapabilityCancel { call_id: String },
    /// Upcall #1: cooperatively detaches an in-flight `InterruptPolicy::Detach` capability
    /// `call_id` so the extension hands off background work and returns its normal
    /// `CapabilityResult` handle. Only emitted when `ExtensionFeature::CapabilityDetach`
    /// (`"capability_detach"`) was negotiated during handshake.
    CapabilityDetach { call_id: String },

    /// Upcall #3: dispatches a synchronous boundary hook invocation to the extension.
    HookInvoke {
        call_id: String,
        hook_id: String,
        input: HookInput,
        /// Authoritative read-only `Bot.labels` snapshot when triggered inside a specialist `Bot`
        /// turn (always empty for `Actor::Foreground`).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        bot_labels: BTreeMap<String, String>,
    },
    /// Upcall #3: cancels an in-flight hook `call_id` on turn abort, preemption, or timeout.
    HookCancel { call_id: String },

    /// Upcall #4: delivers an asynchronous [`Signal`] matching this session's [`SignalFilter`].
    Signal { signal: Signal },
    /// Upcall #4: notifies the subscriber that `skipped` ring entries on `channel` were dropped due to slow consumption.
    SignalLagged {
        channel: SignalChannel,
        skipped: u64,
    },

    /// Upcall #5: dispatches an authenticated `<namespace>.<action>` Control Plane RPC to the extension.
    ControlInvoke {
        call_id: String,
        actor: Actor,
        namespace: String,
        action: String,
        payload: Value,
        /// Optional parent custom signal ID propagated across `Signal -> Control -> Signal` chains.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_signal_id: Option<String>,
    },
    /// Upcall #5: cancels an in-flight Control Plane RPC `call_id`.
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
