// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared typed Control Plane & host Syscall request/response DTOs bridging `kernel` and `gateway`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::capability::{
    AgentExposure, CapabilityGroupSummary, CapabilitySpec, GroupClaim, InvocationSurface,
};
use crate::contract::InterfaceContract;
use crate::event::{Event, Part, Priority, Source};
use crate::hook::HookMeta;
use crate::id::{BlobId, BotId, MachineId, SourceId};
use crate::oracle::{ModelSpec, ReasoningEffort};
use crate::permissions::{ExtensionPermissions, PlaneAccess};
use crate::policy::BotPolicy;
use crate::skill::SkillSummary;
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
    /// Optional versioned Control Plane interface contract orthogonal to instance routing
    /// `namespace` (e.g. `"workspace@1.0"`, `"browser@1.0"`, `"realtime@1.0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<InterfaceContract>,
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

    /// Declares the orthogonal versioned protocol interface contract served under `namespace`.
    #[must_use]
    pub fn with_interface(mut self, interface: InterfaceContract) -> Self {
        self.interface = Some(interface);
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
    /// Optional versioned protocol interface contract orthogonal to instance routing `namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<InterfaceContract>,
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
    /// Optional server build version (`SemVer` string, e.g. `"0.1.0-alpha.7"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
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
    /// Optional same-channel causal reply target (`Event::id` on the target `EventStream::Channel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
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
    /// Optional same-channel causal reply target (`Event::id`; strictly valid on `channel:<id>` timelines only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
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

/// Redacted self-introspection metadata returned by Control Plane `"token.whoami"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenWhoami {
    /// Stable token identifier (`tok_*`, `dev_*`, or `mem:*`).
    pub token_id: String,
    /// Authoritative [`SourceId`] bound to this bearer token.
    pub source_id: SourceId,
    /// Optional human-readable device or service label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Granted plane access mask (`data`, `control`, `extension`).
    pub planes: PlaneAccess,
    /// Optional least-privilege extension permission set (`None` = operator Control token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
    /// Optional Unix-ms creation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// Optional Unix-ms expiration timestamp (`None` = non-expiring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Connected server's immutable cryptographic [`MachineId`], if installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<MachineId>,
}

/// Filter scope accepted by Control Plane `"control.list"`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlListScope {
    /// Every callable Control Plane service (kernel built-ins, host services, and extensions).
    #[default]
    All,
    /// Built-in kernel and host daemon namespaces (including native `ext`, `oracle`, and `host`).
    Kernel,
    /// Mounted extension Control Plane services only (excluding kernel built-ins and host services).
    Extensions,
}

/// Optional filter payload accepted by Control Plane `"control.list"`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlListRequest {
    /// Optional service visibility scope (defaults to [`ControlListScope::All`]).
    #[serde(default)]
    pub scope: ControlListScope,
    /// Optional exact Control Plane namespace filter (e.g. `"bot"`, `"workspace"`, `"oracle"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Default maximum raw binary blob upload size (`50 MiB`).
pub const DEFAULT_MAX_BLOB_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

/// Default TTL in seconds for stateless presigned blob URL tickets (`60s`).
pub const DEFAULT_BLOB_PRESIGN_TTL_SECS: u64 = 60;

/// Minimum permitted TTL in seconds for stateless presigned blob URL tickets (`1s`).
pub const MIN_BLOB_PRESIGN_TTL_SECS: u64 = 1;

/// Maximum permitted TTL in seconds for stateless presigned blob URL tickets (`300s`).
pub const MAX_BLOB_PRESIGN_TTL_SECS: u64 = 300;

/// Browser response disposition requested for a presigned blob download ticket.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobDisposition {
    /// Serve inline (default for `<img>`, `<video>`, `<audio>`, PDF preview).
    #[default]
    Inline,
    /// Instruct browsers to trigger a file save dialog (`Content-Disposition: attachment`).
    Attachment,
}

/// Request payload for Control Plane `"blob.presign"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlobPresignRequest {
    /// Target content-addressed [`BlobId`].
    pub id: BlobId,
    /// Optional ticket lifetime in seconds (`1..=300`, defaults to `60`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Optional download disposition (`inline` or `attachment`, defaults to `inline`).
    #[serde(default)]
    pub disposition: BlobDisposition,
}

/// Signed short-lived download ticket receipt returned by Control Plane `"blob.presign"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPresignReceipt {
    /// Target content-addressed [`BlobId`].
    pub id: BlobId,
    /// Relative HTTP path including `?ticket=...` ready to append to the server origin.
    pub url_path: String,
    /// Opaque signed query ticket value (verifiable solely for `id` while issuing token stays active).
    pub ticket: String,
    /// Unix-ms expiration timestamp of this ticket.
    pub expires_at_ms: i64,
    /// Bound download disposition (`inline` or `attachment`).
    pub disposition: BlobDisposition,
}

/// Read-only context window occupancy and compaction state returned by `"timeline.context"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineContextSnapshot {
    /// Canonical target timeline (`"foreground"` or `"bot:<id>"`).
    pub timeline: String,
    /// Effective model route/ID serving this timeline.
    pub model: String,
    /// Effective default reasoning effort for this timeline, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Estimated total input tokens currently assembled for the next inference turn.
    pub estimated_tokens: u64,
    /// Resolved model context window ceiling in tokens (`None` when unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<usize>,
    /// Rounded context window occupancy percentage (`0..=100`, `None` when `max_context_tokens` unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_pct: Option<u8>,
    /// Number of active uncompacted events currently loaded after `compacted_through_id`.
    pub uncompacted_events: usize,
    /// Highest event ID already folded into `compacted_summary` (`0` = never compacted).
    pub compacted_through_id: u64,
    /// UTF-8 byte length of the persisted rolling compaction summary (`0` = none).
    pub compacted_summary_bytes: usize,
    /// Rolling compaction summary text (populated when `include_summary == true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_summary: Option<String>,
}

/// Request payload for Control Plane `"timeline.compact"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineCompactRequest {
    /// Target timeline selector (`"foreground"` or `"bot:<id>"`).
    pub timeline: String,
    /// Optional trailing recent turn/step groups to retain uncompressed (`>= 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_recent: Option<usize>,
    /// Optional caller focus guidance appended to the compactor prompt (e.g. preserve decisions/paths).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// Result receipt returned by Control Plane `"timeline.compact"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineCompactReceipt {
    /// Canonical target timeline (`"foreground"` or `"bot:<id>"`).
    pub timeline: String,
    /// `true` when compaction folded at least one new event; `false` when nothing eligible remained.
    pub compacted: bool,
    /// Estimated context tokens immediately prior to compaction.
    pub before_tokens: u64,
    /// Estimated context tokens immediately after compaction.
    pub after_tokens: u64,
    /// Updated highest compacted `Event::id`.
    pub compacted_through_id: u64,
    /// UTF-8 byte length of the resulting rolling compaction summary.
    pub summary_bytes: usize,
}

/// Concise capability entry returned inside [`TimelineSurfaceSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceCapabilitySummary {
    /// Encoded callable tool name (e.g. `"send"`, `"ext_workspace_ws__exec"`).
    pub name: String,
    /// Capability group name (e.g. `"kernel"`, `"ext_workspace_ws"`).
    pub group: String,
    /// Concise model-facing description.
    pub description: String,
}

/// Concise static slot entry returned inside [`TimelineSurfaceSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceSlotSummary {
    /// Stable slot identifier (e.g. `"persona"` or `"ext:memory:model"`).
    pub slot_id: String,
    /// Actor tier exposure (`foreground`, `bot`, or `both`).
    pub exposure: AgentExposure,
    /// UTF-8 byte length of slot content.
    pub bytes: usize,
}

/// Read-only snapshot of an actor's assembled static `TurnSurface` returned by `"timeline.surface"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSurfaceSnapshot {
    /// Canonical target timeline (`"foreground"` or `"bot:<id>"`).
    pub timeline: String,
    /// Resolved kernel actor identity (`Foreground` or `Bot`).
    pub actor: Actor,
    /// Effective model route/ID serving this actor.
    pub model: String,
    /// Effective reasoning effort default, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Mounted direct LLM JSON tool capabilities visible to this actor.
    pub capabilities: Vec<SurfaceCapabilitySummary>,
    /// Mounted CLI-only capabilities accessible to this actor via workspace `om-call`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cli_capabilities: Vec<SurfaceCapabilitySummary>,
    /// Number of mounted group instruction blocks rendered in the static system prompt.
    pub group_instructions_count: usize,
    /// Foreground-only delegatable Bot group claims (empty for Bots).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_claims: Vec<GroupClaim>,
    /// Skills visible to this actor after policy filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillSummary>,
    /// Boundary hooks active for this actor after policy filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookMeta>,
    /// Static prompt slots active for this actor after exposure and policy filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub static_slots: Vec<SurfaceSlotSummary>,
    /// Foreground-only configured failover model route aliases (empty for Bots).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_routes: Vec<String>,
    /// Total UTF-8 bytes of the composed static system prompt (`Context.system`).
    pub static_prompt_bytes: usize,
    /// Estimated token footprint of the static system prompt (`Context.system`).
    pub estimated_static_tokens: u64,
    /// Optional composed static system prompt text (populated when `include_prompt == true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_prompt: Option<String>,
}

/// Merged online + persisted channel ledger summary returned by Control Plane `"timeline.channels"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelLedgerSummary {
    /// Authoritative channel [`SourceId`].
    pub source_id: SourceId,
    /// `true` when at least one active `WS /v1/data` session is currently connected for `source_id`.
    pub online: bool,
    /// Latest persisted `Event::id` on `Timeline::Channel(source_id)` (`None` if online with 0 events).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_id: Option<u64>,
    /// Unix-ms timestamp of the latest persisted event, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at_ms: Option<i64>,
    /// Total persisted events on `Timeline::Channel(source_id)`.
    pub event_count: u64,
}

/// Request payload for Control Plane `"event.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventGetRequest {
    /// Target timeline selector (`"foreground"`, `"bot:<id>"`, or `"channel:<source_id>"`).
    pub timeline: String,
    /// Exact monotonic `Event::id` to fetch.
    pub event_id: u64,
    /// Optional symmetric neighborhood size (`0..=50`, default `0`) returning surrounding events.
    #[serde(default)]
    pub around: usize,
}

/// Response returned by Control Plane `"event.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventGetResponse {
    /// Matching event on the requested timeline, or `None` if not present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<Event>,
    /// Ascending events in `[event_id - around, event_id + around]` when `around > 0`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<Event>,
}

/// Request payload for Control Plane `"event.search"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSearchRequest {
    /// Target timeline selector (`"foreground"`, `"bot:<id>"`, or `"channel:<source_id>"`).
    pub timeline: String,
    /// Optional case-insensitive substring filter over event text, tool names, or sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Optional event kind filter (`"user"`, `"assistant"`, `"capability_result"`, `"system"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Optional inclusive lower Unix-ms timestamp bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Optional inclusive upper Unix-ms timestamp bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// Optional backward pagination cursor (`id < before_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_id: Option<u64>,
    /// Maximum matching events to return (`1..=200`, defaults to `50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Paginated response returned by Control Plane `"event.search"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSearchPage {
    /// Matching immutable events in strictly ascending `Event::id` order.
    pub events: Vec<Event>,
    /// `true` when additional older matching events exist before `events[0].id`.
    #[serde(default)]
    pub has_more: bool,
}

/// Outcome severity of a single host diagnostic check returned by `oms doctor` and `"host.doctor"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    /// Check satisfied with zero warnings.
    Pass,
    /// Non-fatal operational or security warning.
    Warn,
    /// Critical integrity, permission, or configuration failure.
    Fail,
}

/// Single diagnostic check line inside [`DoctorReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    /// Stable machine-readable check name (e.g. `"sqlite_database"`, `"disk_usage"`).
    pub name: String,
    /// Severity outcome.
    pub status: DoctorStatus,
    /// One-line human-readable check summary.
    pub summary: String,
    /// Optional extended remediation details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

/// Aggregated strictly read-only host diagnostic report returned by `oms doctor` and `"host.doctor"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    /// Inspected host data directory path string.
    pub data_dir: String,
    /// `true` iff `failed == 0`.
    pub overall_ok: bool,
    /// Count of `Pass` checks.
    pub passed: usize,
    /// Count of `Warn` checks.
    pub warned: usize,
    /// Count of `Fail` checks.
    pub failed: usize,
    /// Ordered individual diagnostic results.
    pub checks: Vec<DoctorCheck>,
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

/// Maximum UTF-8 byte length of a trimmed Bot inbox idempotency key.
pub const MAX_BOT_IDEMPOTENCY_KEY_LEN: usize = 128;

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

/// One mounted capability entry returned by Control Plane `"capability.bot_list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCapabilityEntry {
    /// Canonical encoded wire name (e.g. `"talk"`, `"ext_embodied_b_minecraft__query"`).
    pub name: String,
    /// Owning group identifier (e.g. `"kernel"`, `"ext_embodied_b_minecraft"`).
    pub group: String,
    /// Kernel-derived authoritative collision-free short CLI alias for `group` (`None` for `"kernel"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Optional portable [`InterfaceContract`] advertised by `group`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<InterfaceContract>,
    /// Concise model-facing description.
    pub description: String,
    /// JSON Schema describing expected `args`.
    pub params_schema: Value,
    /// Exposure surface (`Direct` or `CliOnly`).
    #[serde(default)]
    pub surface: InvocationSurface,
}

/// Response returned by Control Plane `"capability.bot_list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCapabilityListResponse {
    /// Target Bot identifier whose policy-filtered surface is reported.
    pub bot_id: BotId,
    /// Policy-filtered capabilities invocable on behalf of `bot_id` via `om-call`.
    pub capabilities: Vec<BotCapabilityEntry>,
}

/// Request payload for Control Plane `"capability.bot_invoke"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotCapabilityInvokeRequest {
    /// Target Bot identifier on whose behalf the capability is executed.
    pub bot_id: BotId,
    /// Canonical encoded capability name (e.g. `"ext_embodied_b_minecraft__query"`).
    pub capability: String,
    /// JSON object arguments validated against `CapabilitySpec::params_schema`.
    #[serde(default)]
    pub args: Value,
}

/// Response returned by Control Plane `"capability.bot_invoke"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCapabilityInvokeResponse {
    /// Multimodal output parts returned by the invoked capability.
    pub parts: Vec<Part>,
    /// `true` when the capability returned a domain or validation error.
    #[serde(default)]
    pub is_error: bool,
}
