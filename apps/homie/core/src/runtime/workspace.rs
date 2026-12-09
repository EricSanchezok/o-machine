// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Placeholder lifecycle manager for Homie's single-track opt-in bundled `oms-ext-workspace`
//! sidecar (Phase 2 implementation seam).

use crate::contract::{LocalWorkspaceState, LocalWorkspaceToggleInput};
use crate::error::{HomieError, Result};

/// Supervises Homie's own optional `ext:ws-homie-<host>` workspace sidecar process.
#[derive(Debug, Default)]
pub struct WorkspaceSidecarService {
    state: LocalWorkspaceState,
}

impl WorkspaceSidecarService {
    /// Constructs a disabled [`WorkspaceSidecarService`] (pure cloud-client default).
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current local workspace sidecar state.
    pub fn state(&self) -> LocalWorkspaceState {
        self.state.clone()
    }

    /// Enables or disables Homie's optional bundled `oms-ext-workspace` sidecar (Phase 2).
    pub fn set_enabled(
        &mut self,
        _input: &LocalWorkspaceToggleInput,
    ) -> Result<LocalWorkspaceState> {
        Err(HomieError::NotImplemented {
            feature: "runtime.workspace.set_enabled",
        })
    }
}
