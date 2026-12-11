// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 5 (`workspace`): Homie's optional bundled `oms-ext-workspace` sidecar.

use o_machine_homie_core::contract::{LocalWorkspaceState, WorkspaceConfigureInput};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`LocalWorkspaceState`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_workspace_snapshot(state: State<'_, HomieAppState>) -> LocalWorkspaceState {
    state.runtime().workspace_snapshot()
}

/// Enables, disables, or retargets Homie's optional local workspace sidecar.
#[tauri::command]
pub(crate) async fn homie_workspace_configure(
    state: State<'_, HomieAppState>,
    input: WorkspaceConfigureInput,
) -> Result<LocalWorkspaceState, HomieErrorPayload> {
    state
        .runtime()
        .configure_workspace(&input)
        .await
        .map_err(|err| map_err(&err))
}
