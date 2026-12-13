// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Background specialist `Bot` roster, execution trace, and project workspace binding contracts
//! mirrored from `bot.*` and `SignalBus`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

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

/// Live or completed transparent execution trace for one specialist `Bot` turn (thinking + tools).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotExecutionTrace {
    /// Active or completed Bot turn sequence ID.
    #[ts(type = "number | null")]
    pub turn_id: Option<u64>,
    /// Bounded reasoning/monologue text captured during the turn.
    pub thinking_text: String,
    /// Ordered tool invocations executed during this turn.
    #[serde(default)]
    pub steps: Vec<BotToolCall>,
    /// Currently running capability name, if any.
    pub active_capability: Option<String>,
    /// Last turn-level error emitted before termination, if any.
    pub last_error: Option<String>,
}

/// Directory binding associating a specialist `Bot` with a project root and optional extra subdirs.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotWorkspaceBinding {
    /// Primary project root directory path bound to this Bot.
    pub root_dir: String,
    /// Optional additional subdirectories mounted alongside `root_dir`.
    #[serde(default)]
    pub sub_dirs: Vec<String>,
    /// Optional owning workspace extension ID (e.g. `ws-homie-...` or `workspace`).
    pub workspace_extension_id: Option<String>,
}

/// Summary row for one specialist `Bot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotSummary {
    /// Persistent Bot identifier.
    pub id: String,
    /// Human-readable Bot handle.
    pub name: String,
    /// Optional brief responsibility summary.
    pub role: Option<String>,
    /// Current lifecycle state.
    pub status: BotRunState,
    /// Optional concise progress note from `BotRecord.status_note`.
    pub status_note: Option<String>,
    /// Last update timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub updated_at_ms: i64,
}

/// Snapshot of all tracked specialist Bots pushed to `apps/homie/web`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotsSnapshot {
    /// Ordered Bot summaries (running first, then most recently updated).
    pub bots: Vec<BotSummary>,
    /// Count of currently running Bots.
    pub running_count: u32,
}

/// Payload for delivering an asynchronous message directly to a specialist Bot (`bot.talk`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BotTalkInput {
    /// Target specialist Bot identifier.
    pub bot_id: String,
    /// UTF-8 message body.
    pub text: String,
    /// Send with `Priority::Urgent` preemption instead of default `Priority::Normal`.
    #[serde(default)]
    pub urgent: bool,
}
