// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Safe subset of a remote Bot for an activity list.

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
