// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Placeholder `oms` Data / Signal / Control connection supervisor (Phase 1 implementation seam).

use crate::contract::ConnectionState;
use crate::error::{HomieError, Result};

/// Manages outbound `WS /v1/data` and `WS /v1/signal` lifecycles via `crates/sdk`.
#[derive(Debug, Default)]
pub struct ConnectionService {
    state: ConnectionState,
}

impl ConnectionService {
    /// Constructs a new unpaired [`ConnectionService`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current connection posture.
    pub const fn state(&self) -> ConnectionState {
        self.state
    }

    /// Initiates a server connection loop (implemented in Phase 1).
    pub fn connect(&mut self) -> Result<()> {
        Err(HomieError::NotImplemented {
            feature: "runtime.connection.connect",
        })
    }
}
