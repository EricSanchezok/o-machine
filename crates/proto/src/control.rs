// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared typed Control Plane & host Syscall request/response DTOs bridging `kernel` and `gateway`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::capability::{CapabilityGroupSummary, CapabilitySpec, GroupClaim};
use crate::event::{Event, Part, Priority, Source};
use crate::id::{BotId, SourceId};
use crate::oracle::{ModelSpec, ReasoningEffort};
use crate::policy::BotPolicy;
use crate::store::BotSummary;
use crate::telemetry::MetricsSnapshot;
use crate::{Map, Value};

/// Maximum number of Control Plane services one extension may register simultaneously.
pub const MAX_CONTROL_SERVICES_PER_EXTENSION: usize = 16;

/// Maximum number of introspectable actions one [`ControlServiceSpec`] may declare.
pub const MAX_CONTROL_ACTIONS_PER_SERVICE: usize = 64;

/// Maximum UTF-8 byte length of a [`ControlServiceSpec`] or [`ControlActionSpec`] description.
pub const MAX_CONTROL_DESCRIPTION_BYTES: usize = 512;

/// Maximum serialized JSON byte length of a [`ControlActionSpec::input_schema`] (`16 KiB`).
pub const MAX_CONTROL_SCHEMA_BYTES: usize = 16_384;

/// Machine-readable contract describing a single `<namespace>.<action>` Control Plane RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlActionSpec {
    /// Action suffix after `<namespace>.` (e.g. `"upsert"`, `"delete"`, `"list_servers"`).
    pub name: String,
    /// Concise summary explaining what this action performs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional JSON Schema describing the expected `payload` object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
}

impl ControlActionSpec {
    /// Constructs a [`ControlActionSpec`] with name and description.
    #[must_use]
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: None,
        }
    }

    /// Attaches an optional JSON Schema describing `payload`.
    #[must_use]
    pub fn with_input_schema(mut self, schema: Value) -> Self {
        self.input_schema = Some(schema);
        self
    }
}

/// Declarative registration contract for a Control Plane namespace exposed by an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlServiceSpec {
    /// Non-reserved Control Plane namespace prefix (e.g. `"mcp"`, `"workspace"`, `"my-mac"`).
    pub namespace: String,
    /// Optional protocol interface family orthogonal to instance routing `namespace`
    /// (e.g. `"workspace"`, `"browser"`, `"mcp"`, `"memory"`, `"scheduler"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Optional concise service summary shown in `status` and `control.list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional self-described `<namespace>.<action>` specifications for live introspection (`control.list`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ControlActionSpec>,
}

impl ControlServiceSpec {
    /// Constructs a minimal [`ControlServiceSpec`] for `namespace` with no declared actions.
    #[must_use]
    pub fn new(namespace: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            interface: None,
            description: None,
            actions: Vec::new(),
        }
    }

    /// Declares the orthogonal protocol interface family served under `namespace`.
    #[must_use]
    pub fn with_interface(mut self, interface: impl Into<String>) -> Self {
        self.interface = Some(interface.into());
        self
    }

    /// Attaches a concise human-readable service description.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Declares introspectable actions exposed under `<namespace>.*`.
    #[must_use]
    pub fn with_actions(mut self, actions: Vec<ControlActionSpec>) -> Self {
        self.actions = actions;
        self
    }
}

impl From<&str> for ControlServiceSpec {
    fn from(namespace: &str) -> Self {
        Self::new(namespace)
    }
}

impl From<String> for ControlServiceSpec {
    fn from(namespace: String) -> Self {
        Self::new(namespace)
    }
}

/// Detailed live service contract returned by `"status"` and Control Plane `"control.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlServiceSummary {
    /// Registered Control Plane namespace prefix (e.g. `"ext"`, `"oracle"`, `"mcp"`, `"workspace"`).
    pub namespace: String,
    /// Optional protocol interface family orthogonal to instance routing `namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Owning extension or remote node [`SourceId`] (`None` for built-in host namespaces).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Optional concise service description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Declared actions and optional JSON Schemas exposed under `<namespace>.*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ControlActionSpec>,
}

/// Typed point-in-time overview returned by Control Plane `"status"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    /// Point-in-time kernel gauges and monotonic counters.
    pub metrics: MetricsSnapshot,
    /// Optional server host platform target (`<os>-<arch>`, e.g. `"linux-x86_64"`, `"macos-aarch64"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Currently connected Data Plane sources.
    pub active_sources: Vec<Source>,
    /// Active specialist `Bot` roster snapshot.
    pub bots: Vec<BotSummary>,
    /// Online executable capability specs.
    pub capabilities: Vec<CapabilitySpec>,
    /// Stage-1 Foreground capability group claims.
    pub bot_claims: Vec<GroupClaim>,
    /// Configured/discovered model specs exposed by the server's `Oracle`.
    pub models: Vec<ModelSpec>,
    /// Sorted logical failover route aliases configured on the server's `Oracle`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_aliases: Vec<String>,
    /// Sorted list of online host and extension Control Plane services.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_services: Vec<ControlServiceSummary>,
}

/// Typed model and logical route alias inventory returned by Control Plane `"model.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSnapshot {
    /// Configured/discovered model specs exposed by the server's `Oracle`.
    pub models: Vec<ModelSpec>,
    /// Sorted logical failover route aliases configured on the server's `Oracle`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_aliases: Vec<String>,
}

/// Typed capability inventory returned by Control Plane `"capability.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySnapshot {
    /// Online executable capability specs.
    pub capabilities: Vec<CapabilitySpec>,
    /// Stage-1 Foreground capability group claims.
    pub bot_claims: Vec<GroupClaim>,
    /// Structured per-group capability directory (with owner, exposure, claim, instructions, and entries).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<CapabilityGroupSummary>,
}

/// Typed cleanup report returned by Control Plane `"blob.sweep"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobSweepReport {
    /// Number of expired ephemeral blobs removed.
    pub removed: u64,
    /// Cutoff timestamp in epoch milliseconds applied during the sweep.
    pub cutoff_ms: i64,
}

/// Single key-value row returned by Syscall `"state.scan"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateEntry {
    /// Relative key (for extension tokens) or full key (for full operator tokens).
    pub key: String,
    /// Stored JSON payload.
    pub value: Value,
}

/// Keyset-paginated response returned by Syscall `"state.scan"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateScanPage {
    /// Lexicographically ordered key-value entries in this page.
    pub entries: Vec<StateEntry>,
    /// `true` when additional entries match `prefix` strictly after `next_cursor`.
    #[serde(default)]
    pub has_more: bool,
    /// Keyset cursor (`after_key`) for fetching the next page when `has_more == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Request payload for Syscall `"timeline.submit"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSubmitRequest {
    /// Non-empty multimodal message parts injected onto `Timeline::Channel`.
    pub parts: Vec<Part>,
    /// Scheduling priority (defaults to `Priority::High`).
    #[serde(default = "Priority::high")]
    pub priority: Priority,
    /// Optional source kind tag (defaults to `"system"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Optional explicit `SourceId` (operators only; extension tokens are pinned to their bound `SourceId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Optional idempotency deduplication key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Optional per-message routing metadata.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

/// Receipt returned by Syscall `"timeline.submit"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSubmitReceipt {
    /// Assigned monotonic event ID on `Timeline::Channel`.
    pub event_id: u64,
    /// Authoritative `SourceId` that owns the submitted event.
    pub source_id: SourceId,
    /// `true` when newly created, `false` when deduplicated via `idempotency_key`.
    pub created: bool,
}

/// Cursor-paginated response returned by Control Plane `"event.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPage {
    /// Immutable events in strictly ascending `Event::id` order.
    pub events: Vec<Event>,
    /// `true` when additional events exist beyond this page in the queried direction.
    #[serde(default)]
    pub has_more: bool,
}

/// Message role accepted by Control Plane / Syscall `"event.append"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventAppendRole {
    /// External human input or completed factual exchange recorded onto `Channel` or `Foreground`.
    User,
    /// Completed external assistant reply persisted onto `Timeline::Channel` only.
    Assistant,
}

/// Request payload for Control Plane / Syscall `"event.append"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventAppendRequest {
    /// Target timeline selector (`"foreground"` or `"channel:<source_id>"`; `"bot:<id>"` rejected).
    pub timeline: String,
    /// Event role (`User` on `foreground` or `channel:<id>`; `Assistant` on `channel:<id>` only).
    pub role: EventAppendRole,
    /// Non-empty multimodal message parts persisted onto `EventStore`.
    pub parts: Vec<Part>,
    /// Optional source category tag (defaults to `"system"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Optional explicit `SourceId` attribution when `timeline == "foreground"` (extensions must own it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// `true` when an external assistant utterance was truncated/preempted (`Assistant` on `channel:<id>` only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// Optional idempotency deduplication key (server-namespaced by `source_id` on `foreground`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Optional non-reserved source metadata (`"label"` is server-enforced from `TokenPolicy`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

/// Receipt returned by Control Plane / Syscall `"event.append"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAppendReceipt {
    /// Assigned monotonic event ID on `EventStore`.
    pub event_id: u64,
    /// Canonical target timeline (`"foreground"` or `"channel:<source_id>"`).
    pub timeline: String,
    /// Authoritative `SourceId` stamped onto the persisted event.
    pub source_id: SourceId,
    /// `true` when newly created, `false` when deduplicated via `idempotency_key`.
    pub created: bool,
}

/// Request payload for Control Plane `"bot.spawn"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotSpawnRequest {
    /// Short human-readable bot handle (e.g. `"code-auth"`).
    pub name: String,
    /// One-sentence responsibility summary shown in rosters and system context.
    pub role: String,
    /// Optional detailed domain system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Optional initial multimodal task parts delivered immediately upon creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<Part>>,
    /// Optional isolation and capability-scoping policy (defaults to unrestricted internal Bot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<BotPolicy>,
    /// Optional per-Bot model route/ID override (`None` inherits `bot_model` / `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override (`None` inherits `bot_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Optional initial semantic-free coordinate labels (`<= MAX_BOT_LABELS`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

impl BotSpawnRequest {
    /// Constructs a minimal [`BotSpawnRequest`] with `name` and `role`.
    #[must_use]
    pub fn new(name: impl Into<String>, role: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            role: role.into(),
            instructions: None,
            parts: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
        }
    }

    /// Attaches optional detailed system instructions.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Attaches initial multimodal task parts delivered immediately after spawn.
    #[must_use]
    pub fn with_parts(mut self, parts: Vec<Part>) -> Self {
        self.parts = Some(parts);
        self
    }

    /// Attaches a custom [`BotPolicy`].
    #[must_use]
    pub fn with_policy(mut self, policy: BotPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Attaches a per-Bot model route/ID override.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Attaches a per-Bot [`ReasoningEffort`] override.
    #[must_use]
    pub const fn with_reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Replaces the initial semantic-free coordinate label map.
    #[must_use]
    pub fn with_labels(mut self, labels: BTreeMap<String, String>) -> Self {
        self.labels = labels;
        self
    }

    /// Inserts a single initial semantic-free coordinate label.
    #[must_use]
    pub fn with_label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }
}

/// Request payload for Control Plane `"bot.talk"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotTalkRequest {
    /// Target persistent specialist [`BotId`].
    pub bot_id: BotId,
    /// Non-empty multimodal message parts delivered to the Bot's `PriorityInbox`.
    pub parts: Vec<Part>,
    /// Scheduling priority (defaults to [`Priority::Normal`]).
    #[serde(default)]
    pub priority: Priority,
    /// Optional caller-supplied idempotency key deduplicated per `(bot_id, idempotency_key)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Receipt returned by Control Plane `"bot.talk"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotTalkReceipt {
    /// Target persistent specialist [`BotId`].
    pub bot_id: BotId,
    /// `true` when the request was accepted (newly delivered or idempotently deduplicated).
    pub delivered: bool,
    /// `true` when newly enqueued onto the Bot's inbox, `false` when deduplicated via `idempotency_key`.
    #[serde(default = "default_true")]
    pub created: bool,
}

const fn default_true() -> bool {
    true
}
