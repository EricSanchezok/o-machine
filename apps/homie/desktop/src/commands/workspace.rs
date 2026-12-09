// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Homie's optional bundled `oms-ext-workspace` sidecar.

use o_machine_homie_core::contract::{
    EVENT_EXTENSIONS_CHANGED, ExtensionsSnapshot, LocalWorkspaceToggleInput,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{AppHandle, Emitter as _, State};

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Enables, disables, or retargets Homie's optional local workspace sidecar.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_workspace_set_enabled(
    app: AppHandle,
    state: State<'_, HomieAppState>,
    input: LocalWorkspaceToggleInput,
) -> Result<ExtensionsSnapshot, HomieErrorPayload> {
    let snapshot = state
        .runtime()
        .set_local_workspace_enabled(&input)
        .map_err(|err| map_err(&err))?;
    let _ = app.emit(EVENT_EXTENSIONS_CHANGED, &snapshot);
    Ok(snapshot)
}
