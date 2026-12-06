// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared typed Control Plane & host Syscall request/response DTOs bridging `kernel` and `gateway`.

use serde::{Deserialize, Serialize};

use crate::capability::{CapabilityGroupSummary, CapabilitySpec, GroupClaim};
use crate::event::{Event, Part, Priority, Source};
use crate::id::{BotId, SourceId};
use crate::oracle::ModelSpec;
use crate::policy::BotPolicy;
use crate::store::BotSummary;
use crate::telemetry::MetricsSnapshot;
use crate::{Map, Value};

/// Summary of one online Control Plane `<namespace>.*` handler registered on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlNamespaceSummary {
    /// Registered Control Plane namespace prefix (e.g. `"ext"`, `"oracle"`, `"mcp"`, `"workspace"`).
    pub namespace: String,
    /// Owning extension or remote node [`SourceId`] (`None` for built-in host namespaces such as `"ext"` or `"oracle"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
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
    /// Sorted list of online host and extension Control Plane namespaces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_namespaces: Vec<ControlNamespaceSummary>,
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

/// Request payload for Control Plane `"bot.spawn"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// Request payload for Control Plane `"bot.talk"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotTalkRequest {
    /// Target persistent specialist [`BotId`].
    pub bot_id: BotId,
    /// Non-empty multimodal message parts delivered to the Bot's `PriorityInbox`.
    pub parts: Vec<Part>,
    /// Scheduling priority (defaults to [`Priority::Normal`]).
    #[serde(default)]
    pub priority: Priority,
}
