// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Visible Bot directory and process fields only. The runtime owns all instruction payloads.

use super::{ChatPart, ExecutionStep};
use crate::BridgeError;
use o_machine_roamie_core::{contract::bot, runtime};
use proto::store;
use std::collections::HashMap;

mirror_enum!(
    BotStatus,
    store::BotStatus,
    Idle,
    Running,
    Failed,
    Cancelled,
    Closed
);
mirror_enum!(
    BotInstructionReceipt,
    runtime::BotInstructionReceipt,
    Enqueued,
    AlreadyAccepted
);
mirror_enum!(
    BotMessageOrigin,
    bot::BotMessageOrigin,
    ThisDevice,
    Foreground,
    OtherBot,
    OtherSource,
    Assistant,
    Extension
);

#[derive(Clone, uniffi::Record)]
pub struct BotActivity {
    pub bot_id: String,
    pub name: String,
    pub status: BotStatus,
    pub status_note: Option<String>,
    pub updated_at_ms: i64,
}

impl From<bot::BotActivity> for BotActivity {
    fn from(activity: bot::BotActivity) -> Self {
        Self {
            bot_id: activity.bot_id.to_string(),
            name: activity.name,
            status: activity.status.into(),
            status_note: activity.status_note,
            updated_at_ms: activity.updated_at_ms,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct BotCursor {
    pub updated_at_ms: i64,
    pub bot_id: String,
}

#[derive(Default, uniffi::Record)]
pub struct BotQuery {
    pub status: Option<BotStatus>,
    pub owner: Option<String>,
    pub in_roster: Option<bool>,
    pub keyword: Option<String>,
    pub labels: HashMap<String, String>,
    pub cursor: Option<BotCursor>,
    pub limit: u32,
}

impl TryFrom<BotQuery> for store::BotQuery {
    type Error = BridgeError;
    fn try_from(query: BotQuery) -> Result<Self, Self::Error> {
        let cursor = match query.cursor {
            Some(cursor) => Some(store::BotCursor {
                updated_at: cursor.updated_at_ms,
                id: cursor.bot_id.try_into()?,
            }),
            None => None,
        };
        Ok(Self {
            status: query.status.map(Into::into),
            owner: query.owner.map(proto::SourceId::new).transpose()?,
            in_roster: query.in_roster,
            keyword: query.keyword,
            labels: query.labels.into_iter().collect(),
            cursor,
            limit: query.limit as usize,
        })
    }
}

#[derive(uniffi::Record)]
pub struct BotDirectoryPage {
    pub items: Vec<BotActivity>,
    pub next_cursor: Option<BotCursor>,
}

impl From<runtime::BotDirectoryPage> for BotDirectoryPage {
    fn from(page: runtime::BotDirectoryPage) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor.map(|cursor| BotCursor {
                updated_at_ms: cursor.updated_at,
                bot_id: cursor.id.to_string(),
            }),
        }
    }
}

#[derive(uniffi::Record)]
pub struct BotPreview {
    pub turn_id: String,
    pub text: String,
    pub truncated: bool,
    pub failed: bool,
}

impl From<bot::BotPreview<'_>> for BotPreview {
    fn from(preview: bot::BotPreview<'_>) -> Self {
        Self {
            turn_id: preview.turn_id.into(),
            text: preview.text.to_owned(),
            truncated: preview.truncated,
            failed: preview.failed,
        }
    }
}

#[derive(uniffi::Enum)]
pub enum BotRow {
    Message {
        event_id: String,
        created_at_ms: i64,
        origin: BotMessageOrigin,
        parts: Vec<ChatPart>,
        interrupted: bool,
    },
    Process {
        first_event_id: Option<String>,
        steps: Vec<BotProcessStep>,
        interrupted: bool,
    },
}

#[derive(uniffi::Enum)]
pub enum BotProcessStep {
    Thinking {
        event_id: Option<String>,
    },
    Capability {
        name: Option<String>,
        call_event_id: Option<String>,
        result_event_id: Option<String>,
        phase: Option<ExecutionStep>,
        elapsed_ms: Option<u64>,
    },
}

impl From<bot::BotProcessStep<'_>> for BotProcessStep {
    fn from(step: bot::BotProcessStep<'_>) -> Self {
        match step {
            bot::BotProcessStep::Thinking { event_id } => Self::Thinking {
                event_id: event_id.map(Into::into),
            },
            bot::BotProcessStep::Capability {
                name,
                call_event_id,
                result_event_id,
                phase,
                elapsed_ms,
            } => Self::Capability {
                name: name.map(str::to_owned),
                call_event_id: call_event_id.map(Into::into),
                result_event_id: result_event_id.map(Into::into),
                phase: phase.map(Into::into),
                elapsed_ms,
            },
        }
    }
}

impl From<bot::BotRow<'_>> for BotRow {
    fn from(row: bot::BotRow<'_>) -> Self {
        match row {
            bot::BotRow::Message {
                event_id,
                created_at_ms,
                origin,
                parts,
                interrupted,
            } => Self::Message {
                event_id: event_id.into(),
                created_at_ms,
                origin: origin.into(),
                parts: parts.iter().cloned().map(Into::into).collect(),
                interrupted,
            },
            bot::BotRow::Process(block) => Self::Process {
                first_event_id: block.first_event_id.map(Into::into),
                steps: block.steps.into_iter().map(Into::into).collect(),
                interrupted: block.interrupted,
            },
        }
    }
}
