// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Background specialist `Bot` roster and control contracts mirrored from `bot.*` and `SignalBus`.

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
