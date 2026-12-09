// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Placeholder chat timeline service (Phase 1 implementation seam).

use crate::contract::{ChatSnapshot, SendMessageInput};
use crate::error::{HomieError, Result};

/// Coordinates `Timeline::Channel(source_id)` synchronization and outbound sends.
#[derive(Debug, Default)]
pub struct ChatService {
    snapshot: ChatSnapshot,
}

impl ChatService {
    /// Constructs an empty [`ChatService`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a cloned snapshot of the current chat state.
    pub fn snapshot(&self) -> ChatSnapshot {
        self.snapshot.clone()
    }

    /// Submits a message to Foreground (implemented in Phase 1).
    pub fn send_message(&mut self, input: &SendMessageInput) -> Result<()> {
        if input.text.trim().is_empty() && input.attachment_paths.is_empty() {
            return Err(HomieError::InvalidArgument(
                "message text and attachments cannot both be empty".to_owned(),
            ));
        }
        Err(HomieError::NotImplemented {
            feature: "runtime.chat.send_message",
        })
    }

    /// Cancels the active Foreground turn (implemented in Phase 1).
    pub fn cancel_turn(&mut self) -> Result<()> {
        Err(HomieError::NotImplemented {
            feature: "runtime.chat.cancel_turn",
        })
    }
}
