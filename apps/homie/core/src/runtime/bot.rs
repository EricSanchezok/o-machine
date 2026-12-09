// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Placeholder specialist Bot awareness tracker (Phase 1 implementation seam).

use crate::contract::BotsSnapshot;
use crate::error::{HomieError, Result};

/// Aggregates live `BotStatusChanged` and `BotUpdated` signals for the companion UI.
#[derive(Debug, Default)]
pub struct BotService {
    snapshot: BotsSnapshot,
}

impl BotService {
    /// Constructs an empty [`BotService`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a cloned snapshot of tracked specialist Bots.
    pub fn snapshot(&self) -> BotsSnapshot {
        self.snapshot.clone()
    }

    /// Requests cancellation of a specialist Bot by ID (implemented in Phase 1).
    pub fn cancel_bot(&mut self, bot_id: &str) -> Result<()> {
        if bot_id.trim().is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot_id must not be empty".to_owned(),
            ));
        }
        Err(HomieError::NotImplemented {
            feature: "runtime.bot.cancel",
        })
    }
}
