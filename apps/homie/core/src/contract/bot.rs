// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Background specialist `Bot` roster, project coordinate, timeline thread, chronological
//! process blocks, capability group discovery, and lifecycle control contracts mirrored from
//! `bot.*` and `WS /v1/signal`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::chat::{ChatMessageRole, ChatPart, MessageOrigin};
use super::oracle::{OracleEffortOverridePatch, OracleModelOverridePatch, OracleReasoningEffort};

/// Lifecycle state mirroring `proto::store::BotStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BotRunState {
    /// Resting at zero RAM cost until awakened.
    Idle,
    /// Actively executing a turn.
    Running,
    /// Terminated with an error.
    Failed,
    /// Cancelled by operator or Foreground.
    Cancelled,
    /// Permanently closed/archived.
    Closed,
}

/// Execution status of one specialist `Bot` capability/tool invocation (ADR 0030 `staged`-aware).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BotToolStatus {
    /// Tool invocation is currently executing.
    Running,
    /// Deferrable side-effect invocation buffered pending commit.
    Staged,
    /// Tool invocation completed normally.
    Ok,
    /// Tool invocation returned an error result.
    Error,
}

/// One specialist `Bot` tool invocation captured for transparent agent workspace inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotToolCall {
    /// Correlation identifier pairing `CapabilityCall` with `CapabilityResult`.
    pub call_id: String,
    /// Tool/capability name (e.g. `"workspace_exec"`, `"memory_recall"`).
    pub name: String,
    /// Single-line compact preview of primary argument(s) for collapsed step rows.
    pub args_summary: String,
    /// Pretty-printed bounded JSON arguments shown when expanding a single step.
    pub args_json: String,
    /// Current lifecycle status (`running`, `staged`, `ok`, `error`).
    pub status: BotToolStatus,
    /// Optional single-line output/error summary shown on the step row.
    pub output_summary: Option<String>,
    /// Optional bounded full output text shown when expanding a single step.
    pub output_text: Option<String>,
    /// Elapsed execution time in milliseconds once completed.
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
}

/// One chronological step inside a specialist `Bot` process block (`reasoning` or `tool_call`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BotProcessItem {
    /// One contiguous reasoning/thinking segment captured in true chronological position.
    #[serde(rename_all = "camelCase")]
    Reasoning {
        /// Stable UI key (`"r-<event_id>-<idx>"` or `"live-r-<seq>"`).
        id: String,
        /// Bounded human-readable reasoning text.
        text: String,
        /// Elapsed duration in milliseconds when measurable (`None` when unavailable).
        #[ts(type = "number | null")]
        duration_ms: Option<u64>,
    },
    /// One capability/tool invocation paired with its status and bounded args/output.
    #[serde(rename_all = "camelCase")]
    ToolCall {
        /// Tool invocation details.
        call: BotToolCall,
    },
}

/// One unified chronological non-text execution segment between visible narrative text beats
/// (e.g., `[reasoning₁]` or `[tool₁, reasoning₂, tool₂, tool₃, reasoning₃]`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotProcessBlock {
    /// Active Bot turn sequence ID while streaming (`None` once settled on tape).
    #[ts(type = "number | null")]
    pub turn_id: Option<u64>,
    /// Strict chronological sequence of reasoning segments and tool calls in this work block.
    #[serde(default)]
    pub items: Vec<BotProcessItem>,
    /// Unix epoch ms when this work block started (drives the smooth live elapsed clock).
    #[ts(type = "number | null")]
    pub started_at_ms: Option<i64>,
    /// Wall-clock elapsed duration in milliseconds once settled (`None` when unmeasurable).
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
    /// Currently running capability name while streaming, if any.
    pub active_capability: Option<String>,
    /// Last turn-level error emitted before termination, if any.
    pub last_error: Option<String>,
}

/// Canonical workspace coordinate linking a specialist `Bot` (`labels["workspace.node"]` and
/// `labels["workspace.id"]`) to a logical `workspace@1.0` project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotProjectRef {
    /// Owning workspace extension/node namespace (e.g. `"ws-homie-..."` or `"workspace"`).
    pub node: String,
    /// Logical workspace identifier on that node (e.g. `"default"`, `"o-machine"`).
    pub workspace_id: String,
}

/// Cumulative token and USD spend recorded on a specialist `BotRecord`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotUsageSummary {
    /// Total inference calls completed across all runs.
    #[ts(type = "number")]
    pub calls: u64,
    /// Cumulative input tokens.
    #[ts(type = "number")]
    pub input_tokens: u64,
    /// Cumulative prompt-cache read tokens.
    #[ts(type = "number")]
    pub cached_read_tokens: u64,
    /// Cumulative visible output tokens.
    #[ts(type = "number")]
    pub output_tokens: u64,
    /// Cumulative reasoning/thinking tokens.
    #[ts(type = "number")]
    pub reasoning_tokens: u64,
    /// Cumulative estimated USD spend.
    pub cost_usd: f64,
}

/// Summary row for one specialist `Bot` (roster & `bot.query` items).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotSummary {
    /// Persistent Bot identifier.
    pub id: String,
    /// Optional owning extension `SourceId` when spawned by an extension token.
    pub owner: Option<String>,
    /// Human-readable Bot handle/title.
    pub name: String,
    /// Optional concise responsibility summary.
    pub role: Option<String>,
    /// Optional per-Bot model route/ID override (`None` inherits `bot_model`).
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override (`None` inherits `bot_reasoning_effort`).
    pub reasoning_effort: Option<OracleReasoningEffort>,
    /// Optional bound `workspace@1.0` project coordinate (`workspace.node` + `workspace.id`).
    pub project: Option<BotProjectRef>,
    /// Current lifecycle state.
    pub status: BotRunState,
    /// Optional concise progress note distilled automatically by kernel `utility_model`.
    pub status_note: Option<String>,
    /// Last update timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub updated_at_ms: i64,
}

/// Explicit mounted capability scope projected from a specialist `Bot`'s `"mount"` policy layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum BotMountedScope {
    /// Unrestricted: inherits all `Bot`-delegatable capability groups.
    All,
    /// Explicitly restricted to the listed capability groups (plus built-in `kernel`).
    AllowList {
        /// Exact capability group names permitted on this Bot.
        groups: Vec<String>,
    },
    /// Allows all `Bot`-delegatable capability groups except the explicitly denied groups.
    AllExcept {
        /// Exact capability group names excluded from this Bot.
        denied_groups: Vec<String>,
    },
    /// Governed by custom per-capability or multi-layer policy rules not expressible as a flat
    /// group list.
    CustomPolicy,
}

/// Full authoritative detail for the currently opened specialist `Bot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotDetail {
    /// Persistent Bot identifier.
    pub id: String,
    /// Optional owning extension `SourceId` when spawned by an extension token.
    pub owner: Option<String>,
    /// Human-readable Bot handle/title.
    pub name: String,
    /// Concise responsibility summary.
    pub role: String,
    /// Optional operator-authored custom instructions (`Zone B0`, empty by default).
    pub instructions: Option<String>,
    /// Optional per-Bot model route/ID override (`None` inherits `bot_model`).
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override (`None` inherits `bot_reasoning_effort`).
    pub reasoning_effort: Option<OracleReasoningEffort>,
    /// Optional bound `workspace@1.0` project coordinate.
    pub project: Option<BotProjectRef>,
    /// Authoritative mounted capability scope from the Bot's policy layers.
    pub mounted_scope: BotMountedScope,
    /// Current lifecycle state.
    pub status: BotRunState,
    /// Optional concise progress note from the latest turn.
    pub status_note: Option<String>,
    /// Cumulative token and USD usage across runs.
    pub total_usage: BotUsageSummary,
    /// Creation timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub created_at_ms: i64,
    /// Last update timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub updated_at_ms: i64,
}

/// One projected conversation/execution message on `Timeline::Bot(id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotThreadMessage {
    /// Stable UI key (`"ev-<id>"` for committed tape items, `"pending-<key>"` while optimistic).
    pub id: String,
    /// Server-assigned monotonic `Event::id` once committed.
    #[ts(type = "number | null")]
    pub event_id: Option<u64>,
    /// Semantic role (`user` for incoming directives, `assistant` for Bot responses/traces).
    pub role: ChatMessageRole,
    /// Optional non-self origin attribution (`None` for this Homie client and assistant entries).
    #[serde(default)]
    pub origin: Option<MessageOrigin>,
    /// Ordered visible content parts (text & presigned media/file attachments).
    pub parts: Vec<ChatPart>,
    /// Optional chronological non-text process block preceding this assistant message beat.
    pub process: Option<BotProcessBlock>,
    /// Unix epoch timestamp in milliseconds.
    #[ts(type = "number")]
    pub timestamp_ms: i64,
}

/// Live projection of the currently opened specialist `Bot` thread pushed over `EVENT_BOT_THREAD_CHANGED`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotThreadSnapshot {
    /// Authoritative detail of the opened Bot.
    pub detail: BotDetail,
    /// Chronological projected messages and folded process blocks from `Timeline::Bot(id)`.
    pub messages: Vec<BotThreadMessage>,
    /// Active in-flight chronological process block streamed over `WS /v1/signal` (`None` when idle).
    pub live_process: Option<BotProcessBlock>,
    /// Active in-flight streamed assistant Markdown text (`""` when idle).
    pub live_text: String,
    /// Whether older historical events exist before `oldest_event_id`.
    pub has_more_history: bool,
    /// Cursor `Event::id` for loading older Bot timeline history.
    #[ts(type = "number | null")]
    pub oldest_event_id: Option<u64>,
}

/// Snapshot of all active tracked specialist Bots pushed to `apps/homie/web`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotsSnapshot {
    /// Ordered Bot summaries (running first, then most recently updated).
    pub bots: Vec<BotSummary>,
    /// Count of currently running Bots.
    pub running_count: u32,
}

/// One Bot-delegatable capability group discovered via `capability.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotCapabilityGroupItem {
    /// Exact wire capability group name (e.g. `"ext_ws-homie-abc_ws"`, `"ext_memory_memory"`).
    pub name: String,
    /// Owning extension `SourceId` (e.g. `"ext:ws-homie-abc"`, `"ext:memory"`), if remote.
    pub owner: Option<String>,
    /// Optional versioned interface contract (e.g. `"workspace@1.0"`, `"memory@1.0"`).
    pub interface: Option<String>,
    /// Optional concise capability claim advertised by the group.
    pub claim: Option<String>,
    /// Number of callable tools exposed in this group.
    pub tool_count: u32,
    /// `true` when this group belongs to a `workspace@1.0` execution node.
    pub is_workspace: bool,
}

/// Query parameters for searching active or archived Bots (`bot.query`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotQueryInput {
    /// When `true`, filters strictly to `Closed` (archived) Bots; otherwise returns non-closed Bots.
    #[serde(default)]
    pub archived: bool,
    /// Optional case-insensitive substring matched against `name`, `role`, and `status_note`.
    pub keyword: Option<String>,
    /// Optional page size (defaults to `50`).
    pub limit: Option<u32>,
}

/// Paginated Bot query result returned by [`super::CMD_BOT_QUERY`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotQueryPage {
    /// Matching Bot summaries ordered newest-first.
    pub items: Vec<BotSummary>,
    /// Whether additional pages exist on the server.
    pub has_more: bool,
}

/// Pagination request for loading older `Timeline::Bot(id)` history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotHistoryInput {
    /// Target specialist Bot identifier.
    pub bot_id: String,
    /// Fetch events strictly older than this `Event::id`.
    #[ts(type = "number | null")]
    pub before_id: Option<u64>,
    /// Optional page size (defaults to `60`).
    pub limit: Option<u32>,
}

/// Payload for spawning a new specialist Bot with optional project binding and initial multimodal message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotSpawnInput {
    /// Optional explicit Bot handle; when omitted, derives a placeholder and runs background Utility naming.
    pub name: Option<String>,
    /// Optional explicit responsibility summary; falls back to concise workspace/general default.
    pub role: Option<String>,
    /// Optional explicit operator instructions (`None` by default to keep `Zone B0` clean).
    pub instructions: Option<String>,
    /// Optional bound `workspace@1.0` project coordinate (`workspace.node` + `workspace.id`).
    pub project: Option<BotProjectRef>,
    /// Optional explicit non-workspace capability groups to mount alongside the project workspace group.
    pub capability_groups: Option<Vec<String>>,
    /// Optional per-Bot model route/ID override.
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override.
    pub reasoning_effort: Option<OracleReasoningEffort>,
    /// Initial UTF-8 message body delivered atomically with `bot.spawn`.
    pub text: String,
    /// Optional staged Domain 11 upload IDs (`upl_<seq>`) that must already be in `ready` state.
    #[serde(default)]
    pub upload_ids: Vec<String>,
    /// When `true` and `name` is omitted, asynchronously invokes `inference.generate(ModelSlot::Utility)`
    /// to generate and lock a crisp `name + role` once without blocking execution.
    #[serde(default = "default_true")]
    pub auto_title: bool,
}

const fn default_true() -> bool {
    true
}

/// Payload for delivering a multimodal asynchronous message directly to a specialist Bot (`bot.talk`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotTalkInput {
    /// Target specialist Bot identifier.
    pub bot_id: String,
    /// UTF-8 message body (may be empty if `upload_ids` is non-empty).
    pub text: String,
    /// Optional staged Domain 11 upload IDs (`upl_<seq>`) that must already be in `ready` state.
    #[serde(default)]
    pub upload_ids: Vec<String>,
    /// Send with `Priority::Urgent` preemption instead of default `Priority::Normal`.
    #[serde(default)]
    pub urgent: bool,
}

/// Partial profile, project binding, capability mount, and model override update (`bot.patch`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotPatchInput {
    /// Target specialist Bot identifier.
    pub bot_id: String,
    /// Optional replacement title.
    pub name: Option<String>,
    /// Optional replacement one-sentence role.
    pub role: Option<String>,
    /// Optional replacement instructions (`Some` sets, `clear_instructions: true` clears).
    pub instructions: Option<String>,
    /// Explicitly clear `instructions` back to `None`.
    #[serde(default)]
    pub clear_instructions: bool,
    /// Bind or move this Bot to a `workspace@1.0` project (automatically resolves its node capability group).
    pub project: Option<BotProjectRef>,
    /// Unbind this Bot from any workspace project (`workspace.node` / `workspace.id` labels removed).
    #[serde(default)]
    pub clear_project: bool,
    /// Replace mounted capability groups on the `"mount"` policy layer (when bound to a project, the
    /// project's node workspace group is automatically included and other workspace nodes excluded).
    pub capability_groups: Option<Vec<String>>,
    /// Remove the `"mount"` capability restriction so an unbound Bot inherits all delegatable groups.
    #[serde(default)]
    pub clear_capability_restriction: bool,
    /// Tri-state model override patch (`unchanged` / `clear` / `set`).
    #[serde(default)]
    pub model: OracleModelOverridePatch,
    /// Tri-state reasoning effort override patch (`unchanged` / `clear` / `set`).
    #[serde(default)]
    pub reasoning_effort: OracleEffortOverridePatch,
}
