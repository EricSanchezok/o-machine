// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mobile views of specialist Bots. Only visible messages and live drafts contain content.

use super::{
    chat::{ChatPart, ExecutionStep},
    identifiers::{BotEventId, TurnId},
};

use proto::{
    BotId,
    store::{BotStatus, BotSummary},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotActivity {
    pub bot_id: BotId,
    pub name: String,
    pub status: BotStatus,
    pub status_note: Option<String>,
    pub updated_at_ms: i64,
}

impl From<&BotSummary> for BotActivity {
    fn from(bot: &BotSummary) -> Self {
        Self {
            bot_id: bot.id.clone(),
            name: bot.name.clone(),
            status: bot.status,
            status_note: bot.status_note.clone(),
            updated_at_ms: bot.updated_at,
        }
    }
}

impl std::fmt::Debug for BotActivity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BotActivity")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// An inbound Bot message can originate from another agent or another device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMessageOrigin {
    ThisDevice,
    Foreground,
    OtherBot,
    OtherSource,
    Assistant,
    /// A machine extension submitted this input to the Bot.
    Extension,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotRow<'a> {
    Message {
        event_id: BotEventId,
        created_at_ms: i64,
        origin: BotMessageOrigin,
        parts: &'a [ChatPart],
        interrupted: bool,
    },
    Process(BotProcessBlock<'a>),
}

/// A block can start or end outside the loaded window. A live-only block has no event ID.
#[derive(Serialize)]
pub struct BotProcessBlock<'a> {
    pub first_event_id: Option<BotEventId>,
    pub steps: Vec<BotProcessStep<'a>>,
    pub interrupted: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotProcessStep<'a> {
    Thinking {
        event_id: Option<BotEventId>,
    },
    Capability {
        /// Missing when the loaded window starts with the result.
        name: Option<&'a str>,
        call_event_id: Option<BotEventId>,
        result_event_id: Option<BotEventId>,
        /// Missing when history contains a call with no observed outcome or live phase.
        phase: Option<ExecutionStep>,
        /// Present only for paired events with nondecreasing timestamps.
        elapsed_ms: Option<u64>,
    },
}

/// A live draft never participates in channel history, automatic speech or delivery.
#[derive(Serialize)]
pub struct BotPreview<'a> {
    pub turn_id: TurnId,
    pub text: &'a str,
    pub truncated: bool,
    pub failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotChange {
    Unchanged,
    Delta,
    Milestone,
    RefreshHistory,
}
